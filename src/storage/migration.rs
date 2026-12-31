use super::backup;
use anyhow::{Result, ensure};
use rusqlite::Connection;
use std::path::Path;

pub const VERSION: i64 = 1;
pub const APPLICATION: i64 = 0x51554c53;
pub fn version(db: &Connection) -> Result<i64> {
    Ok(db.pragma_query_value(None, "user_version", |r| r.get(0))?)
}
pub fn check(db: &Connection) -> Result<()> {
    let v = version(db)?;
    ensure!(
        v <= VERSION,
        "{}",
        tf!("Database version {} is too new. Writes are disabled", v)
    );
    let app: i64 = db.pragma_query_value(None, "application_id", |r| r.get(0))?;
    ensure!(
        app == APPLICATION
            || (app == 0
                && v == 0
                && db.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r
                    .get::<_, i64>(0))?
                    == 0),
        "{}",
        tr!("Unrecognized Quills database")
    );
    Ok(())
}
pub fn run(db: &mut Connection, path: &Path) -> Result<()> {
    let version = version(db)?;
    if version == VERSION {
        return Ok(());
    }
    if version > 0
        || db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
            r.get::<_, bool>(0)
        })?
    {
        backup::before_migration(
            db,
            &path.with_extension(format!("v{version}-{}.bak", uuid::Uuid::new_v4())),
        )?;
    }
    let tx = db.transaction()?;
    tx.execute_batch("
    CREATE TABLE user_words (
        id TEXT PRIMARY KEY, text TEXT NOT NULL, py TEXT NOT NULL, weight INTEGER NOT NULL,
        note TEXT NOT NULL, UNIQUE(text,py)) STRICT;
    CREATE TABLE user_phrases (
        id TEXT PRIMARY KEY, code TEXT NOT NULL, text TEXT NOT NULL, rank INTEGER NOT NULL,
        UNIQUE(code,text)) STRICT;
    CREATE TABLE word_stats (
        key TEXT PRIMARY KEY,count INTEGER NOT NULL CHECK(count>=0), last INTEGER NOT NULL) STRICT;
    CREATE TABLE candidate_prefs (
        scheme TEXT NOT NULL,input TEXT NOT NULL,key TEXT NOT NULL,state TEXT NOT NULL,
        PRIMARY KEY(scheme,input,key)) STRICT;
    CREATE TABLE sync_state (
        id TEXT PRIMARY KEY, revision TEXT NOT NULL, dirty INTEGER NOT NULL, deleted INTEGER NOT NULL,
        payload TEXT NOT NULL) STRICT;
    CREATE TABLE conflicts(id TEXT PRIMARY KEY,remote TEXT NOT NULL) STRICT;
    CREATE TABLE metadata(key TEXT PRIMARY KEY,value TEXT NOT NULL) STRICT;
    INSERT INTO metadata VALUES ('generation','0'), ('last_batch',''), ('scope','all');
    ")?;
    tx.pragma_update(None, "application_id", APPLICATION)?;
    tx.pragma_update(None, "user_version", VERSION)?;
    tx.commit()?;
    Ok(())
}
