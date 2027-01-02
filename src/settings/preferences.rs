//! The desktop picker reads launcher names only. Rules always use the
//! application ID reported by IBus, never a window title or an executable.
use super::{AppOption, AppRow, ConflictRow, Preferences, SettingsWindow, State, Ui};
use crate::{
    config::{Config, Mode, SyncConfig, valid_app_id},
    engine::learning::Preference,
    platform::management,
    storage::{Record, Request, replicas::Conflict},
    sync::{Credentials, authorize},
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::rc::Rc;
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
};
use tokio::runtime::Handle;

impl Ui {
    pub(super) fn refresh_app_rules(self: &Rc<Self>) {
        let before = self.saved.borrow().apps.clone();
        let paths = self.paths.clone();
        let read = self.rt.spawn_blocking(move || Config::load(&paths));
        let weak = Rc::downgrade(self);
        let _ = slint::spawn_local(async move {
            let Ok((current, None)) = read.await else {
                return;
            };
            let Some(ui) = weak.upgrade() else { return };
            if current.apps == before
                || ui.pending.borrow().is_some()
                || ui.saved.borrow().apps != before
                || ui.draft.borrow().apps != before
            {
                return;
            }
            if let Some(window) = ui.window.upgrade() {
                app_list(&window.global::<State>(), &current);
                ui.saved.borrow_mut().apps.clone_from(&current.apps);
                ui.draft.borrow_mut().apps = current.apps;
            }
        });
    }
}

pub(super) fn app_list(s: &State, config: &Config) {
    let rules = config
        .apps
        .iter()
        .map(|(name, rule)| AppRow {
            id: name.as_str().into(),
            mode: match rule.mode {
                None => 0,
                Some(Mode::Chinese) => 1,
                Some(Mode::English) => 2,
                Some(Mode::Bypass) => 3,
            },
            no_learn: rule.disable_learning,
        })
        .collect::<Vec<_>>();
    s.set_rules(ModelRc::new(VecModel::from(rules)));
}

pub(super) fn preference_label(state: &Preference) -> (i32, &'static str) {
    match state {
        Preference::Pin(_) => (0, tr!("Pinned")),
        Preference::Demote => (1, tr!("Demoted")),
        Preference::Hide => (2, tr!("Hidden")),
        Preference::Normal => (3, tr!("Default")),
    }
}

fn describe(record: Option<Record>) -> String {
    match record {
        Some(Record::Word(w)) => format!("{} · {} · {}  {}", w.text, w.py, w.weight, w.note),
        Some(Record::Phrase(p)) => format!("{} → {} · {}", p.code, p.text, p.rank),
        Some(Record::Pref(p)) => {
            let (_, pref) = preference_label(&p.state);
            let word = p.key.replace('\t', " · ");
            format!("{} · {} · {} · {}", p.scheme, p.input, word, pref)
        }
        None => tr!("Deleted").into(),
    }
}

pub(super) fn conflicts(s: &State, pending: Vec<Conflict>) {
    let entries = pending
        .into_iter()
        .map(|c| ConflictRow {
            id: c.remote.id.into(),
            local: match c.local {
                Some(change) => describe(change.record).into(),
                None => tr!("No local copy").into(),
            },
            remote: describe(c.remote.record).into(),
        })
        .collect::<Vec<_>>();
    s.set_conflict_id("".into());
    s.set_confirm("".into());
    s.set_notice(
        if entries.is_empty() {
            tr!("No conflicts")
        } else {
            tr!("Choose which version to keep for each entry.")
        }
        .into(),
    );
    s.set_conflicts(ModelRc::new(VecModel::from(entries)));
}

fn desktop_name(contents: &str, en: bool) -> Option<&str> {
    let mut base = None;
    let mut localized = None;
    let mut simplified = None;
    let mut generic = None;
    let mut application = false;
    let mut group = false;
    for line in contents.lines().map(str::trim) {
        if line.starts_with('[') {
            group = line == "[Desktop Entry]";
            continue;
        }
        if !group {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match key.trim() {
            "Type" => application = value == "Application",
            "Hidden" | "NoDisplay" if value.eq_ignore_ascii_case("true") => return None,
            "Name" => base = Some(value),
            "Name[zh_SG]" if !en => localized = Some(value),
            "Name[zh_CN]" if !en => simplified = Some(value),
            "Name[zh]" if !en => generic = Some(value),
            "Name[en]" if en => localized = Some(value),
            _ => {}
        }
    }
    localized
        .or(simplified)
        .or(generic)
        .or(base)
        .filter(|name| application && name.len() <= 256 && !name.contains(char::is_control))
}

fn roots() -> Vec<PathBuf> {
    let mut roots = directories::BaseDirs::new()
        .map(|base| vec![base.data_dir().to_owned()])
        .unwrap_or_default();
    let data = env::var_os("XDG_DATA_DIRS")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    roots.extend(env::split_paths(&data).filter(|p| p.is_absolute()));
    roots
}

fn desktop_entries(roots: &[PathBuf], en: bool) -> Vec<(String, String)> {
    let mut seen = BTreeSet::new();
    let mut entries = Vec::new();
    for dir in roots {
        let Ok(files) = fs::read_dir(dir.join("applications")) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            let Some(id) = application_id(&path) else {
                continue;
            };
            // User overrides, including hidden launchers, take precedence.
            if !seen.insert(id.to_owned())
                || !fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= 256 * 1024)
            {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&path)
                && let Some(name) = desktop_name(&text, en)
            {
                entries.push((name.to_owned(), id.to_owned()));
            }
        }
    }
    entries.sort_by_cached_key(|(name, id)| (name.to_lowercase(), id.clone()));
    entries
}

