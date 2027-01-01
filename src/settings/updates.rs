use super::{State, Ui};
use crate::updates::{self, Operation, Progress, Status, proxy};
use anyhow::{Context, Result};
use reqx::prelude::ErrorCode;
use slint::ComponentHandle;

fn display(s: &State, status: Status) {
    let version = match &status {
        Status::Available(v) | Status::Ready(v) => v.to_string(),
        _ => String::new(),
    };
    s.set_update_version(version.into());
    let message = match status {
        Status::Unchecked => tr!("Updates come from GitHub Releases."),
        Status::NoRelease => tr!("No public stable release found."),
        Status::Current => tr!("Quills is up to date."),
        Status::Available(v) => &tf!("Version {} is available.", v),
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

fn progress(s: &State, stage: Progress) {
    let message = match stage {
        Progress::Downloading(percent) => tf!("Downloading… {}%", percent),
        Progress::Verifying => tr!("Verifying the package…").to_owned(),
        Progress::OpeningInstaller => tr!("Opening the installer…").to_owned(),
    };
    s.set_update_status(message.into());
}

fn failure(error: &anyhow::Error) -> &'static str {
    if matches!(
        error.downcast_ref(),
        Some(std::fs::TryLockError::WouldBlock)
    ) {
        return tr!("Another update is already in progress.");
    }
    match error.downcast_ref::<reqx::Error>().map(|err| err.code()) {
        Some(ErrorCode::Transport | ErrorCode::Timeout | ErrorCode::DeadlineExceeded) => {
            tr!("Cannot reach GitHub. Check your network or HTTP proxy.")
        }
        _ => tr!("Could not check or verify the GitHub release."),
    }
}

pub(super) fn save_proxy(ui: &Ui, s: &State) -> bool {
    if !s.get_proxy_dirty() {
        return s.get_proxy_error().is_empty();
    }
    let text = s.get_update_proxy();
    let error = if !proxy::valid(&text) {
        tr!("Enter an HTTP proxy host and port without credentials.")
    } else if proxy::save(&ui.paths, &text).is_err() {
        tr!("Could not save the update proxy.")
    } else {
        s.set_update_proxy(text.trim().into());
        s.set_proxy_dirty(false);
        ""
    };
    s.set_proxy_error(error.into());
    error.is_empty()
}

pub(super) fn request(ui: &Ui, s: &State, action: &str) -> Result<()> {
    if s.get_update_busy() {
        return Ok(());
    }
    let installed = updates::supported();
    if action == "update-status" {
        s.set_update_supported(installed);
        s.set_update_enabled(installed && updates::enabled(&ui.paths));
        if !s.get_proxy_dirty() {
            match proxy::read(&ui.paths) {
                Ok(text) => {
                    s.set_update_proxy(text.into());
                    s.set_proxy_error("".into());
                }
                Err(_) => s.set_proxy_error(
                    tr!("Cannot read the update proxy. Enter a new address.").into(),
                ),
            }
        }
        display(
            s,
            if installed {
                updates::cached(&ui.paths)
            } else {
                Status::Unchecked
            },
        );
        return Ok(());
    }
    if action != "update-off" && !save_proxy(ui, s) {
        return Ok(());
    }
    if installed && matches!(action, "update-on" | "update-off") {
        updates::set_enabled(&ui.paths, action == "update-on")
            .context(tr!("Could not save the update preference."))?;
        s.set_update_enabled(action == "update-on");
    }
    let op = match action {
        "update-check" => Operation::Check,
        "update-on" if installed => Operation::Check,
        "update-install" if installed && s.get_update_available() => {
            Operation::Install(s.get_update_version().to_string())
        }
        _ => return Ok(()),
    };
    s.set_update_busy(true);
    s.set_update_status(tr!("Checking GitHub Releases…").into());
    let weak = ui.window.clone();
    let paths = ui.paths.clone();
    ui.rt.spawn(async move {
        let result = if installed {
            updates::run(&paths, op, |stage| {
                let _ = weak.upgrade_in_event_loop(move |window| {
                    progress(&window.global::<State>(), stage);
                });
            })
            .await
        } else {
            updates::preview(&paths).await
        };
        let _ = weak.upgrade_in_event_loop(move |window| {
            let s = window.global::<State>();
            s.set_update_busy(false);
            match result {
                Ok(status) => display(&s, status),
                Err(error) => s.set_update_status(failure(&error).into()),
            }
        });
    });
    Ok(())
}
