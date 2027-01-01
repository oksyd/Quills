//! Read desktop state without changing the user's input sources.
use super::{SourceIssue, State, Ui, platform};
use slint::ComponentHandle;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{process::Command, time::timeout};

fn source_issue(sources: &str) -> SourceIssue {
    // gsettings prints an array of (type, id) pairs. An empty array
    // includes its GVariant type. Ignore unknown output formats.
    let sources = sources.trim();
    if sources == "@a(ss) []"
        || sources == "[]"
        || (sources.starts_with("[(")
            && sources.ends_with(")]")
            && !sources.contains("('ibus', 'quills')"))
    {
        SourceIssue::Missing
    } else {
        SourceIssue::None
    }
}

async fn check() -> SourceIssue {
    // An unpacked preview can be used without installing the component.
    match platform::check_ibus().await {
        Some(true) => {}
        _ if !std::env::current_exe().is_ok_and(|exe| exe == Path::new("/usr/bin/quills")) => {
            return SourceIssue::None;
        }
        Some(false) => return SourceIssue::Unregistered,
        None => return SourceIssue::Unavailable,
    }
    // Registration with IBus and addition to GNOME are separate steps.
    // Neither implies that Quills is the currently selected input source.
    read_setting("org.gnome.desktop.input-sources", "sources")
        .await
        .as_deref()
        .map_or(SourceIssue::None, source_issue)
}

pub(super) async fn read_setting(schema: &str, key: &str) -> Option<String> {
    let mut cmd = Command::new("/usr/bin/gsettings");
    cmd.args(["get", schema, key]).kill_on_drop(true);
    let result = timeout(Duration::from_secs(2), cmd.output())
        .await
        .ok()?
        .ok()?;
    result
        .status
        .success()
        .then(|| String::from_utf8_lossy(&result.stdout).trim().to_owned())
}

impl Ui {
    pub(super) fn check_source(&self) {
        if !std::env::var("XDG_CURRENT_DESKTOP")
            .is_ok_and(|v| v.split(':').any(|s| s.eq_ignore_ascii_case("GNOME")))
        {
            return;
        }
        let weak = self.window.clone();
        let task = self.rt.spawn(async move {
            let issue = check().await;
            let _ = weak.upgrade_in_event_loop(move |w| {
                w.global::<State>().set_source_issue(issue);
            });
        });
        if let Some(previous) = self.source_check.replace(Some(task)) {
            previous.abort();
        }
    }

    pub(super) fn open_keyboard(&self) {
        let weak = self.window.clone();
        self.rt.spawn(async move {
            let status = Command::new("/usr/bin/gnome-control-center")
                .arg("keyboard")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
            if !status.is_ok_and(|s| s.success()) {
                let _ = weak.upgrade_in_event_loop(|w| {
                    w.global::<State>().set_notice(
                        tr!("Open System Settings → Keyboard → Input Sources to add Quills.")
                            .into(),
                    );
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_only_for_an_input_list_without_quills() {
        for value in [
            "@a(ss) []\n",
            "[]",
            "[('xkb', 'us')]",
            "[('ibus', 'quills-test'), ('xkb', 'quills')]",
        ] {
            assert_eq!(source_issue(value), SourceIssue::Missing);
        }
        for value in ["[('xkb', 'us'), ('ibus', 'quills')]\n", "", "unavailable"] {
            assert_eq!(source_issue(value), SourceIssue::None);
        }
    }
}