fn application_id(path: &Path) -> Option<&str> {
    let id = path.file_name()?.to_str()?.strip_suffix(".desktop")?;
    valid_app_id(id).then_some(id)
}

async fn recent_apps() -> Option<Vec<String>> {
    let bus = zbus::Connection::session().await.ok()?;
    management::remote(&bus, &Request::RecentApps)
        .await
        .ok()?
        .data()
        .ok()
}

fn app_options(mut installed: Vec<(String, String)>, recent: Vec<String>) -> Vec<AppOption> {
    let mut entries = Vec::with_capacity(installed.len() + recent.len());
    for id in recent.into_iter().filter(|id| valid_app_id(id)) {
        let name = installed
            .iter()
            .position(|(_, key)| key == &id)
            .map(|i| installed.remove(i).0)
            .unwrap_or_else(|| id.clone());
        entries.push(AppOption {
            name: name.into(),
            id: id.into(),
            recent: true,
        });
    }
    entries.extend(installed.into_iter().map(|(name, id)| AppOption {
        name: name.into(),
        id: id.into(),
        recent: false,
    }));
    entries
}

fn filter(window: &SettingsWindow, query: &str) {
    let prefs = window.global::<Preferences>();
    if prefs.get_scanning() {
        // The scan will use the latest search text when it completes.
        return;
    }
    let query = query.trim().to_lowercase();
    let apps = prefs
        .get_applications()
        .iter()
        .filter(|app| {
            app.name.to_lowercase().contains(&query) || app.id.to_lowercase().contains(&query)
        })
        .collect::<Vec<_>>();
    prefs.set_matches(ModelRc::new(VecModel::from(apps)));
}

