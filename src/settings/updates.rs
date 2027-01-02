use super::{State, Ui};
use crate::updates::{self, InstallError, Operation, Progress, Status, proxy};
use anyhow::{Context, Result};
use reqx::prelude::ErrorCode;
use slint::ComponentHandle;

pub(super) fn refresh_engine(ui: &Ui) {
    let weak = ui.window.clone();
    ui.rt.spawn(async move {
        let version = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            crate::platform::management::running_version(),
        )
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
        let _ = weak.upgrade_in_event_loop(move |w| {
            w.global::<State>().set_engine_version(version.into());
        });
    });
}

fn display(s: &State, status: Status) {
    let version = match &status {
        Status::Available(v) | Status::Ready(v) | Status::InstallFailed(v, _) => v.to_string(),
        _ => String::new(),
    };
    s.set_update_version(version.into());
    let message = match status {
        Status::Unchecked => tr!("Updates come from GitHub Releases."),
        Status::NoRelease => tr!("No public stable release found."),
        Status::Current => tr!("Quills is up to date."),
        Status::Available(v) => &tf!("Version {} is available.", v),
        Status::Ready(_) => tr!("Downloaded. Ready to install."),
        Status::Installed(version) => {
            s.set_installed_version(version.to_string().into());
            ""
        }
        Status::InstallFailed(_, error) => &install_failure(error),
    };
    s.set_update_status(message.into());
}

fn progress(s: &State, stage: Progress) {
    let message = match stage {
        Progress::Downloading(percent) => tf!("Downloading… {}%", percent),
        Progress::Verifying => tr!("Verifying the package…").to_owned(),
        Progress::Installing => tr!("Installing… Approve the system prompt if asked.").to_owned(),
    };
    s.set_update_status(message.into());
}

fn install_failure(error: InstallError) -> String {
    match error {
        InstallError::Unavailable => {
            tr!("PackageKit is unavailable. Install the DEB from GitHub Releases manually.")
        }
        InstallError::NotAuthorized => tr!("Installation needs administrator approval."),
        InstallError::Cancelled => tr!("Installation cancelled. The update was saved."),
        InstallError::Busy => tr!("The package manager is busy. Try again later."),
        InstallError::Dependencies => {
            tr!("Required packages could not be installed. Check your software sources.")
        }
        InstallError::NoSpace => tr!("Free up disk space and try again."),
        InstallError::InvalidFile => tr!("PackageKit could not read the downloaded DEB."),
        InstallError::Interrupted => {
            tr!("Lost contact with PackageKit. Check the installed version before retrying.")
        }
        InstallError::Request(name) => return tf!("PackageKit rejected the request ({}).", name),
        InstallError::Backend(code) => {
            return tf!("Installation failed (PackageKit error {}).", code);
        }
        InstallError::Exit(code) => return tf!("Installation stopped (PackageKit exit {}).", code),
    }
    .to_owned()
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
    // dpkg replaces the running executable. Keep the success notice and
    // preference controls when revisiting About in this window.
    let updated = !s.get_installed_version().is_empty();
    let installed = updated || updates::supported();
    if action == "update-status" {
        if installed {
            refresh_engine(ui);
        }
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
        if updated {
            return Ok(());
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
    if updated {
        return Ok(());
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
