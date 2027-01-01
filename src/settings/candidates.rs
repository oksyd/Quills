//! GNOME owns the per-user extension preference. Never copy it into the
//! input configuration or update the desktop-wide extension switch.
use super::{CandidateStyle, SettingsWindow, State, StyleIssue, setup};
use slint::ComponentHandle;
use std::{collections::HashMap, path::Path, time::Duration};
use tokio::{
    runtime::Handle,
    time::{sleep, timeout},
};
use zbus::{Connection, Proxy, Variant};

const UUID: &str = "quills@oksyd.github.io";

pub(super) fn install(window: &SettingsWindow, bus: Connection, rt: Handle) {
    let weak = window.as_weak();
    window
        .global::<State>()
        .on_request_candidate_style(move |toggle| {
            let Some(window) = weak.upgrade() else { return };
            let s = window.global::<State>();
            if s.get_style_busy() {
                return;
            }
            let previous = s.get_candidate_style();
            let desired = toggle.then_some(!previous.active);
            s.set_style_busy(true);
            let weak = weak.clone();
            let bus = bus.clone();
            rt.spawn(async move {
                let style = match timeout(Duration::from_secs(4), request(&bus, desired)).await {
                    Ok(Ok(style)) => style,
                    _ if toggle => CandidateStyle {
                        issue: StyleIssue::Rejected,
                        ..previous
                    },
                    _ => CandidateStyle::default(),
                };
                let _ = weak.upgrade_in_event_loop(move |window| {
                    let state = window.global::<State>();
                    state.set_candidate_style(style);
                    state.set_style_busy(false);
                });
            });
        });
}

// Shell reports numeric ExtensionState values as doubles. INITIALIZED (6)
// is the normal state after installing the package and signing in.
fn status(state: f64, allowed: bool, writable: bool) -> CandidateStyle {
    let issue = match state {
        99.0 => {
            let metadata = Path::new("/usr/share/gnome-shell/extensions")
                .join(UUID)
                .join("metadata.json");
            if metadata.is_file() {
                StyleIssue::Restart
            } else {
                StyleIssue::Missing
            }
        }
        3.0 => StyleIssue::Failed,
        4.0 => StyleIssue::Outdated,
        1.0 | 2.0 | 6.0 if !allowed => StyleIssue::Blocked,
        1.0 | 2.0 | 6.0 if !writable => StyleIssue::Locked,
        1.0 | 2.0 | 6.0 => StyleIssue::None,
        _ => StyleIssue::Unavailable,
    };
    CandidateStyle {
        active: state == 1.0,
        issue,
    }
}

async fn inspect(shell: &Proxy<'_>) -> zbus::Result<CandidateStyle> {
    loop {
        let reply = shell.call_method("GetExtensionInfo", &(UUID,)).await?;
        let body = reply.body();
        let info: HashMap<&str, Variant<'_>> = body.deserialize()?;
        let state = match info.get("state") {
            // Downloading, deactivating or activating. The request timeout
            // bounds this wait even when another app started the transition.
            Some(Variant::F64(5.0 | 7.0 | 8.0)) => {
                sleep(Duration::from_millis(50)).await;
                continue;
            }
            Some(Variant::F64(state)) => *state,
            None if info.is_empty() => 99.0, // Uninstalled
            _ => return Ok(CandidateStyle::default()),
        };
        let allowed = shell.get_property("UserExtensionsEnabled").await?;
        let writable = info.get("canChange") == Some(&Variant::Bool(true));
        return Ok(status(state, allowed, writable));
    }
}

async fn request(bus: &Connection, desired: Option<bool>) -> zbus::Result<CandidateStyle> {
    let shell = Proxy::new(
        bus,
        "org.gnome.Shell",
        "/org/gnome/Shell",
        "org.gnome.Shell.Extensions",
    )
    .await?;
    let mut style = inspect(&shell).await?;
    if let Some(on) = desired
        && style.issue == StyleIssue::None
        && on != style.active
    {
        let method = if on {
            "EnableExtension"
        } else {
            "DisableExtension"
        };
        let accepted: bool = shell.call(method, &(UUID,)).await?;
        if !accepted {
            style.issue = StyleIssue::Rejected;
            return Ok(style);
        }
        // Shell acknowledges the request before the module finishes loading.
        while style.issue == StyleIssue::None && style.active != on {
            sleep(Duration::from_millis(50)).await;
            style = inspect(&shell).await?;
        }
    }
    if style.active
        && style.issue == StyleIssue::None
        && setup::read_setting("org.gnome.desktop.a11y.interface", "high-contrast")
            .await
            .as_deref()
            == Some("true")
    {
        style.issue = StyleIssue::HighContrast;
    }
    Ok(style)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_extension_states() {
        for state in [2.0, 6.0] {
            let off = status(state, true, true);
            assert!(!off.active);
            assert_eq!(off.issue, StyleIssue::None);
            assert_eq!(status(state, false, false).issue, StyleIssue::Blocked);
        }
        let locked = status(1.0, true, false);
        assert!(locked.active);
        assert_eq!(locked.issue, StyleIssue::Locked);
        assert_eq!(status(3.0, true, true).issue, StyleIssue::Failed);
        assert_eq!(status(4.0, true, false).issue, StyleIssue::Outdated);
        assert_eq!(CandidateStyle::default().issue, StyleIssue::Unavailable);
    }
}
