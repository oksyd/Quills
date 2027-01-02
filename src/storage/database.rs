use super::{
    Phrase, Pref, Record, Reply, Request, Rows, Scope, SearchSection, Word, backup, migration,
    replicas,
};
use crate::{
    config::Config,
    engine::{
        dictionary::{Entry, Lexicon},
        learning::{Personal, Preference, Stat, preference_key},
    },
    paths::{self, AppPaths},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use uuid::Uuid;

pub struct Database {
    pub conn: Connection,
    pub path: PathBuf,
    pub device: String,
    pub(super) last_import: Option<String>,
    _guard: fs::File,
}

pub fn local_dir(path: &Path) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let f = rustix::fs::statfs(path)?.f_type as u32;
        ensure!(
            !matches!(
                f,
                0x6969 | 0xff534d42 | 0xfe534d42 | 0x517b | 0x01021997 | 0x5346414f | 0x00c36400
            ),
            "{}",
            tr!("WAL is unavailable on network file systems. Move the data to a local directory")
        );
    }
    Ok(())
}

pub fn connect(path: &Path) -> Result<Connection> {
    paths::open_private(path)?;
    let mut conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(3))?;
    conn.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA secure_delete=ON; PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;",
    )?;
    migration::check(&conn)?;
    let mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
    ensure!(mode == "wal", "{}", tr!("Cannot enable WAL"));
    migration::run(&mut conn, path)?;
    Ok(conn)
}

impl Database {
    pub fn open(p: &AppPaths) -> Result<Self> {
        paths::create_dir(&p.data_dir)?;
        local_dir(&p.data_dir)?;
        let guard = paths::open_private(&p.data_dir.join("writer.lock"))?;
        guard.try_lock().context(tr!(
            "Another session is writing. Only the base dictionary is available here"
        ))?;
        let path = p.database();
        let conn = connect(&path)?;
        let identity = p.data_dir.join("device-id");
        if !identity.try_exists()? {
            paths::atomic_write(&identity, Uuid::new_v4().to_string().as_bytes(), false)?;
        }
        let device = Uuid::parse_str(&fs::read_to_string(identity)?)?.to_string();
        Ok(Self {
            conn,
            path,
            device,
            last_import: None,
            _guard: guard,
        })
    }
    pub fn personal(&self, cfg: &Config) -> Result<Personal> {
        Self::read_personal(&self.conn, cfg)
    }

    /// Read one consistent snapshot without acquiring the writer lock, creating
    /// a database or running migrations in the settings process.
    pub(crate) fn practice(paths: &AppPaths, cfg: &Config) -> Result<Personal> {
        let path = paths.database();
        if cfg.privacy || !path.try_exists()? {
            return Ok(Personal::default());
        }
        local_dir(&paths.data_dir)?;
        let mut db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")?;
        let tx = db.transaction()?;
        migration::check(&tx)?;
        Self::read_personal(&tx, cfg)
    }

