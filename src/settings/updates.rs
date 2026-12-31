use super::{State, Ui};
use crate::updates::{self, Operation, Status};
use anyhow::{Context, Result};
use slint::ComponentHandle;

fn display(s: &State, status: Status) {
    let version = match &status {
        Status::Available(v) | Status::Ready(v) => v.to_string(),
        _ => String::new(),
    };
    s.set_update_available(!version.is_empty());
    s.set_update_version(version.into());
    let message = match status {
        Status::Unchecked => tr!("Updates come from GitHub Releases."),
        Status::NoRelease => tr!("No public stable release found."),
        Status::Current => tr!("Quills is up to date."),
        Status::Available(_) => tr!("An update is available."),
        Status::Ready(_) => tr!("Downloaded. Ready to install."),
        Status::InstallerOpened => {
            tr!("Complete installation in the system installer, then sign in again.")
        }
        Status::InstallerUnavailable => {
            tr!("Could not open the installer. Install the DEB from GitHub Releases manually.")
        }
    };
    s.set_update_status(message.into());
}

pub(super) fn request(ui: &Ui, s: &State, action: &str) -> Result<()> {
    if s.get_update_busy() {
        return Ok(());
    }
    s.set_update_supported(updates::supported());
    if !s.get_update_supported() {
        return Ok(());
    }
    if matches!(action, "update-on" | "update-off") {
        updates::set_enabled(&ui.paths, action == "update-on")
            .context(tr!("Could not save the update preference."))?;
    }
    s.set_update_enabled(updates::enabled(&ui.paths));
    let op = match action {
        "update-on" | "update-check" => Operation::Check,
        "update-install" if s.get_update_available() => {
            Operation::Install(s.get_update_version().to_string())
        }
        _ => {
            display(s, updates::cached(&ui.paths));
            return Ok(());
        }
    };
    s.set_update_busy(true);
    let message = if matches!(op, Operation::Install(_)) || s.get_update_enabled() {
        tr!("Checking and preparing the update…")
    } else {
        tr!("Checking GitHub Releases…")
    };
    s.set_update_status(message.into());
    let weak = ui.window.clone();
    let paths = ui.paths.clone();
    ui.rt.spawn(async move {
        let result = updates::run(&paths, op).await;
        let _ = weak.upgrade_in_event_loop(move |window| {
            let s = window.global::<State>();
            s.set_update_busy(false);
            match result {
                Ok(status) => display(&s, status),
                Err(_) => {
                    s.set_update_status(tr!("Could not check or verify the GitHub release.").into())
                }
            }
        });
    });
    Ok(())
}
