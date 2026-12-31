use super::{
    Record, Reply, Scope,
    database::{self, Database},
    migration,
};
use crate::{config::Config, paths};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OpenFlags, backup::Progress, params};
use std::{collections::HashMap, fs, hash::Hash, path::Path};

fn integrity(conn: &Connection) -> Result<()> {
    migration::check(conn)?;
    ensure!(
        migration::version(conn)? == migration::VERSION,
        "{}",
        tr!("Incompatible backup version")
    );
    let result: String = conn.pragma_query_value(None, "integrity_check", |r| r.get(0))?;
    ensure!(result == "ok", "{}", tr!("Backup integrity check failed"));
    let count: u32 = conn.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE type IN ('trigger','view')",
        [],
        |r| r.get(0),
    )?;
    ensure!(
        count == 0,
        "{}",
        tr!("The backup contains unsupported objects")
    );
    let invalid: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM word_stats WHERE last<0 OR count<0 OR length(key)=0)",
        [],
        |r| r.get(0),
    )?;
    ensure!(!invalid, "{}", tr!("Invalid learning records"));
    database::generation(conn)?;
    Ok(())
}

// Older schemas may not have the current metadata or sync tables. A rescue
// copy must use the source's own schema, before any migration statements.
pub(super) fn before_migration(db: &Connection, path: &Path) -> Result<()> {
    let tmp = tempfile::NamedTempFile::new_in(paths::parent(path))?;
    db.backup("main", tmp.path(), None::<fn(Progress)>)?;
    {
        let copy = Connection::open(tmp.path())?;
        copy.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA journal_mode=DELETE;")?;
        let check: String = copy.pragma_query_value(None, "integrity_check", |r| r.get(0))?;
        ensure!(
            check == "ok" && migration::version(&copy)? == migration::version(db)?,
            "{}",
            tr!("Invalid pre-migration snapshot")
        );
    }
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path)?;
    Ok(())
}

pub fn snapshot(db: &Connection, path: &Path, scope: Scope) -> Result<()> {
    ensure!(
        !path.try_exists()?,
        "{}",
        tr!("Backup destination already exists")
    );
    let tmp = tempfile::NamedTempFile::new_in(paths::parent(path))?;
    db.backup("main", tmp.path(), None::<fn(Progress)>)?;
    {
        let snap = Connection::open(tmp.path())?;
        snap.execute_batch(
            "PRAGMA journal_mode=DELETE; PRAGMA trusted_schema=OFF; PRAGMA secure_delete=ON;",
        )?;
        if scope != Scope::All {
            ensure!(
                scope != Scope::Config,
                "{}",
                tr!("Use a TOML file to back up settings")
            );
            snap.execute_batch("DELETE FROM sync_state; DELETE FROM conflicts; UPDATE metadata SET value='' WHERE key='last_batch';")?;
            if scope != Scope::Words {
                snap.execute_batch("DELETE FROM user_words; DELETE FROM user_phrases;")?;
            }
            if scope != Scope::Learning {
                snap.execute("DELETE FROM word_stats", [])?;
            }
            if scope != Scope::Preferences {
                snap.execute("DELETE FROM candidate_prefs", [])?;
            }
            snap.execute(
                "UPDATE metadata SET value=? WHERE key='scope'",
                [serde_json::to_string(&scope)?],
            )?;
            snap.execute_batch("VACUUM;")?;
        }
        integrity(&snap)?;
        super::replicas::verify_snapshot(&snap, scope == Scope::All)?;
    }
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path)?;
    Ok(())
}

fn conflicts<'a, T: PartialEq, K: Eq + Hash>(
    current: &'a [T],
    incoming: &'a [T],
    key: impl Fn(&'a T) -> K,
) -> usize {
    let local: HashMap<_, _> = current.iter().map(|row| (key(row), row)).collect();
    incoming
        .iter()
        .filter(|row| local.get(&key(row)).is_some_and(|old| old != row))
        .count()
}

