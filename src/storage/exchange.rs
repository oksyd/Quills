//! Personal dictionary exchange. Only explicit text and readings are portable.
//! Database identifiers, usage history and Rime metadata never cross the boundary.
use super::{
    Phrase, Record, Reply, Word,
    database::{Database, read_rows, remove, save, store},
    replicas,
};
use crate::{engine::pinyin, i18n::excerpt, paths};
use anyhow::{Context, Result, ensure};
use rusqlite::TransactionBehavior;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs, io::Read, path::Path};

const MAX_LINE: usize = 32_768;

#[derive(Serialize, Deserialize, Default)]
pub(crate) struct ImportPreview {
    format: String,
    added: usize,
    duplicates: usize,
    conflicts: usize,
    inactive: usize,
    errors: usize,
    invalid: Vec<usize>,
    pub changes: usize,
    pub examples: Vec<String>,
}

impl ImportPreview {
    pub fn summary(&self) -> String {
        let mut message = format!(
            "{} · {}",
            self.format,
            tf!(
                "New: {} · Duplicates: {} · Conflicts: {} · Errors: {}",
                self.added,
                self.duplicates,
                self.conflicts,
                self.errors
            )
        );
        if self.errors > 0 {
            message.push_str(&tf!(" · Invalid lines: {:?}", self.invalid));
        }
        if self.inactive > 0 {
            message.push_str(&tf!(" · Inactive skipped: {}", self.inactive));
        }
        message
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PhraseLine {
    code: String,
    text: String,
    rank: u32,
}

#[derive(PartialEq, Clone, Copy)]
enum Format {
    Words,
    Phrases,
    RimeDictionary,
    RimeSnapshot,
    RimePhrases,
}

impl Format {
    fn name(self) -> &'static str {
        match self {
            Self::Words => "Quills TSV",
            Self::Phrases => "Quills JSONL",
            Self::RimeDictionary => "Rime",
            Self::RimeSnapshot => "Rime userdb",
            Self::RimePhrases => "Rime custom_phrase",
        }
    }

    fn detect(text: &str, phrases: bool) -> Result<(Self, usize)> {
        let mut fallback = if phrases { Self::Phrases } else { Self::Words };
        for (i, line) in text.lines().enumerate() {
            if line.len() > MAX_LINE {
                continue;
            }
            let marker = line.trim();
            if marker == "# Rime user dictionary" {
                ensure!(!phrases, tr!("Choose Words for a Rime user dictionary"));
                return Ok((Self::RimeSnapshot, 0));
            }
            if marker.starts_with('#') && line.matches('\t').count() != 3 {
                continue;
            }
            if marker == "---" {
                ensure!(!phrases, tr!("Choose Words for a Rime user dictionary"));
                // Only read the flat entries after the YAML header. Never follow
                // import_tables, resolve paths, or interpret arbitrary YAML.
                for (j, header) in text.lines().enumerate().skip(i + 1) {
                    let line = header.split('#').next().unwrap_or_default().trim();
                    if line == "..." {
                        return Ok((Self::RimeDictionary, j + 1));
                    }
                    if let Some(columns) = line.strip_prefix("columns:") {
                        let columns = columns.split_whitespace().collect::<String>();
                        ensure!(
                            matches!(columns.as_str(), "[text,code]" | "[text,code,weight]"),
                            tr!(
                                "Only Rime tables with text, code and optional weight are supported"
                            )
                        );
                    }
                }
                anyhow::bail!(tr!("Missing the end of the Rime dictionary header"));
            }
            // A damaged first row must not select a different parser for
            // all subsequent entries. Still report it at its original line.
            fallback = if phrases && marker.starts_with('{') {
                Self::Phrases
            } else if !line.contains('\t') {
                continue;
            } else if phrases {
                Self::RimePhrases
            } else if line.matches('\t').count() == 3 {
                Self::Words
            } else if line.split('\t').nth(2).is_some_and(|s| s.starts_with("c=")) {
                Self::RimeSnapshot
            } else {
                Self::RimeDictionary
            };
            if fallback.parse(line).is_some() {
                return Ok((fallback, 0));
            }
        }
        Ok((fallback, 0))
    }

    fn parse(self, line: &str) -> Option<Record> {
        if self == Self::Phrases {
            let p: PhraseLine = serde_json::from_str(line).ok()?;
            return phrase(p.code, p.text, p.rank);
        }
        let mut fields = line.split('\t');
        let (a, b, value, note) = (fields.next()?, fields.next()?, fields.next(), fields.next());
        if fields.next().is_some() || (note.is_some() && self != Self::Words) {
            return None;
        }
        let (text, py, weight, note) = match self {
            Self::Words => (a, b, value?.parse().ok()?, note?),
            Self::RimeSnapshot => (b, a, commits(line)?.try_into().ok()?, ""),
            Self::RimeDictionary | Self::RimePhrases => {
                let weight = match value.map(str::trim) {
                    Some(v) if !v.is_empty() => {
                        let n = v.parse::<f64>().ok()?;
                        if !n.is_finite() || n < 0. {
                            return None;
                        }
                        n.round().min(1_000_000.) as u32
                    }
                    _ => 0,
                };
                if self == Self::RimePhrases {
                    // Rime orders larger weights first, Quills orders smaller ranks first.
                    return phrase(b.trim().into(), a.into(), 1_000_000 - weight);
                }
                (a, b, weight, "")
            }
            Self::Phrases => unreachable!(),
        };
        let mut word = Word {
            id: String::new(),
            text: text.into(),
            py: py.into(),
            weight,
            note: note.into(),
        };
        word.validate().ok()?;
        if self != Self::Words
            && (!word.text.chars().all(pinyin::is_han)
                || word.text.chars().count() != word.py.split(' ').count()
                || !word.py.split(' ').all(pinyin::valid_syllable))
        {
            return None;
        }
        Some(Record::Word(word))
    }
}

fn commits(line: &str) -> Option<i64> {
    line.split('\t')
        .nth(2)?
        .split_whitespace()
        .find_map(|v| v.strip_prefix("c="))?
        .parse()
        .ok()
}

fn phrase(code: String, text: String, rank: u32) -> Option<Record> {
    let phrase = Phrase {
        id: String::new(),
        code,
        text,
        rank,
    };
    phrase.validate().ok()?;
    Some(Record::Phrase(phrase))
}

impl Database {
    pub(super) fn export(&self, file: &Path, overwrite: bool, phrases: bool) -> Result<Reply> {
        ensure!(
            file != self.path && !file.starts_with(paths::parent(&self.path)),
            "{}",
            tr!("Choose an export location outside the data directory")
        );
        let mut text = String::new();
        let rows = read_rows(&self.conn, "")?;
        let count = if phrases {
            let count = rows.phrases.len();
            for p in rows.phrases {
                text.push_str(&serde_json::to_string(&PhraseLine {
                    code: p.code,
                    text: p.text,
                    rank: p.rank,
                })?);
                text.push('\n');
            }
            count
        } else {
            for w in &rows.words {
                text.push_str(&format!("{}\t{}\t{}\t{}\n", w.text, w.py, w.weight, w.note));
            }
            rows.words.len()
        };
        paths::atomic_write(file, text.as_bytes(), overwrite)?;
        Ok(Reply::message(tf!("Entries exported: {}", count)))
    }