pub(super) fn install(window: &SettingsWindow, rt: Handle) {
    let prefs = window.global::<Preferences>();
    let weak = window.as_weak();
    let loader = rt.clone();
    prefs.on_load_apps(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let p = window.global::<Preferences>();
        if p.get_scanning() {
            return;
        }
        p.set_scanning(true);
        let state = window.global::<State>();
        let en = state.get_en();
        let include_recent = state.get_learning() && !state.get_privacy();
        let handle = weak.clone();
        let installed = loader.spawn_blocking(move || desktop_entries(&roots(), en));
        loader.spawn(async move {
            let recent = if include_recent {
                tokio::time::timeout(std::time::Duration::from_millis(500), recent_apps())
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_default()
            } else {
                vec![]
            };
            let entries = installed.await.unwrap_or_default();
            let _ = handle.upgrade_in_event_loop(move |w| {
                let p = w.global::<Preferences>();
                p.set_scanning(false);
                let s = w.global::<State>();
                if s.get_en() != en {
                    p.invoke_load_apps();
                    return;
                }
                let recent = if s.get_privacy() || !s.get_learning() {
                    vec![]
                } else {
                    recent
                };
                let entries = app_options(entries, recent);
                p.set_applications(ModelRc::new(VecModel::from(entries)));
                filter(&w, &p.get_query());
            });
        });
    });
    let weak = window.as_weak();
    prefs.on_search_apps(move |query| {
        if let Some(w) = weak.upgrade() {
            filter(&w, &query);
        }
    });
    let weak = window.as_weak();
    prefs.on_title_for(move |id| {
        if let Some(window) = weak.upgrade()
            && let Some(app) = window
                .global::<Preferences>()
                .get_applications()
                .iter()
                .find(|entry| entry.id == id && entry.name != id)
        {
            return format!("{} · {}", app.name, id).into();
        }
        id
    });
    let weak = window.as_weak();
    prefs.on_choose_app(move |id| {
        let Some(window) = weak.upgrade() else {
            return false;
        };
        let s = window.global::<State>();
        let id = id.trim();
        let rule = s.get_rules().iter().find(|r| r.id.as_str() == id);
        if rule.is_none() && !valid_app_id(id) {
            s.set_notice(
                tr!("Use letters, numbers, dots, dashes and underscores in the app ID.").into(),
            );
            return false;
        }
        s.set_app(id.into());
        s.set_mode(rule.as_ref().map_or(0, |row| row.mode));
        s.set_no_learn(rule.as_ref().is_some_and(|row| row.no_learn));
        window.global::<Preferences>().set_existing(rule.is_some());
        true
    });
    let weak = window.as_weak();
    prefs.on_authorize(move |url, user, password, passphrase| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let p = window.global::<Preferences>();
        let state = window.global::<State>();
        if p.get_authorizing() || state.get_sync() {
            return;
        }
        // Keep the URL out of the auto-saved config until validation and
        // authorization succeed. The sync subprocess alone contacts WebDAV.
        let url = url.trim().to_owned();
        let config = Config {
            sync: SyncConfig {
                enabled: true,
                url: url.clone(),
                preferences: false,
            },
            ..Config::default()
        };
        if config.validate().is_err() {
            p.set_auth_message(
                tr!("Enter an HTTPS file URL without a username, password or query.").into(),
            );
            return;
        }
        if user.trim().is_empty() || password.is_empty() || passphrase.chars().count() < 12 {
            p.set_auth_message(
                tr!("Enter your username, password and a separate passphrase of at least 12 characters.").into(),
            );
            return;
        }
        let credentials = Credentials {
            username: user.trim().to_owned(),
            password: password.into(),
            passphrase: passphrase.into(),
        };
        let original_url = state.get_url().to_string();
        p.set_authorizing(true);
        p.set_auth_message(SharedString::default());
        let handle = weak.clone();
        rt.spawn(async move {
            let result = authorize(&url, credentials).await;
            let _ = handle.upgrade_in_event_loop(move |w| {
                let p = w.global::<Preferences>();
                let s = w.global::<State>();
                p.set_authorizing(false);
                if result.is_err() {
                    p.set_auth_message(
                        tr!("Could not save credentials. Check the address and unlock your keyring.").into(),
                    );
                    return;
                }
                p.set_editing(false);
                // A restore or reset can finish while the keyring is open.
                if s.get_sync() || s.get_url().as_str() != original_url {
                    s.set_notice(
                        tr!("Credentials saved. Sync settings changed, so the address was not replaced.").into(),
                    );
                    return;
                }
                s.set_url(url.into());
                s.set_notice(
                    tr!("Credentials saved. Enable sync to connect.").into(),
                );
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::with_english;

    #[test]
    fn switching_languages_keeps_preference_ids_and_user_text() {
        let state = Preference::Pin(2);
        let describe_pin = || {
            describe(Some(Record::Pref(crate::storage::Pref {
                scheme: "full".into(),
                input: "yinling".into(),
                key: "银翎\tyin ling".into(),
                state,
            })))
        };
        let english = with_english(true, || {
            assert_eq!(preference_label(&state), (0, "Pinned"));
            describe_pin()
        });
        let chinese = with_english(false, || {
            assert_eq!(preference_label(&state).0, 0);
            describe_pin()
        });
        assert_eq!(english, "full · yinling · 银翎 · yin ling · Pinned");
        assert!(chinese.starts_with("full · yinling · 银翎 · yin ling · "));
        assert_ne!(english, chinese);
    }

    #[test]
    fn singapore_launcher_name_takes_precedence_in_chinese() {
        let app = "[Desktop Entry]\nType=Application\nName=Mail\nName[zh_SG]=电邮\nName[zh_CN]=邮件\nName[zh]=邮件";
        assert_eq!(desktop_name(app, false), Some("电邮"));
        assert_eq!(desktop_name(app, true), Some("Mail"));
    }

    #[test]
    fn recent_ids_keep_the_reported_spelling_and_precede_other_launchers() {
        let apps = app_options(
            vec![
                ("Browser".into(), "browser".into()),
                ("Editor".into(), "org.Editor".into()),
            ],
            vec!["org.Editor".into(), "Unknown ID".into(), "editor".into()],
        );
        assert_eq!(
            apps.iter()
                .map(|app| (app.name.as_str(), app.id.as_str(), app.recent))
                .collect::<Vec<_>>(),
            [
                ("Editor", "org.Editor", true),
                ("editor", "editor", true),
                ("Browser", "browser", false)
            ]
        );
    }

    #[test]
    fn picker_uses_localized_visible_launchers_and_respects_overrides() {
        let temp = tempfile::tempdir().unwrap();
        let roots = [temp.path().join("user"), temp.path().join("system")];
        for root in &roots {
            fs::create_dir_all(root.join("applications")).unwrap();
        }
        let app = "[Desktop Entry]\nType=Application\nName=Editor\nName[zh_CN]=编辑器\n[Desktop Action New]\nName=New window";
        fs::write(roots[1].join("applications/com.editor.desktop"), app).unwrap();
        fs::write(roots[1].join("applications/hidden.desktop"), app).unwrap();
        fs::write(
            roots[0].join("applications/hidden.desktop"),
            "[Desktop Entry]\nHidden=true",
        )
        .unwrap();
        fs::write(
            roots[1].join("applications/background.desktop"),
            format!("[Desktop Entry]\nNoDisplay=true\n{app}"),
        )
        .unwrap();
        assert_eq!(
            desktop_entries(&roots, false),
            [("编辑器".into(), "com.editor".into())]
        );
        assert_eq!(
            desktop_entries(&roots, true),
            [("Editor".into(), "com.editor".into())]
        );
        assert!(!valid_app_id("org name"));
        assert!(valid_app_id("org.sample-App_3"));
    }
}
