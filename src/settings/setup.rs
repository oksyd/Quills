//! Read desktop state without changing the user's input sources.
use super::{SettingsWindow, SourceIssue, State, Ui, platform};
use futures_util::StreamExt;
use slint::ComponentHandle;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{process::Command, time::timeout};
use zbus::{Proxy, Variant};

fn source_issue(sources: &str) -> SourceIssue {
    // gsettings prints an array of (type, id) pairs. An empty array
    // includes its GVariant type. Ignore unknown output formats.
    let sources = sources.trim();
    if sources.contains("('ibus', 'quills')") {
        // The source is listed. Confirm the actual engine before showing a hint.
        SourceIssue::Inactive
    } else if sources == "@a(ss) []"
        || sources == "[]"
        || (sources.starts_with("[(") && sources.ends_with(")]"))
    {
        SourceIssue::Missing
    } else {
        SourceIssue::None
    }
}

// Subscribe before querying so a switch made while opening Settings cannot
// leave a stale hint. Stop listening as soon as the user selects Quills.
async fn wait_for_selection(window: &slint::Weak<SettingsWindow>) -> Option<()> {
    let mut changes = timeout(Duration::from_secs(2), async {
        let bus = zbus::connection::Builder::ibus().build().await.ok()?;
        let proxy = Proxy::new(
            &bus,
            "org.freedesktop.IBus",
            "/org/freedesktop/IBus",
            "org.freedesktop.IBus",
        )
        .await
        .ok()?;
        let changes = proxy.receive_signal("GlobalEngineChanged").await.ok()?;
        let reply = proxy.call_method("GetGlobalEngine", &()).await.ok()?;
        let body = reply.body();
        let Variant::Structure(descriptor) = body.deserialize::<Variant<'_>>().ok()? else {
            return None;
        };
        let Variant::Str(name) = descriptor.fields().get(2)? else {
            return None;
        };
        (name.as_str() != "quills").then_some(changes)
    })
    .await
    .ok()??;
    window
        .upgrade_in_event_loop(|w| w.global::<State>().set_source_issue(SourceIssue::Inactive))
        .ok()?;
    while let Some(event) = changes.next().await {
        if event.body().deserialize::<&str>().ok() == Some("quills") {
            break;
        }
    }
    Some(())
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

async fn check_health(window: &slint::Weak<SettingsWindow>) {
    while let Ok(status) = timeout(Duration::from_millis(800), platform::management::health()).await
    {
        let (message, retry) = status.unwrap_or_default();
        let sent = window.upgrade_in_event_loop(move |w| {
            let state = w.global::<State>();
            if message.is_empty() && state.get_practice_limited() {
                state.invoke_prepare_practice(true);
            }
            state.set_health(message.into());
        });
        if sent.is_err() || retry == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_secs(retry)).await;
    }
}

async fn check_gnome(window: &slint::Weak<SettingsWindow>) {
    if !std::env::var("XDG_CURRENT_DESKTOP")
        .is_ok_and(|v| v.split(':').any(|s| s.eq_ignore_ascii_case("GNOME")))
    {
        return;
    }
    let mut issue = check().await;
    if issue == SourceIssue::Inactive {
        wait_for_selection(window).await;
        issue = SourceIssue::None;
    }
    let _ = window.upgrade_in_event_loop(move |w| w.global::<State>().set_source_issue(issue));
}

impl Ui {
    pub(super) fn check_source(&self) {
        let weak = self.window.clone();
        let task = self.rt.spawn(async move {
            tokio::join!(check_health(&weak), check_gnome(&weak));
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
        assert_eq!(
            source_issue("[('xkb', 'us'), ('ibus', 'quills')]\n"),
            SourceIssue::Inactive
        );
        for value in ["", "unavailable"] {
            assert_eq!(source_issue(value), SourceIssue::None);
        }
    }
}
