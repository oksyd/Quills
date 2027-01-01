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
use rusqlite::{Connection, OptionalExtension, params};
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
            _guard: guard,
        })
    }
    pub fn personal(&self, cfg: &Config) -> Result<Personal> {
        let rows = read_rows(&self.conn, "")?;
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
            generation: generation(&self.conn)?,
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
        let mut stmt = self.conn.prepare("SELECT key,count,last FROM word_stats")?;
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
            } => self.import(&file, apply, overwrite),
            Request::Export { file, overwrite } => {
                ensure!(
                    file != self.path && !file.starts_with(paths::parent(&self.path)),
                    "{}",
                    tr!("Choose an export location outside the data directory")
                );
                let mut text = String::new();
                let words = read_rows(&self.conn, "")?.words;
                for w in &words {
                    text.push_str(&format!("{}\t{}\t{}\t{}\n", w.text, w.py, w.weight, w.note));
                }
                paths::atomic_write(&file, text.as_bytes(), overwrite)?;
                Ok(Reply::message(tf!("Entries exported: {}", words.len())))
            }
            Request::Backup { file, scope } => {
                backup::snapshot(&self.conn, &file, scope)?;
                Ok(Reply::message(tr!("Consistent backup created")))
            }
            Request::Restore { file, apply } => backup::restore(self, &file, apply, cfg),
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
                    Request::Clear { scope } => {
                        clear(&tx, device, scope)?;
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
                Ok(result)
            }
        }
    }

    fn import(&mut self, file: &Path, apply: bool, overwrite: bool) -> Result<Reply> {
        ensure!(
            file.metadata()?.len() <= 32 << 20,
            "{}",
            tr!("Import file exceeds 32 MiB")
        );
        let text = fs::read_to_string(file).context(tr!("Expected a UTF-8 TSV file"))?;
        let mut seen: HashMap<_, _> = read_rows(&self.conn, "")?
            .words
            .into_iter()
            .map(|w| ((w.text.clone(), w.py.clone()), w))
            .collect();
        let mut writes = vec![];
        let (mut added, mut duplicate, mut conflict) = (0, 0, 0);
        let mut invalid = vec![];
        for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let fields: Vec<_> = line.split('\t').collect();
            let word = match fields.as_slice() {
                [text, py, weight, note] => weight.parse::<u32>().ok().map(|weight| Word {
                    id: String::new(),
                    text: (*text).to_owned(),
                    py: (*py).to_owned(),
                    weight,
                    note: (*note).to_owned(),
                }),
                _ => None,
            };
            let Some(mut word) = word else {
                invalid.push(i + 1);
                continue;
            };
            if word.validate().is_err() {
                invalid.push(i + 1);
                continue;
            }
            let k = (word.text.clone(), word.py.clone());
            if let Some(existing) = seen.get(&k) {
                word.id = existing.id.clone();
                if existing == &word {
                    duplicate += 1;
                    continue;
                }
                conflict += 1;
                if !overwrite {
                    continue;
                }
            } else {
                added += 1;
                word.id = Uuid::new_v4().to_string();
            }
            seen.insert(k, word.clone());
            writes.push(word);
        }
        let mut summary = tf!(
            "New: {} · Duplicates: {} · Conflicts: {} · Errors: {} · Invalid lines: {:?}",
            added,
            duplicate,
            conflict,
            invalid.len(),
            &invalid[..invalid.len().min(24)]
        );
        if apply {
            let tx = self
                .conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            for word in writes {
                store(&tx, &self.device, &mut Record::Word(word))?;
            }
            tx.commit()?;
            summary.push_str(tr!(". Valid entries saved"));
        }
        Ok(Reply::message(summary))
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
    if section != Some(SearchSection::Words) {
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
    let mut words = words.query_and_then(params![query, limit], |r| -> Result<Word> {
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
         WHERE instr(key,?1) OR instr(input,?1) ORDER BY scheme,input,key LIMIT ?2",
    )?;
    let mut cursor = prefs.query(params![query, limit - rows.words.len()])?;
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
