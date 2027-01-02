//! Storage commands are serialized by the service's writer. Input contexts
//! only receive immutable snapshots, never a connection.
pub mod backup;
pub mod database;
mod exchange;
pub(crate) use exchange::ImportPreview;
mod migration;
pub mod replicas;

use crate::{
    config::{Config, Mode},
    engine::{learning::Preference, pinyin},
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Word {
    #[serde(default)]
    pub id: String,
    pub text: String,
    pub py: String,
    pub weight: u32,
    pub note: String,
}
impl Word {
    pub fn validate(&mut self) -> Result<()> {
        self.py = pinyin::reading(&self.text, &self.py);
        ensure!(
            !self.text.trim().is_empty()
                && self.text.len() <= 256
                && !self.text.contains(char::is_control),
            "{}",
            tr!("Missing or invalid word")
        );
        ensure!(
            !self.py.is_empty()
                && self.py.len() <= 128
                && self.py.bytes().all(|c| c.is_ascii_lowercase() || c == b' '),
            "{}",
            tr!("Invalid pronunciation")
        );
        ensure!(
            self.weight <= 1_000_000
                && self.note.len() <= 1024
                && !self.note.contains(char::is_control),
            "{}",
            tr!("Invalid weight or note")
        );
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Phrase {
    pub id: String,
    pub code: String,
    pub text: String,
    pub rank: u32,
}
impl Phrase {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.code.is_empty()
                && self.code.len() <= 64
                && self.code.bytes().all(|c| c.is_ascii_lowercase())
                && !self.text.is_empty()
                && self.text.len() <= 4096
                && !self.text.contains(['\0', '\t'])
                && self.rank <= 1_000_000,
            "{}",
            tr!("Invalid phrase or shortcut")
        );
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pref {
    pub scheme: String,
    pub input: String,
    pub key: String,
    pub state: Preference,
}
impl Pref {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            matches!(
                self.scheme.as_str(),
                "full" | "xiaohe" | "ziranma" | "microsoft" | "custom"
            ) && !self.input.is_empty()
                && self.input.len() <= 128
                && self
                    .input
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'\'' | b';'))
                && self
                    .key
                    .split_once('\t')
                    .is_some_and(|(text, py)| !text.is_empty()
                        && !py.is_empty()
                        && !py.contains('\t'))
                && self.key.len() <= 4225
                && !self.key.contains('\0'),
            "{}",
            tr!("Invalid candidate preference")
        );
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Record {
    Word(Word),
    Phrase(Phrase),
    Pref(Pref),
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
pub enum Scope {
    #[default]
    All,
    Words,
    Preferences,
    Learning,
    Config,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SearchSection {
    Words,
    Phrases,
    Hidden,
}

impl SearchSection {
    pub const PAGE_SIZE: usize = 100;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Request {
    Status,
    Settings,
    RecentApps,
    Configure(Box<Config>),
    SetAppMode {
        app: String,
        mode: Option<Mode>,
    },
    SavePreferences {
        config: Box<Config>,
        edited_apps: std::collections::BTreeSet<String>,
    },
    List,
    Search {
        query: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        section: Option<SearchSection>,
    },
    Save(Record),
    Delete {
        id: String,
    },
    MovePhrase {
        id: String,
        neighbor: String,
        up: bool,
    },
    UndoImport {
        token: String,
    },
    Import {
        file: PathBuf,
        apply: bool,
        overwrite: bool,
    },
    ImportPhrases {
        file: PathBuf,
        apply: bool,
        overwrite: bool,
    },
    Export {
        file: PathBuf,
        overwrite: bool,
    },
    ExportPhrases {
        file: PathBuf,
        overwrite: bool,
    },
    Clear {
        scope: Scope,
    },
    Backup {
        file: PathBuf,
        scope: Scope,
    },
    Restore {
        file: PathBuf,
        apply: bool,
    },
    InstallDomain {
        name: String,
        file: PathBuf,
    },
    RemoveDomain {
        name: String,
    },
    SyncPlan(Vec<replicas::Change>),
    SyncMerge(Vec<replicas::Change>),
    Conflicts,
    Resolve {
        id: String,
        remote: bool,
    },
}

impl Request {
    pub fn import(file: PathBuf, apply: bool, overwrite: bool, phrases: bool) -> Self {
        if phrases {
            Self::ImportPhrases {
                file,
                apply,
                overwrite,
            }
        } else {
            Self::Import {
                file,
                apply,
                overwrite,
            }
        }
    }

    pub fn export(file: PathBuf, overwrite: bool, phrases: bool) -> Self {
        if phrases {
            Self::ExportPhrases { file, overwrite }
        } else {
            Self::Export { file, overwrite }
        }
    }

    pub(crate) fn changes_dictionaries(&self) -> bool {
        matches!(
            self,
            Self::Save(_)
                | Self::Delete { .. }
                | Self::MovePhrase { .. }
                | Self::UndoImport { .. }
                | Self::Import { apply: true, .. }
                | Self::ImportPhrases { apply: true, .. }
                | Self::Restore { apply: true, .. }
                | Self::Clear { .. }
                | Self::SyncMerge(_)
                | Self::Resolve { .. }
                | Self::InstallDomain { .. }
                | Self::RemoveDomain { .. }
        )
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Reply {
    pub message: String,
    pub body: String,
}
impl Reply {
    pub fn message(text: impl Into<String>) -> Self {
        Self {
            message: text.into(),
            ..Self::default()
        }
    }
    pub fn with<T: Serialize>(message: impl Into<String>, data: T) -> Result<Self> {
        Ok(Self {
            message: message.into(),
            body: serde_json::to_string(&data)?,
        })
    }
    pub fn data<T: serde::de::DeserializeOwned>(&self) -> Result<T> {
        Ok(serde_json::from_str(&self.body)?)
    }
}

#[derive(Default, Debug, Serialize, Deserialize)]
pub struct Rows {
    pub words: Vec<Word>,
    pub phrases: Vec<Phrase>,
    pub preferences: Vec<Pref>,
}

#[cfg(test)]
mod tests {
    use super::database::*;
    use super::*;
    use crate::{engine::learning::Stat, i18n::with_english, paths};
    use std::{collections::HashMap, fs};

    #[test]
    fn phrase_moves_preserve_ids_and_respect_ties_and_trigger_boundaries() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = Database::open(&paths::fixture(dir.path()))?;
        let cfg = Config::default();
        for (code, text, rank) in [
            ("aa", "One", 7),
            ("aa", "Two", 7),
            ("aa", "Three", 9),
            ("bb", "Four", 1),
        ] {
            db.execute(
                Request::Save(Record::Phrase(Phrase {
                    id: String::new(),
                    code: code.into(),
                    text: text.into(),
                    rank,
                })),
                &cfg,
            )?;
        }
        let rows = read_rows(&db.conn, "")?.phrases;
        let id = |i: usize| format!("p:{}", rows[i].id);
        let change = |i, j, up| Request::MovePhrase {
            id: id(i),
            neighbor: id(j),
            up,
        };
        assert!(db.execute(change(0, 2, false), &cfg).is_err());
        assert!(db.execute(change(2, 3, false), &cfg).is_err());
        db.execute(change(1, 0, true), &cfg)?;
        assert!(db.execute(change(1, 0, true), &cfg).is_err());
        db.execute(change(0, 2, false), &cfg)?;
        let sorted = read_rows(&db.conn, "")?.phrases;
        assert_eq!(sorted[3], rows[3]);
        for (i, source) in [1, 2, 0].into_iter().enumerate() {
            assert_eq!(sorted[i].id, rows[source].id);
        }
        assert_eq!(
            db.personal(&cfg)?.phrases["aa"],
            [
                rows[1].text.clone(),
                rows[2].text.clone(),
                rows[0].text.clone()
            ]
        );
        Ok(())
    }

    #[test]
    fn settings_search_limits_only_the_selected_section() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = Database::open(&paths::fixture(dir.path()))?;
        let tx = db.conn.transaction()?;
        for n in 0..105 {
            tx.execute(
                "INSERT INTO user_words VALUES (?1, '词'||?1, 'ci', 1000, '')",
                [n],
            )?;
            tx.execute(
                "INSERT INTO user_phrases VALUES (?1, 'zi', '字'||?1, 0)",
                [n],
            )?;
            tx.execute(
                "INSERT INTO candidate_prefs VALUES ('full', 'zi'||?1, ?2, ?3)",
                rusqlite::params![
                    n,
                    "字\tzi",
                    serde_json::to_string(&if n == 104 {
                        Preference::Hide
                    } else {
                        Preference::Demote
                    })?
                ],
            )?;
        }
        tx.commit()?;
        let config = Config::default();
        let legacy = r#"{"Search":{"query":""}}"#;
        let request: Request = serde_json::from_str(legacy)?;
        assert_eq!(serde_json::to_string(&request)?, legacy);
        let all: Rows = db.execute(request, &config)?.data()?;
        assert_eq!(
            (all.words.len(), all.phrases.len(), all.preferences.len()),
            (105, 105, 105)
        );
        let mut search = |section, query: &str| -> Result<Rows> {
            let request = Request::Search {
                query: query.into(),
                section: Some(section),
            };
            db.execute(request, &config)?.data()
        };
        let hidden = search(SearchSection::Hidden, "")?;
        assert!(hidden.words.is_empty() && hidden.phrases.is_empty());
        assert_eq!(hidden.preferences.len(), 1);
        assert_eq!(hidden.preferences[0].input, "zi104");
        assert!(
            search(SearchSection::Hidden, "zi100")?
                .preferences
                .is_empty()
        );
        let words = search(SearchSection::Words, "")?;
        assert_eq!((words.words.len(), words.preferences.len()), (50, 51));
        assert!(words.phrases.is_empty());
        let phrases = search(SearchSection::Phrases, "")?;
        assert_eq!(phrases.phrases.len(), 101);
        assert!(phrases.words.is_empty() && phrases.preferences.is_empty());
        let words_only = search(SearchSection::Words, "词")?;
        assert_eq!(words_only.words.len(), 101);
        assert!(words_only.preferences.is_empty());
        let ranking = search(SearchSection::Words, "zi100")?;
        assert_eq!(ranking.preferences.len(), 1);
        assert!(ranking.words.is_empty());
        Ok(())
    }

    #[test]
    fn workflow() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let p = paths::fixture(dir.path());
        let mut db = Database::open(&p)?;
        assert!(Database::open(&p).is_err());
        let config = Config::default();
        let file = dir.path().join("词库.tsv");
        fs::write(
            &file,
            "翎羽\tling yu\t25\tnote\n翎羽\tling yu\t25\tnote\ninvalid\n翎羽\tling yu\t26\tnote\n",
        )?;
        let import = Request::Import {
            file: file.clone(),
            apply: false,
            overwrite: true,
        };
        let preview = with_english(true, || db.execute(import, &config))?;
        assert!(
            preview
                .message
                .contains("New: 1 · Duplicates: 1 · Conflicts: 1 · Errors: 1")
        );
        assert!(read_rows(&db.conn, "")?.words.is_empty());
        db.execute(
            Request::Import {
                file,
                apply: true,
                overwrite: true,
            },
            &config,
        )?;
        assert_eq!(read_rows(&db.conn, "翎")?.words[0].weight, 26);
        let batch = HashMap::from([(
            "stable".into(),
            Stat {
                count: 5,
                last: 100,
            },
        )]);
        db.flush("test", 0, &batch)?;
        db.flush("test", 0, &batch)?;
        assert_eq!(db.personal(&config)?.stats["stable"].count, 5);
        let backup = dir.path().join("完整备份.db");
        db.execute(
            Request::Backup {
                file: backup.clone(),
                scope: Scope::All,
            },
            &config,
        )?;
        db.execute(
            Request::Clear {
                scope: Scope::Learning,
            },
            &config,
        )?;
        db.flush("stale", 0, &batch)?;
        assert!(db.personal(&config)?.stats.is_empty());
        assert_eq!(db.personal(&config)?.words.len(), 1);
        db.execute(
            Request::Restore {
                file: backup.clone(),
                apply: false,
            },
            &config,
        )?;
        assert!(db.personal(&config)?.stats.is_empty());
        db.execute(
            Request::Restore {
                file: backup,
                apply: true,
            },
            &config,
        )?;
        assert_eq!(db.personal(&config)?.stats["stable"].count, 5);
        drop(db);
        let db = Database::open(&p)?;
        assert_eq!(db.personal(&config)?.stats["stable"].count, 5);
        assert_eq!(db.personal(&config)?.generation, 2);
        Ok(())
    }
    #[test]
    fn selective_backup_and_rollback() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let p = paths::fixture(dir.path());
        let mut db = Database::open(&p)?;
        let cfg = Config::default();
        let r = Record::Phrase(Phrase {
            id: String::new(),
            code: "sig".into(),
            text: "Personal signature".into(),
            rank: 0,
        });
        db.execute(Request::Save(r), &cfg)?;
        db.flush(
            "stats",
            0,
            &HashMap::from([("stable".into(), Stat { count: 3, last: 12 })]),
        )?;
        let file = dir.path().join("learning");
        db.execute(
            Request::Backup {
                file: file.clone(),
                scope: Scope::Learning,
            },
            &cfg,
        )?;
        assert!(!String::from_utf8_lossy(&fs::read(&file)?).contains("Personal signature"));
        db.execute(Request::Clear { scope: Scope::All }, &cfg)?;
        db.execute(
            Request::Restore {
                file: file.clone(),
                apply: true,
            },
            &cfg,
        )?;
        assert_eq!(db.personal(&cfg)?.stats["stable"].count, 3);
        assert_eq!(db.personal(&cfg)?.words.len(), 0);
        fs::write(&file, b"broken")?;
        assert!(
            db.execute(Request::Restore { file, apply: true }, &cfg)
                .is_err()
        );
        assert_eq!(db.personal(&cfg)?.stats["stable"].count, 3);
        Ok(())
    }
    #[test]
    fn future_schema_is_read_only() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let p = paths::fixture(dir.path());
        let db = Database::open(&p)?;
        db.conn.pragma_update(None, "user_version", 1000)?;
        drop(db);
        assert!(Database::open(&p).is_err());
        Ok(())
    }

    #[test]
    fn restore_reports_collisions_and_refuses_inconsistent_sync_payloads() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = paths::fixture(tmp.path());
        let mut db = Database::open(&paths)?;
        let cfg = Config::default();
        let update = |weight| {
            Request::Save(Record::Word(Word {
                id: String::new(),
                text: "安静".into(),
                py: "an jing".into(),
                weight,
                note: String::new(),
            }))
        };
        db.execute(update(100), &cfg)?;
        let file = tmp.path().join("snapshot.db");
        db.execute(
            Request::Backup {
                file: file.clone(),
                scope: Scope::All,
            },
            &cfg,
        )?;
        db.execute(update(200), &cfg)?;
        let restore = |apply| Request::Restore {
            file: file.clone(),
            apply,
        };
        let preview = with_english(true, || db.execute(restore(false), &cfg))?;
        assert!(preview.message.contains("Conflicts: 1"));
        assert_eq!(read_rows(&db.conn, "")?.words[0].weight, 200);
        {
            let altered = rusqlite::Connection::open(&file)?;
            altered.execute("UPDATE sync_state SET deleted=1", [])?;
        }
        for apply in [false, true] {
            let error = with_english(true, || db.execute(restore(apply), &cfg)).unwrap_err();
            assert!(error.to_string().contains("deletion markers"));
            assert_eq!(read_rows(&db.conn, "")?.words[0].weight, 200);
        }
        assert_eq!(generation(&db.conn)?, 0);
        Ok(())
    }

    #[test]
    fn interrupted_migration_rolls_back_ddl() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let file = tmp.path().join("migration.db");
        let mut db = rusqlite::Connection::open(&file)?;
        // Force a failure part-way through the v1 transaction.
        db.execute_batch(
            "CREATE TABLE word_stats(marker TEXT); INSERT INTO word_stats VALUES ('old');",
        )?;
        assert!(migration::run(&mut db, &file).is_err());
        drop(db);
        let snapshot = fs::read_dir(tmp.path())?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|s| s == "bak"))
            .unwrap();
        let copy = rusqlite::Connection::open(snapshot)?;
        assert_eq!(
            copy.query_row("SELECT marker FROM word_stats", [], |r| r
                .get::<_, String>(0))?,
            "old"
        );
        let db = rusqlite::Connection::open(file)?;
        assert_eq!(migration::version(&db)?, 0);
        let tables: i64 = db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type='table'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(tables, 1);
        assert_eq!(
            db.query_row("SELECT marker FROM word_stats", [], |r| r
                .get::<_, String>(0))?,
            "old"
        );
        Ok(())
    }

    #[test]
    fn sqlite_full_rolls_back_all_rows_and_sync_versions() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let p = paths::fixture(dir.path());
        let mut db = Database::open(&p)?;
        let cfg = Config::default();
        let file = dir.path().join("bulk.tsv");
        let mut tsv = String::new();
        for n in 0..500 {
            tsv.push_str(&format!("离线词条{n}\tli xian ci tiao\t500\t\n"));
        }
        fs::write(&file, tsv)?;
        let import = Request::Import {
            file,
            apply: true,
            overwrite: false,
        };
        let pages: u32 = db
            .conn
            .pragma_query_value(None, "page_count", |r| r.get(0))?;
        db.conn.pragma_update(None, "max_page_count", pages)?;
        let err = db.execute(import.clone(), &cfg).unwrap_err();
        assert_eq!(
            err.downcast_ref::<rusqlite::Error>()
                .and_then(|e| e.sqlite_error_code()),
            Some(rusqlite::ErrorCode::DiskFull)
        );
        assert!(read_rows(&db.conn, "")?.words.is_empty());
        assert!(replicas::list(&db.conn, true, false)?.is_empty());
        db.conn
            .pragma_update(None, "max_page_count", pages + 2000)?;
        db.execute(import, &cfg)?;
        assert_eq!(read_rows(&db.conn, "")?.words.len(), 500);
        assert_eq!(replicas::list(&db.conn, true, false)?.len(), 500);
        Ok(())
    }
    #[test]
    fn config_recovers_from_invalid_edits() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let p = paths::fixture(dir.path());
        let cfg = Config {
            traditional: true,
            ..Default::default()
        };
        cfg.save(&p)?;
        std::fs::write(p.config(), "page_size=200")?;
        let (loaded, warning) = Config::load(&p);
        assert_eq!(cfg, loaded);
        assert!(warning.is_some());
        assert_eq!(std::fs::read_to_string(p.config())?, "page_size=200");
        std::fs::write(p.config(), [0xff, 0xfe])?;
        let (loaded, warning) = Config::load(&p);
        assert_eq!(cfg, loaded);
        assert!(warning.is_some());
        cfg.save(&p)?;
        let archives = std::fs::read_dir(&p.config_dir)?
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("invalid-"))
            .collect::<Vec<_>>();
        assert_eq!(archives.len(), 1);
        assert_eq!(std::fs::read(archives[0].path())?, [0xff, 0xfe]);
        Ok(())
    }
}
