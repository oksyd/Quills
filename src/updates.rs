//! The service only schedules a child. HTTP runs in that child or Settings.
//! A local opt-in stays out of dictionary backups, sync and imported settings.
mod github;
mod packagekit;
pub(crate) mod proxy;

pub use packagekit::InstallError;

use crate::paths::{self, AppPaths};
use anyhow::{Context, Result, ensure};
use semver::Version;
use std::{collections::HashMap, fs, path::Path, process::Stdio, time::Duration};
use tokio::process::Command;

const INSTALLED: &str = "/usr/bin/quills";
const PREFERENCE: &str = "automatic-updates";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

pub fn supported() -> bool {
    cfg!(target_arch = "x86_64")
        && std::env::current_exe().is_ok_and(|exe| exe == Path::new(INSTALLED))
}

fn current() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("Cargo package version")
}

pub fn enabled(paths: &AppPaths) -> bool {
    fs::read(paths.config_dir.join(PREFERENCE)).is_ok_and(|data| data == b"enabled\n")
}

pub fn set_enabled(paths: &AppPaths, enable: bool) -> Result<()> {
    paths::create_dir(&paths.config_dir)?;
    paths::atomic_write(
        &paths.config_dir.join(PREFERENCE),
        if enable { b"enabled\n" } else { b"disabled\n" },
        true,
    )
}

#[derive(Debug, PartialEq)]
pub enum Status {
    Unchecked,
    NoRelease,
    Current,
    Available(Version),
    Ready(Version),
    Installed(Version),
    InstallFailed(Version, InstallError),
}

pub fn cached(paths: &AppPaths) -> Status {
    let dir = paths.cache_dir.join("updates");
    let Ok(text) = fs::read_to_string(dir.join("latest")) else {
        return Status::Unchecked;
    };
    match github::stable(&text) {
        Err(_) if text.is_empty() => Status::NoRelease,
        Err(_) => Status::Unchecked,
        Ok(version) => status(&dir, version),
    }
}

fn status(dir: &Path, version: Version) -> Status {
    if version <= current() {
        Status::Current
    } else if dir.join(github::filename(&version)).is_file() {
        Status::Ready(version)
    } else {
        Status::Available(version)
    }
}

fn due(paths: &AppPaths) -> bool {
    enabled(paths)
        && !paths
            .cache_dir
            .join("updates/latest")
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|time| time.elapsed().is_ok_and(|age| age < DAY))
}

pub enum Operation {
    Automatic,
    Check,
    Install(String),
}

pub enum Progress {
    Downloading(u8),
    Verifying,
    Installing,
}

// A manual lookup in an unpacked build only reads public version metadata.
// It cannot touch the installed updater's cache, assets or daily schedule.
pub async fn preview(paths: &AppPaths) -> Result<Status> {
    Ok(match github::lookup(&github::client(paths)?).await? {
        None => Status::NoRelease,
        Some((version, _)) if version > current() => Status::Available(version),
        Some(_) => Status::Current,
    })
}

pub async fn run(paths: &AppPaths, op: Operation, progress: impl Fn(Progress)) -> Result<Status> {
    ensure!(supported());
    let dir = paths.cache_dir.join("updates");
    paths::create_dir(&dir)?;
    let lock = paths::open_private(&dir.join("lock"))?;
    lock.try_lock().context("Update already in progress")?;
    if matches!(op, Operation::Automatic) && !due(paths) {
        return Ok(cached(paths));
    }
    // A cached version is only a display hint. Every installation gets fresh
    // release metadata and rechecks the bytes, including cached downloads.
    let index = dir.join("latest");
    let previous = fs::read_to_string(&index)
        .ok()
        .and_then(|s| github::stable(&s).ok());
    let client = github::client(paths)?;
    let release = match github::lookup(&client).await? {
        Some((version, release)) => {
            if version > current() {
                let download = match &op {
                    Operation::Install(requested) => *requested == version.to_string(),
                    _ => enabled(paths),
                };
                release
                    .prepare(&client, &dir, &version, download, &progress)
                    .await?;
            }
            Some(version)
        }
        None => None,
    };
    let latest = release.as_ref().map(Version::to_string).unwrap_or_default();
    paths::atomic_write(&index, latest.as_bytes(), true)?;
    if let Some(old) = &previous
        && (Some(old) != release.as_ref() || *old <= current())
    {
        let _ = fs::remove_file(dir.join(github::filename(old)));
    }
    let state = release.map_or(Status::NoRelease, |version| status(&dir, version));
    if let Status::Ready(version) = &state {
        match op {
            Operation::Install(requested) if requested == latest && supported() => {
                let path = dir.join(github::filename(version));
                progress(Progress::Installing);
                return Ok(match packagekit::install(&path).await {
                    Ok(()) => {
                        let _ = fs::remove_file(path);
                        Status::Installed(version.clone())
                    }
                    Err(error) => Status::InstallFailed(version.clone(), error),
                });
            }
            Operation::Automatic if Some(version) != previous.as_ref() && enabled(paths) => {
                let _ = notify(version).await;
            }
            _ => {}
        }
    }
    Ok(state)
}

