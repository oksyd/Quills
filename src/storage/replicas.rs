//! Item-level vector clocks. A tombstone has no payload. Conflicting
//! versions are retained until a user resolves them explicitly.
use super::{Record, database};
use crate::engine::learning::preference_key;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

type Clock = BTreeMap<String, u64>;
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub id: String,
    pub revision: Clock,
    pub record: Option<Record>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Plan {
    pub changes: Vec<Change>,
    pub conflicts: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Conflict {
    pub local: Option<Change>,
    pub remote: Change,
}

impl Record {
    pub fn id(&self) -> String {
        match self {
            Record::Word(w) => format!("w:{}", w.id),
            Record::Phrase(p) => format!("p:{}", p.id),
            Record::Pref(p) => {
                // Deleting a preference must not leave its spelling, reading
                // or text in the ID retained by the tombstone.
                let key = preference_key(&p.scheme, &p.input, &p.key);
                format!("c:{:x}", Sha256::digest(key.as_bytes()))
            }
        }
    }
}

fn valid_id(id: &str) -> bool {
    match id.split_once(':') {
        Some(("w" | "p", s)) => Uuid::try_parse(s).is_ok_and(|u| u.to_string() == s),
        Some(("c", s)) => s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()),
        _ => false,
    }
}

impl Change {
    fn validate(&mut self) -> Result<()> {
        ensure!(
            valid_id(&self.id)
                && !self.revision.is_empty()
                && self.revision.len() <= 256
                && self.revision.keys().all(|k| (1..=128).contains(&k.len()))
                && self
                    .revision
                    .values()
                    .all(|v| *v > 0 && *v < i64::MAX as u64),
            "{}",
            tr!("Invalid sync record")
        );
        if let Some(r) = &mut self.record {
            match r {
                Record::Word(w) => w.validate()?,
                Record::Phrase(p) => p.validate()?,
                Record::Pref(p) => {
                    p.validate()?;
                    ensure!(
                        p.state != crate::engine::learning::Preference::Normal,
                        "{}",
                        tr!("Invalid preference deletion marker")
                    );
                }
            }
            ensure!(r.id() == self.id, "{}", tr!("Mismatched sync IDs"));
        }
        Ok(())
    }
}

/// SQLite's integrity_check validates pages and constraints. Check the
/// serialized data and the redundant columns as well, before publication.
pub(super) fn verify_snapshot(db: &Connection, full: bool) -> Result<()> {
    let mut query = db.prepare(
        "SELECT id, payload, revision, dirty, deleted FROM sync_state
         UNION ALL SELECT id, remote, NULL, 0, NULL FROM conflicts",
    )?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        ensure!(full, "{}", tr!("Partial backup contains sync records"));
        let mut item: Change = serde_json::from_str(row.get_ref(1)?.as_str()?)
            .context(tr!("Cannot read sync records in the backup"))?;
        item.validate()?;
        ensure!(
            row.get_ref(0)?.as_str()? == item.id,
            "{}",
            tr!("Mismatched sync IDs")
        );
        if let Some(revision) = row.get::<_, Option<String>>(2)? {
            ensure!(
                serde_json::from_str::<Clock>(&revision)? == item.revision
                    && matches!(row.get::<_, i64>(3)?, 0 | 1)
                    && row.get::<_, i64>(4)? == i64::from(item.record.is_none()),
                "{}",
                tr!("Inconsistent sync versions or deletion markers")
            );
        }
    }
    Ok(())
}

fn dominates(a: &Clock, b: &Clock) -> bool {
    b.iter().all(|(k, n)| a.get(k).is_some_and(|m| m >= n))
}