    pub(super) fn import(
        &mut self,
        file: &Path,
        apply: bool,
        overwrite: bool,
        phrases: bool,
    ) -> Result<Reply> {
        const LIMIT: u64 = 32 << 20;
        ensure!(file.metadata()?.is_file(), tr!("Choose a regular file"));
        let mut text = String::new();
        fs::File::open(file)?
            .take(LIMIT + 1)
            .read_to_string(&mut text)
            .context(tr!("Expected a UTF-8 text file"))?;
        ensure!(
            text.len() <= LIMIT as usize,
            "{}",
            tr!("Import file exceeds 32 MiB")
        );
        let text = text.trim_start_matches('\u{feff}');
        let (format, skip) = Format::detect(text, phrases)?;
        let query = if phrases {
            "SELECT text,code,rank,'' FROM user_phrases"
        } else {
            "SELECT text,py,weight,note FROM user_words"
        };
        let mut seen: HashMap<_, _> = self
            .conn
            .prepare(query)?
            .query_map([], |row| {
                Ok((
                    (row.get::<_, String>(0)?, row.get::<_, String>(1)?),
                    (row.get::<_, u32>(2)?, row.get::<_, String>(3)?),
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut preview = ImportPreview {
            format: format.name().into(),
            ..Default::default()
        };
        let mut writes = vec![];
        for (i, line) in text.lines().enumerate().skip(skip) {
            if line.trim().is_empty()
                || (format != Format::Words && line.trim_start().starts_with('#'))
            {
                continue;
            }
            if format == Format::RimeSnapshot && commits(line).is_some_and(|count| count <= 0) {
                preview.inactive += 1;
                continue;
            }
            let Some(record) = (line.len() <= MAX_LINE)
                .then(|| format.parse(line))
                .flatten()
            else {
                preview.errors += 1;
                if preview.invalid.len() < 24 {
                    preview.invalid.push(i + 1);
                }
                continue;
            };
            let (text, code, details) = match &record {
                Record::Word(w) => (&w.text, &w.py, (w.weight, w.note.clone())),
                Record::Phrase(p) => (&p.text, &p.code, (p.rank, String::new())),
                Record::Pref(_) => unreachable!(),
            };
            let key = (text.clone(), code.clone());
            if let Some(existing) = seen.get(&key) {
                if existing == &details {
                    preview.duplicates += 1;
                    continue;
                }
                preview.conflicts += 1;
                if !overwrite {
                    continue;
                }
            } else {
                preview.added += 1;
            }
            seen.insert(key, details);
            preview.changes += 1;
            if apply {
                writes.push(record);
            } else if preview.examples.len() < 2 {
                preview
                    .examples
                    .push(format!("{}  ·  {}", excerpt(code, 24), excerpt(text, 44)));
            }
        }
        let mut summary = preview.summary();
        if !apply {
            return Reply::with(summary, preview);
        }
        if writes.is_empty() {
            return Ok(Reply::message(summary));
        }
        // The temporary journal is private to this writer. It cannot leak
        // into backups or sync, and the previous batch survives a rollback.
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS import_undo (
                id TEXT PRIMARY KEY, previous TEXT, revision TEXT
             ) WITHOUT ROWID;
             DELETE FROM temp.import_undo;",
        )?;
        {
            // A file may update the same entry several times. Record the
            // original payload once, and compare against the final revision.
            let mut remember = tx.prepare(
                "INSERT OR IGNORE INTO temp.import_undo(id,previous)
                 VALUES (?1,(SELECT payload FROM sync_state WHERE id=?1))",
            )?;
            for mut record in writes {
                save(&tx, &mut record)?;
                let id = record.id();
                remember.execute([&id])?;
                replicas::local(&tx, &self.device, id, Some(record))?;
            }
        }
        tx.execute(
            "UPDATE temp.import_undo SET revision = (
                SELECT revision FROM sync_state WHERE id=import_undo.id
             )",
            [],
        )?;
        tx.commit()?;
        let token = uuid::Uuid::new_v4().to_string();
        self.last_import = Some(token.clone());
        summary.push_str(tr!(". Valid entries saved"));
        Reply::with(summary, token)
    }

    pub(super) fn undo_import(&mut self, token: &str) -> Result<Reply> {
        if self.last_import.as_deref() != Some(token) {
            return Ok(Reply::message(tr!("This import can no longer be undone.")));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (mut reverted, mut kept) = (0, 0);
        {
            let mut entries = tx.prepare("SELECT id, previous, revision FROM temp.import_undo")?;
            let mut unchanged = tx.prepare(
                "SELECT EXISTS (
                   SELECT 1 FROM sync_state WHERE id=?1 AND revision=?2 AND deleted=0
                   AND NOT EXISTS (SELECT 1 FROM conflicts WHERE id=?1)
                 )",
            )?;
            let mut rows = entries.query([])?;
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let revision: String = row.get(2)?;
                if !unchanged.query_row([&id, &revision], |r| r.get::<_, bool>(0))? {
                    kept += 1;
                    continue;
                }
                let before = row
                    .get::<_, Option<String>>(1)?
                    .map(|s| serde_json::from_str::<replicas::Change>(&s))
                    .transpose()?
                    .and_then(|c| c.record);
                // Undo is a new local edit, never a rewind of sync history.
                if let Some(mut record) = before {
                    store(&tx, &self.device, &mut record)?;
                } else {
                    remove(&tx, &id)?;
                    replicas::local(&tx, &self.device, id, None)?;
                }
                reverted += 1;
            }
        }
        tx.execute_batch("DROP TABLE temp.import_undo")?;
        tx.commit()?;
        self.last_import = None;
        Ok(Reply::message(tf!(
            "Reverted: {} · Kept later changes: {}",
            reverted,
            kept
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Config,
        i18n::with_english,
        storage::{Request, Scope},
    };

    #[test]
    fn undo_tracks_one_batch_and_preserves_edits_deletions_and_identity() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = Database::open(&paths::fixture(dir.path()))?;
        let cfg = Config::default();
        let file = dir.path().join("import");
        fs::write(&file, "羽毛\tyu mao\t88\toriginal\n")?;
        let old = db.import(&file, true, false, false)?.data::<String>()?;
        let before = read_rows(&db.conn, "")?.words.pop().unwrap();
        fs::write(
            &file,
            "羽毛\tyu mao\t9\tfirst\n羽毛\tyu mao\t11\tlast\n词库\tci ku\t7\t\n短语\tduan yu\t2\t\n星芽\txing ya\t7\t\n",
        )?;
        let token = db.import(&file, true, true, false)?.data::<String>()?;
        db.undo_import(&old)?;
        let rows = read_rows(&db.conn, "")?;
        assert_eq!(rows.words.len(), 4);
        let word = |name| rows.words.iter().find(|w| w.text == name).unwrap().clone();
        assert_eq!(word("羽毛").note, "last");
        let mut edited = word("词库");
        edited.note = "manual".into();
        db.execute(Request::Save(Record::Word(edited.clone())), &cfg)?;
        db.execute(
            Request::Delete {
                id: format!("w:{}", word("短语").id),
            },
            &cfg,
        )?;
        // Preview and an empty apply must not overwrite the undo point.
        db.import(&file, false, true, false)?;
        fs::write(&file, "词库\tci ku\t7\tmanual\n")?;
        db.import(&file, true, true, false)?;
        db.execute(
            Request::UndoImport {
                token: token.clone(),
            },
            &cfg,
        )?;
        let words = read_rows(&db.conn, "")?.words;
        assert_eq!(words.len(), 2);
        assert!(words.contains(&before) && words.contains(&edited));
        let reverted = replicas::lookup(&db.conn, &format!("w:{}", before.id))?.unwrap();
        assert_eq!(reverted.revision[&db.device], 4);
        assert!(
            replicas::lookup(&db.conn, &format!("w:{}", word("星芽").id))?
                .unwrap()
                .record
                .is_none()
        );
        db.undo_import(&token)?;
        assert_eq!(read_rows(&db.conn, "")?.words, words);
        Ok(())
    }

    #[test]
    fn phrase_import_undo_rolls_back_as_a_unit_and_is_not_backed_up() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = Database::open(&paths::fixture(dir.path()))?;
        let file = dir.path().join("phrases");
        fs::write(&file, "One\tmsg\t7\nTwo\tmsg\t2\n")?;
        let token = db.import(&file, true, true, true)?.data::<String>()?;
        let copy = dir.path().join("snapshot.db");
        db.execute(
            Request::Backup {
                file: copy.clone(),
                scope: Scope::All,
            },
            &Config::default(),
        )?;
        let snap = rusqlite::Connection::open(copy)?;
        assert!(!snap.table_exists(None, "import_undo")?);
        db.conn.execute_batch(
            "CREATE TEMP TRIGGER fail_undo BEFORE DELETE ON user_phrases
             WHEN (SELECT count(*) FROM user_phrases) = 1
             BEGIN SELECT RAISE(ABORT, 'busy'); END;",
        )?;
        assert!(db.undo_import(&token).is_err());
        assert_eq!(read_rows(&db.conn, "")?.phrases.len(), 2);
        db.conn.execute_batch("DROP TRIGGER fail_undo")?;
        db.undo_import(&token)?;
        assert!(read_rows(&db.conn, "")?.phrases.is_empty());
        Ok(())
    }

    #[test]
    fn damaged_leading_rows_do_not_hide_valid_entries() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = Database::open(&paths::fixture(dir.path()))?;
        let file = dir.path().join("import");
        for (phrases, input, format) in [
            (false, "broken\trow\n羽毛\tyu mao\t20\tnote\n", "Quills TSV"),
            (false, "bad\trow\tvalue\tnote\n词库\tci ku\t10\n", "Rime"),
            (
                true,
                "bad\t123\n{\"code\":\"qq\",\"text\":\"OK\",\"rank\":1}\n",
                "Quills JSONL",
            ),
        ] {
            fs::write(&file, input)?;
            let preview = db
                .import(&file, false, false, phrases)?
                .data::<ImportPreview>()?;
            assert_eq!(preview.format, format);
            assert_eq!(preview.invalid, [1]);
            assert_eq!(preview.changes, 1);
            db.import(&file, true, false, phrases)?;
        }
        let rows = read_rows(&db.conn, "")?;
        assert_eq!((rows.words.len(), rows.phrases.len()), (2, 1));
        assert_eq!(read_rows(&db.conn, "羽")?.words[0].note, "note");
        Ok(())
    }

    #[test]
    fn rime_input_ignores_metadata_deletions_and_unsupported_codes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = Database::open(&paths::fixture(dir.path()))?;
        let file = dir.path().join("test.userdb.txt");
        fs::write(
            &file,
            concat!(
                "\u{feff}# Rime user dictionary\r\n#@/user_id\tprivate-metadata\r\n",
                "yu mao \t羽毛\tc=4 d=1 t=244\r\n",
                "ma \t马\tc=-1 d=0 t=42\r\n",
                "nv \t女\tc=0 d=0 t=2\r\n",
                "abc \t字\tc=2 d=0 t=5\r\n",
                "hao \t好\tc=bad d=3 t=1\r\n",
            ),
        )?;
        let result = with_english(true, || db.import(&file, false, false, false))?;
        assert!(result.message.contains("Invalid lines: [6, 7]"));
        assert!(result.message.contains("Inactive skipped: 2"));
        assert!(!result.body.contains("private-metadata"));
        assert_eq!(result.data::<ImportPreview>()?.changes, 1);
        assert!(read_rows(&db.conn, "")?.words.is_empty());
        db.import(&file, true, false, false)?;
        let rows = read_rows(&db.conn, "")?;
        assert_eq!(rows.words.len(), 1);
        let old = &rows.words[0];
        assert_eq!(
            (&*old.text, &*old.py, old.weight, &*old.note),
            ("羽毛", "yu mao", 4, "")
        );
        fs::write(
            &file,
            "# Rime user dictionary export\n羽毛\tyu mao\t9\n女\tlü\t2\n",
        )?;
        db.import(&file, true, false, false)?;
        assert_eq!(read_rows(&db.conn, "羽")?.words[0].weight, 4);
        db.import(&file, true, true, false)?;
        let updated = &read_rows(&db.conn, "羽")?.words[0];
        assert_eq!((&updated.id, updated.weight), (&old.id, 9));
        assert_eq!(read_rows(&db.conn, "女")?.words[0].py, "lv");
        Ok(())
    }