pub fn restore(current: &mut Database, file: &Path, apply: bool, cfg: &Config) -> Result<Reply> {
    ensure!(
        file.canonicalize()? != current.path.canonicalize()?,
        "{}",
        tr!("The active database cannot be used as a backup")
    );
    ensure!(
        file.metadata()?.len() <= 1024 * 1024 * 1024,
        "{}",
        tr!("Backup file is too large")
    );
    let dir = paths::parent(&current.path);
    let staged = tempfile::tempdir_in(dir)?;
    let source = staged.path().join("restore.db");
    // Only read a standalone user-selected snapshot. Never copy the live DB.
    paths::open_private(&source)?;
    std::io::copy(
        &mut fs::File::open(file)?,
        &mut fs::File::options().write(true).open(&source)?,
    )?;
    let mut db = Connection::open_with_flags(&source, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")?;
    integrity(&db)?;
    let raw: String = db.query_row("SELECT value FROM metadata WHERE key='scope'", [], |r| {
        r.get(0)
    })?;
    let scope: Scope = if raw == "all" {
        Scope::All
    } else {
        serde_json::from_str(&raw)?
    };
    ensure!(
        scope != Scope::Config,
        "{}",
        tr!("Invalid database backup scope")
    );
    super::replicas::verify_snapshot(&db, scope == Scope::All)?;
    let rows = database::read_rows(&db, "")?;
    let stats: u64 = db.query_row("SELECT count(*) FROM word_stats", [], |r| r.get(0))?;
    ensure!(
        (matches!(scope, Scope::All | Scope::Words)
            || (rows.words.is_empty() && rows.phrases.is_empty()))
            && (matches!(scope, Scope::All | Scope::Preferences) || rows.preferences.is_empty())
            && (matches!(scope, Scope::All | Scope::Learning) || stats == 0),
        "{}",
        tr!("Database contents do not match the backup scope")
    );
    if !apply {
        let existing = database::read_rows(&current.conn, "")?;
        let current_stats: u64 =
            current
                .conn
                .query_row("SELECT count(*) FROM word_stats", [], |r| r.get(0))?;
        let version = migration::version(&db)?;
        let collisions = conflicts(&existing.words, &rows.words, |w| (&w.text, &w.py))
            + conflicts(&existing.phrases, &rows.phrases, |p| (&p.code, &p.text))
            + conflicts(&existing.preferences, &rows.preferences, |p| {
                (&p.scheme, &p.input, &p.key)
            });
        let scope_label = match scope {
            Scope::Words => tr!("Words and phrases"),
            Scope::Preferences => tr!("Candidate preferences"),
            Scope::Learning => tr!("Learning history"),
            Scope::All => tr!("All personal data"),
            Scope::Config => bail!("{}", tr!("Invalid database backup scope")),
        };
        let preview = tf!(
            "Format v{} · Scope: {} · Words: {} · Phrases: {} · Preferences: {} · Learning records: {}. Conflicts: {}. Restoring replaces local data in this scope (current words: {}, phrases: {}, preferences: {}, learning records: {})",
            version,
            scope_label,
            rows.words.len(),
            rows.phrases.len(),
            rows.preferences.len(),
            stats,
            collisions,
            existing.words.len(),
            existing.phrases.len(),
            existing.preferences.len(),
            current_stats
        );
        return Ok(Reply::message(preview));
    }
    let rollback = dir.join(format!("rollback-{}.db", uuid::Uuid::new_v4()));
    snapshot(&current.conn, &rollback, Scope::All)?;
    if scope != Scope::All {
        let tx = current.conn.transaction()?;
        database::clear(&tx, &current.device, scope)?;
        match scope {
            Scope::Words => {
                for mut record in rows
                    .words
                    .into_iter()
                    .map(Record::Word)
                    .chain(rows.phrases.into_iter().map(Record::Phrase))
                {
                    database::store(&tx, &current.device, &mut record)?;
                }
            }
            Scope::Preferences => {
                for p in rows.preferences {
                    database::store(&tx, &current.device, &mut Record::Pref(p))?;
                }
            }
            Scope::Learning => {
                let mut stmt = db.prepare("SELECT key,count,last FROM word_stats")?;
                for row in stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, u64>(1)?,
                        r.get::<_, u64>(2)?,
                    ))
                })? {
                    let (key, count, last) = row?;
                    tx.execute(
                        "INSERT INTO word_stats VALUES (?,?,?)",
                        params![key, count, last],
                    )?;
                }
            }
            _ => bail!("{}", tr!("Invalid backup scope")),
        }
        tx.commit()?;
    } else {
        db.close().map_err(|(_, e)| e)?;
        let next = database::generation(&current.conn)?
            .checked_add(1)
            .context(tr!("Data generation counter overflow"))?;
        db = database::connect(&source)?;
        db.execute(
            "UPDATE metadata SET value=? WHERE key='generation'",
            [next.to_string()],
        )?;
        db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;")?;
        drop(db);
        // No other process owns a writer. Drain and close the WAL before
        // the single atomic publication of the validated standalone file.
        let old = std::mem::replace(&mut current.conn, Connection::open_in_memory()?);
        let switch = (|| -> Result<()> {
            old.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;")?;
            drop(old);
            ensure!(
                !current.path.with_extension("db-wal").try_exists()?
                    && !current.path.with_extension("db-shm").try_exists()?,
                "{}",
                tr!("The database is still in use")
            );
            fs::rename(&source, &current.path)?;
            Ok(())
        })();
        if let Err(err) = switch {
            current.conn = database::connect(&current.path)?;
            return Err(err);
        }
        let reopen = database::connect(&current.path).and_then(|c| {
            current.conn = c;
            current.personal(cfg)?;
            Ok(())
        });
        if reopen.is_err() {
            drop(std::mem::replace(
                &mut current.conn,
                Connection::open_in_memory()?,
            ));
            fs::rename(&rollback, &current.path)?;
            current.conn = database::connect(&current.path)?;
            bail!("{}", tr!("Restore failed. Previous data restored"));
        }
    }
    Ok(Reply::message(tf!(
        "Restore complete. Rollback copy saved at {}",
        rollback.display()
    )))
}