pub(super) fn lookup(db: &Connection, id: &str) -> Result<Option<Change>> {
    let raw: Option<String> = db
        .query_row("SELECT payload FROM sync_state WHERE id=?", [id], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(raw.map(|s| serde_json::from_str(&s)).transpose()?)
}

/// Independent offline creations have different UUIDs even if they refer
/// to the same word and reading or the same trigger and phrase.
fn occupied(db: &Connection, item: &Change) -> Result<Option<String>> {
    let id = match &item.record {
        Some(Record::Word(w)) => db
            .query_row(
                "SELECT 'w:'||id FROM user_words WHERE text=? AND py=? AND id<>?",
                params![w.text, w.py, w.id],
                |row| row.get(0),
            )
            .optional()?,
        Some(Record::Phrase(p)) => db
            .query_row(
                "SELECT 'p:'||id FROM user_phrases WHERE code=? AND text=? AND id<>?",
                params![p.code, p.text, p.id],
                |row| row.get(0),
            )
            .optional()?,
        _ => None,
    };
    Ok(id)
}

pub fn conflicts(db: &Connection) -> Result<Vec<Conflict>> {
    list(db, true, true)?
        .into_iter()
        .map(|remote| {
            let local = if let Some(id) = occupied(db, &remote)? {
                lookup(db, &id)?
            } else {
                lookup(db, &remote.id)?
            };
            Ok(Conflict { local, remote })
        })
        .collect()
}

fn put(db: &Connection, change: &Change, dirty: bool) -> Result<()> {
    db.execute(
        "INSERT INTO sync_state VALUES (?1,?2,?3,?4,?5)
        ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,dirty=excluded.dirty,
        deleted=excluded.deleted,payload=excluded.payload",
        params![
            change.id,
            serde_json::to_string(&change.revision)?,
            dirty,
            change.record.is_none(),
            serde_json::to_string(change)?
        ],
    )?;
    Ok(())
}

pub fn local(db: &Connection, device: &str, id: String, record: Option<Record>) -> Result<()> {
    let mut revision = lookup(db, &id)?.map(|c| c.revision).unwrap_or_default();
    *revision.entry(device.into()).or_default() += 1;
    put(
        db,
        &Change {
            id,
            revision,
            record,
        },
        true,
    )
}

pub fn list(db: &Connection, prefs: bool, conflicts: bool) -> Result<Vec<Change>> {
    let mut stmt = db.prepare(if conflicts {
        "SELECT remote FROM conflicts ORDER BY id"
    } else {
        "SELECT payload FROM sync_state ORDER BY id"
    })?;
    let mut changes = vec![];
    for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
        let change: Change = serde_json::from_str(&row?)?;
        if prefs || !change.id.starts_with("c:") {
            changes.push(change);
        }
    }
    Ok(changes)
}

fn conflict(db: &Connection, change: &Change) -> Result<()> {
    db.execute(
        "INSERT INTO conflicts VALUES (?,?) ON CONFLICT(id) DO UPDATE SET remote=excluded.remote",
        params![change.id, serde_json::to_string(change)?],
    )?;
    Ok(())
}

/// Validate the proposed merge against real SQL constraints, then undo it.
/// No transaction or database lock spans a network operation. Only competing
/// versions need to be kept locally before the server accepts a write.
pub fn plan(db: &mut Connection, remote: Vec<Change>, prefs: bool) -> Result<Plan> {
    let tx = db.transaction()?;
    merge(&tx, remote, prefs)?;
    let conflicts = list(&tx, prefs, true)?;
    let changes = if conflicts.is_empty() {
        list(&tx, prefs, false)?
    } else {
        Vec::new()
    };
    tx.rollback()?;
    if !conflicts.is_empty() {
        let tx = db.transaction()?;
        for item in &conflicts {
            conflict(&tx, item)?;
        }
        tx.commit()?;
    }
    Ok(Plan {
        changes,
        conflicts: conflicts.len(),
    })
}

/// After a successful conditional PUT, merge again so edits that happened
/// during upload are never silently overwritten or marked as uploaded.
pub fn merge(db: &Connection, mut remote: Vec<Change>, prefs: bool) -> Result<usize> {
    let mut conflicts = 0;
    let mut ids = HashSet::new();
    // Free natural keys before inserting their replacement under another ID.
    remote.sort_by_key(|c| c.record.is_some());
    for mut change in remote {
        if !prefs && change.id.starts_with("c:") {
            continue;
        }
        ensure!(
            ids.insert(change.id.clone()),
            "{}",
            tr!("Duplicate sync ID")
        );
        change.validate()?;
        if let Some(current) = lookup(db, &change.id)? {
            if current.revision == change.revision {
                ensure!(
                    current.record == change.record,
                    "{}",
                    tr!("The same version has different contents")
                );
                db.execute(
                    "UPDATE sync_state SET dirty=0 WHERE id=? AND dirty=1",
                    [&change.id],
                )?;
                continue;
            }
            if dominates(&current.revision, &change.revision) {
                continue;
            }
            if !dominates(&change.revision, &current.revision) {
                conflict(db, &change)?;
                conflicts += 1;
                continue;
            }
        }
        if occupied(db, &change)?.is_some() {
            conflict(db, &change)?;
            conflicts += 1;
            continue;
        }
        apply(db, &mut change)?;
        put(db, &change, false)?;
        db.execute("DELETE FROM conflicts WHERE id=?", [&change.id])?;
    }
    Ok(conflicts)
}

fn apply(db: &Connection, change: &mut Change) -> Result<()> {
    match &mut change.record {
        Some(r) => {
            database::save(db, r)?;
            ensure!(r.id() == change.id, "{}", tr!("Conflicting sync IDs"));
        }
        None => database::remove(db, &change.id)?,
    }
    Ok(())
}