    fn read_personal(conn: &Connection, cfg: &Config) -> Result<Personal> {
        let rows = read_rows(conn, "")?;
        let entries: Vec<_> = rows
            .words
            .iter()
            .map(|w| Entry {
                text: &w.text,
                py: &w.py,
                weight: w.weight,
                traditional: "",
            })
            .collect();
        let mut phrases = HashMap::<String, Vec<String>>::new();
        for phrase in rows.phrases {
            phrases.entry(phrase.code).or_default().push(phrase.text);
        }
        let mut p = Personal {
            generation: generation(conn)?,
            words: Arc::new(Lexicon::personal(&entries, cfg)?),
            phrases: Arc::new(phrases),
            ..Default::default()
        };
        for pref in rows.preferences {
            Arc::make_mut(&mut p.prefs).insert(
                preference_key(&pref.scheme, &pref.input, &pref.key),
                pref.state,
            );
        }
        let mut stmt = conn.prepare("SELECT key,count,last FROM word_stats")?;
        for row in stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                Stat {
                    count: row.get(1)?,
                    last: row.get(2)?,
                },
            ))
        })? {
            let (k, s) = row?;
            p.stats.set(k, s, cfg);
        }
        Ok(p)
    }
    pub fn flush(
        &mut self,
        batch: &str,
        epoch: u64,
        increments: &HashMap<String, Stat>,
    ) -> Result<()> {
        if increments.is_empty() {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let previous: String = tx.query_row(
            "SELECT value FROM metadata WHERE key='last_batch'",
            [],
            |r| r.get(0),
        )?;
        if previous == batch || generation(&tx)? != epoch {
            return Ok(());
        }
        {
            let mut stmt=tx.prepare("INSERT INTO word_stats VALUES (?1,?2,?3)
                ON CONFLICT(key) DO UPDATE SET count=count+excluded.count,last=max(last,excluded.last)")?;
            for (key, stat) in increments {
                stmt.execute(params![key, stat.count, stat.last])?;
            }
        }
        tx.execute(
            "UPDATE metadata SET value=? WHERE key='last_batch'",
            [batch],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn forget(&mut self, key: &str) -> Result<u64> {
        self.conn
            .query_row(
                "DELETE FROM word_stats WHERE key=? RETURNING count",
                [key],
                |row| row.get(0),
            )
            .context(tr!("Entry not found"))
    }

    pub fn restore_word(&mut self, key: &str, stat: Stat) -> Result<()> {
        // A newer confirmation or an already consumed undo wins the race.
        self.conn.execute(
            "INSERT INTO word_stats(key,count,last) VALUES (?1,?2,?3)",
            params![key, stat.count, stat.last],
        )?;
        Ok(())
    }

    pub fn execute(&mut self, request: Request, cfg: &Config) -> Result<Reply> {
        match request {
            Request::Search { query, section } => {
                let rows = search_rows(&self.conn, &query, section)?;
                Reply::with(
                    tf!(
                        "Personal words: {} · Phrases: {} · Preferences: {}",
                        rows.words.len(),
                        rows.phrases.len(),
                        rows.preferences.len()
                    ),
                    rows,
                )
            }
            Request::Import {
                file,
                apply,
                overwrite,
            } => self.import(&file, apply, overwrite, false),
            Request::ImportPhrases {
                file,
                apply,
                overwrite,
            } => self.import(&file, apply, overwrite, true),
            Request::UndoImport { token } => self.undo_import(&token),
            Request::Export { file, overwrite } => self.export(&file, overwrite, false),
            Request::ExportPhrases { file, overwrite } => self.export(&file, overwrite, true),
            Request::Backup { file, scope } => {
                backup::snapshot(&self.conn, &file, scope)?;
                Ok(Reply::message(tr!("Consistent backup created")))
            }
            Request::Restore { file, apply } => {
                let reply = backup::restore(self, &file, apply, cfg)?;
                if apply {
                    self.last_import = None;
                    self.conn
                        .execute_batch("DROP TABLE IF EXISTS temp.import_undo")?;
                }
                Ok(reply)
            }
            Request::SyncPlan(changes) => {
                ensure!(cfg.sync.enabled, "{}", tr!("Sync is disabled"));
                Reply::with(
                    tr!("Sync snapshot ready for upload"),
                    replicas::plan(&mut self.conn, changes, cfg.sync.preferences)?,
                )
            }
            Request::Conflicts => Reply::with(
                tr!("Unresolved conflicts"),
                replicas::conflicts(&self.conn)?,
            ),
            _ => {
                let tx = self
                    .conn
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                let device = &self.device;
                let clears_words = matches!(
                    request,
                    Request::Clear {
                        scope: Scope::All | Scope::Words
                    }
                );
                let result = match request {
                    Request::Save(mut record) => {
                        if let Err(error) = store(&tx, device, &mut record) {
                            if let Some(rusqlite::Error::SqliteFailure(code, _)) =
                                error.downcast_ref()
                                && code.extended_code.get()
                                    == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
                            {
                                bail!(tr!("This entry already exists. Edit it from the list."));
                            }
                            return Err(error);
                        }
                        Reply::with(tr!("Saved"), record.id())?
                    }
                    Request::Delete { id } => {
                        ensure!(
                            replicas::lookup(&tx, &id)?.is_some_and(|r| r.record.is_some()),
                            "{}",
                            tr!("Entry not found")
                        );
                        remove(&tx, &id)?;
                        replicas::local(&tx, device, id, None)?;
                        Reply::message(tr!("Deleted"))
                    }
                    Request::MovePhrase { id, neighbor, up } => {
                        move_phrase(&tx, device, &id, &neighbor, up)?;
                        Reply::message(tr!("Saved"))
                    }
                    Request::Clear { scope } => {
                        clear(&tx, device, scope)?;
                        if clears_words {
                            tx.execute_batch("DROP TABLE IF EXISTS temp.import_undo")?;
                        }
                        Reply::message(tr!(
                            "Selected local data cleared. Existing backups are unchanged"
                        ))
                    }
                    Request::SyncMerge(changes) => {
                        ensure!(cfg.sync.enabled, "{}", tr!("Sync is disabled"));
                        let n = replicas::merge(&tx, changes, cfg.sync.preferences)?;
                        Reply::with(tf!("Sync merge complete. Conflicts: {}", n), n)?
                    }
                    Request::Resolve { id, remote } => {
                        replicas::resolve(&tx, &id, remote, device)?;
                        Reply::message(tr!("Conflict resolved"))
                    }
                    _ => bail!("{}", tr!("Unsupported database command")),
                };
                tx.commit()?;
                if clears_words {
                    self.last_import = None;
                }
                Ok(result)
            }
        }
    }
}

pub fn generation(db: &Connection) -> Result<u64> {
    let s: String = db.query_row(
        "SELECT value FROM metadata WHERE key='generation'",
        [],
        |r| r.get(0),
    )?;
    Ok(s.parse()?)
}

pub fn read_rows(db: &Connection, query: &str) -> Result<Rows> {
    search_rows(db, query, None)
}

fn search_rows(db: &Connection, query: &str, section: Option<SearchSection>) -> Result<Rows> {
    // Only settings requests are paged. One extra result indicates truncation.
    let limit = section.map_or(i64::MAX as usize, |_| SearchSection::PAGE_SIZE + 1);
    let mut rows = Rows::default();
    if section.is_none() || section == Some(SearchSection::Phrases) {
        let mut phrases = db.prepare(
            "SELECT id,code,text,rank FROM user_phrases
             WHERE instr(text,?1) OR instr(code,?1) ORDER BY code,rank,id LIMIT ?2",
        )?;
        let mut cursor = phrases.query(params![query, limit])?;
        while let Some(r) = cursor.next()? {
            let phrase = Phrase {
                id: r.get(0)?,
                code: r.get(1)?,
                text: r.get(2)?,
                rank: r.get(3)?,
            };
            phrase.validate()?;
            rows.phrases.push(phrase);
        }
    }
    if section == Some(SearchSection::Phrases) {
        return Ok(rows);
    }
    let mut words = db.prepare(
        "SELECT id,text,py,weight,note FROM user_words
         WHERE instr(text,?1) OR instr(py,?1) ORDER BY text,py LIMIT ?2",
    )?;
    let hidden = section == Some(SearchSection::Hidden);
    let word_limit = if hidden { 0 } else { limit };
    let mut words = words.query_and_then(params![query, word_limit], |r| -> Result<Word> {
        let mut word = Word {
            id: r.get(0)?,
            text: r.get(1)?,
            py: r.get(2)?,
            weight: r.get(3)?,
            note: r.get(4)?,
        };
        word.validate()?;
        Ok(word)
    })?;
    // Give both words and rankings room, then fill unused space from the
    // same word cursor. Neither query needs to count or load all matches.
    let first = section.map_or(limit, |_| SearchSection::PAGE_SIZE / 2);
    rows.words = words.by_ref().take(first).collect::<Result<_>>()?;
    let mut prefs = db.prepare(
        "SELECT scheme,input,key,state FROM candidate_prefs
         WHERE (instr(key,?1) OR instr(input,?1)) AND (?3 IS NULL OR state = ?3)
         ORDER BY scheme,input,key LIMIT ?2",
    )?;
    let state = hidden
        .then(|| serde_json::to_string(&Preference::Hide))
        .transpose()?;
    let mut cursor = prefs.query(params![query, limit - rows.words.len(), state])?;
    while let Some(r) = cursor.next()? {
        let p = Pref {
            scheme: r.get(0)?,
            input: r.get(1)?,
            key: r.get(2)?,
            state: serde_json::from_str(&r.get::<_, String>(3)?)?,
        };
        p.validate()?;
        rows.preferences.push(p);
    }
    for word in words.take(limit - rows.words.len() - rows.preferences.len()) {
        rows.words.push(word?);
    }
    Ok(rows)
}

fn move_phrase(db: &Connection, device: &str, id: &str, neighbor: &str, up: bool) -> Result<()> {
    let stale = tr!("Phrase order changed. Refresh the list and try again.");
    let id = id.strip_prefix("p:").context(stale)?;
    let neighbor = neighbor.strip_prefix("p:").context(stale)?;
    let mut query = db.prepare(
        "SELECT id, code, text, rank FROM user_phrases
         WHERE code = (SELECT code FROM user_phrases WHERE id = ?)
         ORDER BY rank, id",
    )?;
    let mut group = query
        .query_map([id], |r| {
            Ok(Phrase {
                id: r.get(0)?,
                code: r.get(1)?,
                text: r.get(2)?,
                rank: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let i = group.iter().position(|p| p.id == id).context(stale)?;
    let j = if up {
        i.checked_sub(1).context(stale)?
    } else {
        i + 1
    };
    ensure!(group.get(j).is_some_and(|p| p.id == neighbor), "{stale}");
    group.swap(i, j);
    let mut ranks: Vec<_> = group.iter().map(|p| p.rank).collect();
    ranks.swap(i, j);
    // Imported ranks can tie. Only renumber this trigger if exchanging the
    // two ranks would let the stable ID tie-breaker undo the user's move.
    if (1..group.len()).any(|n| ranks[n - 1] == ranks[n] && group[n - 1].id > group[n].id) {
        ensure!(
            group.len() <= 1_000_001,
            "{}",
            tr!("Invalid phrase or shortcut")
        );
        for (i, rank) in ranks.iter_mut().enumerate() {
            *rank = i as u32;
        }
    }
    for (mut phrase, rank) in group.into_iter().zip(ranks) {
        if phrase.rank != rank {
            phrase.rank = rank;
            store(db, device, &mut Record::Phrase(phrase))?;
        }
    }
    Ok(())
}

pub fn store(db: &Connection, device: &str, record: &mut Record) -> Result<()> {
    save(db, record)?;
    let data = (!matches!(
        record,
        Record::Pref(Pref {
            state: Preference::Normal,
            ..
        })
    ))
    .then(|| record.clone());
    replicas::local(db, device, record.id(), data)
}

pub fn save(db: &Connection, record: &mut Record) -> Result<()> {
    match record {
        Record::Word(w) => {
            w.validate()?;
            if w.id.is_empty() {
                w.id = db
                    .query_row(
                        "SELECT id FROM user_words WHERE text=? AND py=?",
                        params![w.text, w.py],
                        |r| r.get(0),
                    )
                    .optional()?
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
            }
            Uuid::parse_str(&w.id)?;
            db.execute(
                "INSERT INTO user_words VALUES (?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET
                text=excluded.text,py=excluded.py,weight=excluded.weight,note=excluded.note",
                params![w.id, w.text, w.py, w.weight, w.note],
            )?;
        }
        Record::Phrase(p) => {
            p.validate()?;
            if p.id.is_empty() {
                p.id = db
                    .query_row(
                        "SELECT id FROM user_phrases WHERE code=? AND text=?",
                        params![p.code, p.text],
                        |r| r.get(0),
                    )
                    .optional()?
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
            }
            Uuid::parse_str(&p.id)?;
            db.execute(
                "INSERT INTO user_phrases VALUES (?,?,?,?) ON CONFLICT(id) DO UPDATE SET
                code=excluded.code,text=excluded.text,rank=excluded.rank",
                params![p.id, p.code, p.text, p.rank],
            )?;
        }
        Record::Pref(p) => {
            p.validate()?;
            if p.state == Preference::Normal {
                return remove_pref(db, p);
            }
            db.execute(
                "INSERT INTO candidate_prefs VALUES (?,?,?,?) ON CONFLICT(scheme,input,key)
                DO UPDATE SET state=excluded.state",
                params![p.scheme, p.input, p.key, serde_json::to_string(&p.state)?],
            )?;
        }
    }
    Ok(())
}

fn remove_pref(db: &Connection, p: &Pref) -> Result<()> {
    db.execute(
        "DELETE FROM candidate_prefs WHERE scheme=? AND input=? AND key=?",
        params![p.scheme, p.input, p.key],
    )?;
    Ok(())
}

pub fn remove(db: &Connection, id: &str) -> Result<()> {
    if let Some(k) = id.strip_prefix("w:") {
        db.execute("DELETE FROM user_words WHERE id=?", [k])?;
    } else if let Some(k) = id.strip_prefix("p:") {
        db.execute("DELETE FROM user_phrases WHERE id=?", [k])?;
    } else if id.starts_with("c:") {
        if let Some(Record::Pref(p)) = replicas::lookup(db, id)?.and_then(|c| c.record) {
            remove_pref(db, &p)?;
        }
    } else {
        bail!("{}", tr!("Record ID must include a category"));
    }
    Ok(())
}

pub fn clear(db: &Connection, device: &str, scope: Scope) -> Result<()> {
    ensure!(
        scope != Scope::Config,
        "{}",
        tr!("Reset the configuration in Settings")
    );
    if matches!(scope, Scope::All | Scope::Learning) {
        db.execute_batch("DELETE FROM word_stats; UPDATE metadata SET value=CAST(value AS INTEGER)+1 WHERE key='generation';")?;
    }
    if scope != Scope::Learning {
        // Include versions awaiting conflict resolution in the deletion
        // clock. Otherwise a later sync can silently reintroduce them.
        let selected = |id: &str| match scope {
            Scope::Preferences => id.starts_with("c:"),
            Scope::Words => !id.starts_with("c:"),
            Scope::All => true,
            _ => false,
        };
        for change in replicas::list(db, true, true)? {
            if selected(&change.id) {
                replicas::resolve(db, &change.id, false, device)?;
            }
        }
        for change in replicas::list(db, true, false)? {
            if change.record.is_none() || !selected(&change.id) {
                continue;
            }
            replicas::local(db, device, change.id, None)?;
        }
    }
    if matches!(scope, Scope::All | Scope::Words) {
        db.execute_batch("DELETE FROM user_words; DELETE FROM user_phrases;")?;
    }
    if matches!(scope, Scope::All | Scope::Preferences) {
        db.execute("DELETE FROM candidate_prefs", [])?;
    }
    Ok(())
}