    #[test]
    fn rime_yaml_import_does_not_follow_references_or_accept_wrong_columns() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = Database::open(&paths::fixture(dir.path()))?;
        let file = dir.path().join("terms.dict.yaml");
        fs::write(
            &file,
            concat!(
                "# Rime dictionary\n---\nname: terms\ncolumns: [text, code, weight]\n",
                "import_tables:\n  - missing\n...\n# words\n",
                "词库\tci ku\t42.2\n拼音\tpin'yin\n词条\n"
            ),
        )?;
        let preview = with_english(true, || db.import(&file, false, false, false))?;
        assert!(preview.message.contains("Invalid lines: [11]"));
        assert_eq!(preview.data::<ImportPreview>()?.changes, 2);
        db.import(&file, true, false, false)?;
        assert_eq!(read_rows(&db.conn, "词库")?.words[0].weight, 42);
        assert_eq!(read_rows(&db.conn, "拼音")?.words[0].py, "pin yin");
        for bad in ["---\ncolumns: [code,text]\n...\n", "---\nname: words\n"] {
            fs::write(&file, bad)?;
            assert!(db.import(&file, true, true, false).is_err());
        }
        Ok(())
    }

    #[test]
    fn phrase_exchange_preserves_text_order_and_local_identity() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = Database::open(&paths::fixture(dir.path()))?;
        let file = dir.path().join("phrases.jsonl");
        let original = "Hello,\r\n羽毛\n\\notes + \"quoted\"";
        let line = serde_json::json!({"code": "msg", "text": original, "rank": 20});
        fs::write(&file, format!("{line}\n{line}\n{{}}\n"))?;
        let preview = db
            .import(&file, false, false, true)?
            .data::<ImportPreview>()?;
        assert_eq!(preview.changes, 1);
        assert!(preview.examples[0].contains("↵"));
        assert!(read_rows(&db.conn, "")?.phrases.is_empty());
        db.import(&file, true, false, true)?;
        let old = read_rows(&db.conn, "")?.phrases.pop().unwrap();
        assert_eq!(old.text, original);
        let out = dir.path().join("out.jsonl");
        db.export(&out, false, true)?;
        let exported = fs::read_to_string(&out)?;
        assert_eq!(exported.lines().count(), 1);
        assert_eq!(serde_json::from_str::<serde_json::Value>(&exported)?, line);
        assert!(!exported.contains(&old.id));
        let mut other = Database::open(&paths::fixture(&dir.path().join("other")))?;
        other.import(&out, true, false, true)?;
        let new = &read_rows(&other.conn, "")?.phrases[0];
        assert_eq!(new.text, original);
        assert_ne!(new.id, old.id);
        let mut changed = line;
        changed["rank"] = 1.into();
        fs::write(&file, changed.to_string())?;
        db.import(&file, true, false, true)?;
        assert_eq!(read_rows(&db.conn, "")?.phrases[0], old);
        db.import(&file, true, true, true)?;
        let updated = &read_rows(&db.conn, "")?.phrases[0];
        assert_eq!((&updated.id, updated.rank), (&old.id, 1));
        fs::write(&file, "# Rime table\nSecond\tmsg\t1\nFirst\tmsg\t80\n")?;
        db.import(&file, true, false, true)?;
        let rows = read_rows(&db.conn, "")?;
        assert_eq!(
            (&*rows.phrases[1].text, &*rows.phrases[2].text),
            ("First", "Second")
        );
        Ok(())
    }
}