pub fn resolve(db: &Connection, id: &str, remote: bool, device: &str) -> Result<()> {
    let s: String = db
        .query_row("SELECT remote FROM conflicts WHERE id=?", [id], |r| {
            r.get(0)
        })
        .optional()?
        .context(tr!("This conflict no longer exists"))?;
    let other: Change = serde_json::from_str(&s)?;
    ensure!(other.id == id, "{}", tr!("Conflict ID mismatch"));
    let mut current = lookup(db, id)?.unwrap_or_else(|| Change {
        id: id.to_owned(),
        revision: Clock::new(),
        record: None,
    });
    if remote && let Some(existing) = occupied(db, &other)? {
        // A rename can otherwise overwrite two unrelated local records in
        // one click. Require the user to disambiguate the second name first.
        ensure!(
            current.record.is_none(),
            "{}",
            tr!(
                "An entry with that name already exists. Change its pronunciation or shortcut first"
            )
        );
        database::remove(db, &existing)?;
        local(db, device, existing, None)?;
    }
    for (key, n) in other.revision {
        let entry = current.revision.entry(key).or_default();
        *entry = (*entry).max(n);
    }
    *current.revision.entry(device.into()).or_default() += 1;
    if remote {
        current.record = other.record;
        apply(db, &mut current)?;
    }
    put(db, &current, true)?;
    db.execute("DELETE FROM conflicts WHERE id=?", [id])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Config,
        engine::learning::{Preference, word_key},
        paths,
        storage::{Phrase, Pref, Request, Scope, Word, database::Database},
    };

    fn entry(id: &str, weight: u32) -> Record {
        Record::Word(Word {
            id: id.into(),
            text: "翎羽".into(),
            py: "ling yu".into(),
            weight,
            note: String::new(),
        })
    }

    #[test]
    fn independently_created_words_and_phrases_can_converge() -> Result<()> {
        for take_remote in [false, true] {
            let first = tempfile::tempdir()?;
            let second = tempfile::tempdir()?;
            let mut a = Database::open(&paths::fixture(first.path()))?;
            let mut b = Database::open(&paths::fixture(second.path()))?;
            let mut cfg = Config::default();
            cfg.sync.enabled = true;
            for (db, weight) in [(&mut a, 10), (&mut b, 20)] {
                db.execute(Request::Save(entry("", weight)), &cfg)?;
                db.execute(
                    Request::Save(Record::Phrase(Phrase {
                        id: String::new(),
                        code: "proj".into(),
                        text: "Project name".into(),
                        rank: weight,
                    })),
                    &cfg,
                )?;
            }
            let incoming = list(&b.conn, false, false)?;
            let preview = plan(&mut a.conn, incoming.clone(), false)?;
            assert_eq!(preview.conflicts, 2);
            assert!(preview.changes.is_empty());
            assert_eq!(database::read_rows(&a.conn, "")?.words[0].weight, 10);
            let pending = conflicts(&a.conn)?;
            assert_eq!(pending.len(), 2);
            for c in pending {
                assert_ne!(c.local.unwrap().id, c.remote.id);
                a.execute(
                    Request::Resolve {
                        id: c.remote.id,
                        remote: take_remote,
                    },
                    &cfg,
                )?;
            }
            let preview = plan(&mut a.conn, incoming, false)?;
            assert_eq!(preview.conflicts, 0);
            assert_eq!(preview.changes.len(), 4);
            assert_eq!(
                preview
                    .changes
                    .iter()
                    .filter(|c| c.record.is_none())
                    .count(),
                2
            );
            b.execute(Request::SyncMerge(preview.changes), &cfg)?;
            assert_eq!(list(&a.conn, true, false)?, list(&b.conn, true, false)?);
            for db in [&a, &b] {
                let rows = database::read_rows(&db.conn, "")?;
                let expected = if take_remote { 20 } else { 10 };
                assert_eq!((rows.words.len(), rows.phrases.len()), (1, 1));
                assert_eq!(rows.words[0].weight, expected);
                assert_eq!(rows.phrases[0].rank, expected);
            }
        }
        Ok(())
    }

    #[test]
    fn clear_removes_conflicts_and_keeps_only_opaque_preference_tombstones() -> Result<()> {
        let first = tempfile::tempdir()?;
        let second = tempfile::tempdir()?;
        let mut a = Database::open(&paths::fixture(first.path()))?;
        let mut b = Database::open(&paths::fixture(second.path()))?;
        let mut cfg = Config::default();
        cfg.sync.enabled = true;
        cfg.sync.preferences = true;
        let pref = |state| {
            Request::Save(Record::Pref(Pref {
                scheme: "full".into(),
                input: "lingyu".into(),
                key: word_key("翎羽", "ling yu"),
                state,
            }))
        };
        a.execute(pref(Preference::Pin(2)), &cfg)?;
        b.execute(pref(Preference::Hide), &cfg)?;
        let remote = list(&b.conn, true, false)?;
        assert_eq!(plan(&mut a.conn, remote.clone(), true)?.conflicts, 1);
        a.execute(
            Request::Clear {
                scope: Scope::Words,
            },
            &cfg,
        )?;
        assert_eq!(conflicts(&a.conn)?.len(), 1);
        a.execute(
            Request::Clear {
                scope: Scope::Preferences,
            },
            &cfg,
        )?;
        assert!(conflicts(&a.conn)?.is_empty());
        let proposal = plan(&mut a.conn, remote, true)?;
        assert_eq!(proposal.conflicts, 0);
        assert_eq!(proposal.changes.len(), 1);
        assert!(proposal.changes[0].record.is_none());
        let serialized = serde_json::to_string(&proposal)?;
        for marker in ["lingyu", "翎羽", "ling yu"] {
            assert!(!serialized.contains(marker));
        }
        b.execute(Request::SyncMerge(proposal.changes), &cfg)?;
        assert!(database::read_rows(&b.conn, "")?.preferences.is_empty());
        assert!(
            a.execute(
                Request::Delete {
                    id: "w:missing".into()
                },
                &cfg
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn offline_changes_conflicts_tombstones_and_no_local_overwrite() -> Result<()> {
        let first = tempfile::tempdir()?;
        let second = tempfile::tempdir()?;
        let mut a = Database::open(&paths::fixture(first.path()))?;
        let mut b = Database::open(&paths::fixture(second.path()))?;
        let mut cfg = Config::default();
        assert!(a.execute(Request::SyncPlan(vec![]), &cfg).is_err());
        cfg.sync.enabled = true;
        let id = uuid::Uuid::new_v4().to_string();
        a.execute(Request::Save(entry(&id, 10)), &cfg)?;
        a.execute(
            Request::Save(Record::Pref(Pref {
                scheme: "full".into(),
                input: "lingyu".into(),
                key: word_key("翎羽", "ling yu"),
                state: Preference::Pin(0),
            })),
            &cfg,
        )?;
        let original = list(&a.conn, false, false)?;
        assert_eq!(original.len(), 1);
        assert_eq!(list(&a.conn, true, false)?.len(), 2);
        let proposed = plan(&mut b.conn, original.clone(), false)?;
        // Dropping the plan simulates an interrupted PUT.
        assert_eq!(proposed.changes, original);
        assert!(database::read_rows(&b.conn, "")?.words.is_empty());
        assert!(list(&b.conn, true, false)?.is_empty());
        let mut malformed = original[0].clone();
        malformed.id = "w:wrong".into();
        assert!(plan(&mut b.conn, vec![original[0].clone(), malformed], true).is_err());
        assert!(list(&b.conn, true, false)?.is_empty());
        b.execute(Request::SyncMerge(proposed.changes), &cfg)?;
        a.execute(Request::Save(entry(&id, 20)), &cfg)?;
        // Acknowledging an older upload keeps newer edits dirty.
        a.execute(Request::SyncMerge(original), &cfg)?;
        let dirty = |d: &Database| {
            d.conn.query_row(
                "SELECT dirty FROM sync_state WHERE id LIKE 'w:%'",
                [],
                |r| r.get::<_, bool>(0),
            )
        };
        assert!(dirty(&a)?);
        b.execute(Request::Save(entry(&id, 30)), &cfg)?;
        let conflict_plan = plan(&mut a.conn, list(&b.conn, false, false)?, true)?;
        assert_eq!(conflict_plan.conflicts, 1);
        assert!(conflict_plan.changes.is_empty());
        assert_eq!(database::read_rows(&a.conn, "")?.words[0].weight, 20);
        a.execute(
            Request::Resolve {
                id: format!("w:{id}"),
                remote: true,
            },
            &cfg,
        )?;
        assert_eq!(database::read_rows(&a.conn, "")?.words[0].weight, 30);
        let accepted = list(&a.conn, false, false)?;
        a.execute(Request::SyncMerge(accepted.clone()), &cfg)?;
        assert!(!dirty(&a)?);
        b.execute(Request::SyncMerge(accepted), &cfg)?;
        b.execute(
            Request::Delete {
                id: format!("w:{id}"),
            },
            &cfg,
        )?;
        let deleted = list(&b.conn, false, false)?;
        assert!(deleted[0].record.is_none());
        a.execute(Request::SyncMerge(deleted), &cfg)?;
        assert!(database::read_rows(&a.conn, "")?.words.is_empty());
        assert!(list(&a.conn, true, true)?.is_empty());
        Ok(())
    }
}