async fn notify(version: &Version) -> Result<()> {
    let name = "org.freedesktop.Notifications";
    let bus = zbus::Connection::session().await?;
    let title = tf!("Quills {} is ready to install", version);
    let body = tr!("Open the About tab in Quills Settings to install the update.");
    bus.call_method(
        Some(name),
        "/org/freedesktop/Notifications",
        Some(name),
        "Notify",
        &(
            "Quills",
            0u32,
            "quills",
            title,
            body,
            Vec::<String>::new(),
            HashMap::<String, zbus::Variant<'_>>::new(),
            -1i32,
        ),
    )
    .await?;
    Ok(())
}

pub async fn background(paths: &AppPaths) -> Result<()> {
    if supported() && due(paths) {
        run(paths, Operation::Automatic, |_| {})
            .await
            .map_err(|_| {
                anyhow::anyhow!("{}", tr!("Could not check or verify the GitHub release."))
            })?;
    }
    Ok(())
}

pub async fn schedule(paths: AppPaths) {
    if !supported() {
        return;
    }
    tokio::time::sleep(Duration::from_secs(30)).await;
    while supported() {
        if due(&paths) {
            let _ = Command::new(INSTALLED)
                .arg("update-check")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .status()
                .await;
        }
        tokio::time::sleep(Duration::from_secs(60 * 60)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daily_check_requires_local_consent_and_survives_restarts() -> Result<()> {
        let root = tempfile::tempdir()?;
        let p = paths::fixture(root.path());
        assert!(!due(&p));
        assert!(!p.cache_dir.exists());
        set_enabled(&p, true)?;
        assert!(due(&p));
        let dir = p.cache_dir.join("updates");
        paths::create_dir(&dir)?;
        let index = dir.join("latest");
        fs::write(&index, env!("CARGO_PKG_VERSION"))?;
        assert!(!due(&paths::fixture(root.path())));
        assert_eq!(cached(&p), Status::Current);
        fs::File::open(index)?.set_modified(std::time::SystemTime::now() - DAY)?;
        assert!(due(&p));
        set_enabled(&p, false)?;
        assert!(!due(&p));
        Ok(())
    }

    #[test]
    fn cached_release_never_supplies_a_download_url_or_install_path() -> Result<()> {
        let root = tempfile::tempdir()?;
        let p = paths::fixture(root.path());
        let dir = p.cache_dir.join("updates");
        let index = dir.join("latest");
        paths::create_dir(&dir)?;
        assert_eq!(cached(&p), Status::Unchecked);
        fs::write(&index, "")?;
        assert_eq!(cached(&p), Status::NoRelease);
        for value in ["https://example.org/pkg", "../other", "1.2.3-rc"] {
            fs::write(&index, value)?;
            assert_eq!(cached(&p), Status::Unchecked);
        }
        let next = Version::new(current().major + 1, 0, 0);
        fs::write(&index, next.to_string())?;
        assert_eq!(cached(&p), Status::Available(next.clone()));
        fs::write(dir.join(github::filename(&next)), b"package")?;
        assert_eq!(cached(&p), Status::Ready(next));
        Ok(())
    }

    #[tokio::test]
    async fn preview_never_runs_the_updater_even_if_enabled() -> Result<()> {
        let root = tempfile::tempdir()?;
        let p = paths::fixture(root.path());
        set_enabled(&p, true)?;
        background(&p).await?;
        assert!(run(&p, Operation::Check, |_| {}).await.is_err());
        let install = Operation::Install("1.0.0".into());
        assert!(run(&p, install, |_| {}).await.is_err());
        assert!(!p.cache_dir.exists());
        Ok(())
    }
}
