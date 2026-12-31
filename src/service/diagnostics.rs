//! Only the database writer records service lifecycle events. The closed
//! event set cannot carry error strings, identifiers, text or credentials.
use super::{AppPaths, Service, paths};
use anyhow::{Result, ensure};
use std::{
    fs,
    io::{Seek, SeekFrom, Write},
    path::Path,
    sync::atomic::Ordering,
    time::{SystemTime, UNIX_EPOCH},
};

const CAP: u64 = 64 * 1024;

#[derive(Clone, Copy)]
pub(super) enum Event {
    Started,
    Stopped,
    Enabled,
    IbusConnected,
    IbusDisconnected,
    WriteFailed,
    WriteRecovered,
}

pub(super) fn record(service: &Service, paths: &AppPaths, event: Event) {
    if !service.0.view.read().config.diagnostic_log {
        return;
    }
    service
        .0
        .log_error
        .store(append(&paths.log_dir, event).is_err(), Ordering::Relaxed);
}

fn append(dir: &Path, event: Event) -> Result<()> {
    let message = match event {
        Event::Started => "service-started",
        Event::Stopped => "service-stopped",
        Event::Enabled => "logging-enabled",
        Event::IbusConnected => "ibus-connected",
        Event::IbusDisconnected => "ibus-disconnected",
        Event::WriteFailed => "database-unavailable",
        Event::WriteRecovered => "database-recovered",
    };
    let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let line = format!("{time} {message}\n");
    paths::create_dir(dir)?;
    let path = dir.join("service.log");
    let open = || -> Result<fs::File> {
        let file = paths::open_private(&path)?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file(),
            tr!("The diagnostic log must be a regular file")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                meta.nlink() == 1 && meta.mode() & 0o077 == 0,
                tr!("Unsafe diagnostic log permissions")
            );
        }
        Ok(file)
    };
    let mut file = open()?;
    if file.seek(SeekFrom::End(0))? > CAP - line.len() as u64 {
        drop(file);
        fs::rename(&path, dir.join("service.log.1"))?;
        file = open()?;
    }
    file.write_all(line.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotate_without_including_external_text() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let log = dir.path().join("service.log");
        append(dir.path(), Event::Started)?;
        for _ in 0..2 {
            paths::open_private(&log)?.set_len(CAP)?;
            append(dir.path(), Event::WriteFailed)?;
            assert_eq!(dir.path().join("service.log.1").metadata()?.len(), CAP);
            assert!(fs::read_to_string(&log)?.ends_with(" database-unavailable\n"));
        }
        assert_eq!(fs::read_dir(dir.path())?.count(), 2);
        Ok(())
    }
}
