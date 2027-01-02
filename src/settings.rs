//! The UI runs on the main thread. All management calls return through the
//! event loop, and the practice session has no connection to the writer.
mod candidates;
mod dictionary;
mod editing;
mod keys;
mod practice;
mod preferences;
mod search;
mod setup;
mod updates;
mod window;

use window::{Page, WindowState};

use crate::{
    config::{AppRule, Config, Fuzzy, Mode, PageKeys, Scheme},
    engine::pinyin,
    paths::{self, AppPaths},
    platform,
    storage::{Reply, Request, Scope},
};
use anyhow::{Context, Result, bail, ensure};
use slint::{ComponentHandle, ModelRc, SharedString, winit_030::WinitWindowAccessor};
use std::{cell::RefCell, collections::BTreeMap, fs, path::PathBuf, rc::Rc};
use tokio::runtime::{Handle, Runtime};

slint::include_modules!();
const NAME: &str = "org.quills.Settings";
const PATH: &str = "/org/quills/Settings";
struct Activation(parking_lot::Mutex<slint::Weak<SettingsWindow>>);

#[zbus::interface(name = "org.quills.Settings")]
impl Activation {
    fn activate(&self) {
        let _ = self.0.lock().upgrade_in_event_loop(|w| {
            let _ = w.show();
            w.window().with_winit_window(|win| {
                win.set_minimized(false);
                win.focus_window();
            });
        });
    }
}

pub fn run(paths: AppPaths, rt: &Runtime) -> Result<()> {
    let bus = rt.block_on(zbus::Connection::session()).ok();
    if let Some(bus) = &bus {
        match rt
            .block_on(bus.request_name_with_flags(NAME, zbus::fdo::RequestNameFlags::DO_NOT_QUEUE))
        {
            Ok(_) => {}
            Err(zbus::Error::NameTaken) => {
                rt.block_on(platform::management::wait_ready(bus, NAME, PATH))?;
                rt.block_on(bus.call_method(Some(NAME), PATH, Some(NAME), "Activate", &()))?;
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        }
    }
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("femtovg".into())
        .select()?;
    slint::set_xdg_app_id(NAME)?;
    let window = SettingsWindow::new()?;
    search::install(&window);
    keys::install(&window);
    preferences::install(&window, rt.handle().clone());
    window::install(&window);
    if let Some(bus) = &bus {
        candidates::install(&window, bus.clone(), rt.handle().clone());
        rt.block_on(
            bus.object_server()
                .at(PATH, Activation(parking_lot::Mutex::new(window.as_weak()))),
        )?;
    }
    let (config, warning) = Config::load(&paths);
    let s = window.global::<State>();
    s.set_version(env!("CARGO_PKG_VERSION").into());
    s.set_notice(warning.unwrap_or_default().into());
    select_language(config.language == "en")?;
    fill(&s, &config, None);
    let ui = Rc::new(Ui {
        paths: paths.clone(),
        window: window.as_weak(),
        rt: rt.handle().clone(),
        saved: RefCell::new(config.clone()),
        pending: RefCell::new(None),
        source_check: RefCell::new(None),
        draft: RefCell::new(config),
        practice: RefCell::default(),
    });
    dictionary::install(&window, ui.clone());
    let controller = ui.clone();
    s.on_action(move |cmd| {
        let Some(w) = controller.window.upgrade() else {
            return;
        };
        let state = w.global::<State>();
        if let Err(e) = controller.act(&state, cmd.as_str()) {
            state.set_notice(e.to_string().into());
        }
    });
    practice::install(&s, ui.clone());
    // Restored pages may request data as soon as they are constructed.
    WindowState::restore(&paths, &window);
    ui.check_source();
    if Page::from(s.get_page()) == Page::About {
        ui.act(&s, "update-status")?;
    }
    window.run()?;
    WindowState::save(&paths, &window)?;
    drop(bus);
    Ok(())
}

fn pairs(map: &BTreeMap<String, String>) -> SharedString {
    map.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(", ")
        .into()
}
fn parse_pairs(s: SharedString) -> Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    for item in s.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (key, value) = item
            .split_once('=')
            .context(tr!("Use key=value and separate entries with commas"))?;
        ensure!(
            result
                .insert(key.trim().to_owned(), value.trim().to_owned())
                .is_none(),
            tr!("Duplicate setting")
        );
    }
    Ok(result)
}
fn scheme(n: i32) -> Scheme {
    match n {
        1 => Scheme::Xiaohe,
        2 => Scheme::Ziranma,
        3 => Scheme::Microsoft,
        4 => Scheme::Custom,
        _ => Scheme::Full,
    }
}
fn preview(s: &State, c: &Config) {
    s.set_preview(
        ["ni", "hao", "xin", "jia", "po", "an", "quan"]
            .map(|py| format!("{py} → {}", pinyin::double(py, c)))
            .join("     ")
            .into(),
    );
}
fn select_language(english: bool) -> Result<()> {
    slint::select_bundled_translation(if english { "en" } else { "zh" })?;
    crate::i18n::set_english(english);
    Ok(())
}

fn fill_input(s: &State, c: &Config, only: Option<InputGroup>) {
    let include = |group| only.is_none_or(|selected| selected == group);
    if include(InputGroup::Basics) {
        s.set_scheme(c.scheme as i32);
        s.set_keymap(pairs(&c.keymap));
        s.set_punctuation(c.chinese_punctuation);
        s.set_full_width(c.full_width);
        preview(s, c);
    }
    if include(InputGroup::Candidates) {
        s.set_count(c.page_size as i32);
        s.set_page_keys(c.effective_page_keys() as i32);
        s.set_layout(if c.follow_panel {
            0
        } else if c.vertical {
            2
        } else {
            1
        });
    }
    if include(InputGroup::Assistance) {
        s.set_correction(c.correction);
        s.set_completion(c.completion);
        s.set_technical(c.technical);
        s.set_annotations(c.annotations);
        s.set_rerank(c.rerank);
    }
    if include(InputGroup::Fuzzy) {
        s.set_fuzzy_z(c.fuzzy.z_zh);
        s.set_fuzzy_c(c.fuzzy.c_ch);
        s.set_fuzzy_s(c.fuzzy.s_sh);
        s.set_fuzzy_n(c.fuzzy.n_l);
        s.set_fuzzy_an(c.fuzzy.an_ang);
        s.set_fuzzy_en(c.fuzzy.en_eng);
        s.set_fuzzy_in(c.fuzzy.in_ing);
    }
    if include(InputGroup::Shortcuts) {
        s.set_quick_select(c.quick_select);
        s.set_shortcuts(pairs(&c.shortcuts));
    }
}

fn fill(s: &State, c: &Config, only: Option<Page>) {
    let include = |page| only.is_none_or(|selected| selected == page);
    if include(Page::General) {
        s.set_en(c.language == "en");
        s.set_appearance(if c.follow_system {
            0
        } else if c.dark {
            2
        } else {
            1
        });
        s.set_active(c.enabled);
        s.set_english(c.mode == Mode::English);
        s.set_practice_english(c.mode == Mode::English);
        s.set_traditional(c.traditional);
    }
    if include(Page::Input) {
        fill_input(s, c, only.map(|_| s.get_reset_group()));
    }
    if include(Page::Dictionaries) {
        s.set_developer(c.developer);
        dictionary::fill(s, c);
    }
    if include(Page::Apps) {
        s.set_remember(c.remember);
        s.set_presets(c.developer_preset);
        preferences::app_list(s, c);
    }
    if include(Page::Privacy) {
        s.set_learning(c.learning);
        s.set_privacy(c.privacy);
        s.set_surrounding(c.surrounding);
        s.set_diagnostic_log(c.diagnostic_log);
        s.set_url(c.sync.url.as_str().into());
        s.set_sync(c.sync.enabled);
        s.set_prefs(c.sync.preferences);
    }
}

fn read(s: &State, mut c: Config) -> Result<Config> {
    c.enabled = s.get_active();
    c.mode = if s.get_english() {
        Mode::English
    } else {
        Mode::Chinese
    };
    c.traditional = s.get_traditional();
    c.follow_system = s.get_appearance() == 0;
    c.dark = s.get_appearance() == 2;
    c.language = if s.get_en() { "en" } else { "zh" }.to_owned();
    c.scheme = scheme(s.get_scheme());
    c.keymap = parse_pairs(s.get_keymap())?;
    c.shortcuts = parse_pairs(s.get_shortcuts())?;
    c.correction = s.get_correction();
    c.technical = s.get_technical();
    c.chinese_punctuation = s.get_punctuation();
    c.full_width = s.get_full_width();
    c.fuzzy = Fuzzy {
        z_zh: s.get_fuzzy_z(),
        c_ch: s.get_fuzzy_c(),
        s_sh: s.get_fuzzy_s(),
        n_l: s.get_fuzzy_n(),
        an_ang: s.get_fuzzy_an(),
        en_eng: s.get_fuzzy_en(),
        in_ing: s.get_fuzzy_in(),
    };
    c.page_size = s.get_count() as usize;
    let selected = keys::page_keys(s.get_page_keys());
    c.quick_select = s.get_quick_select();
    // Editing a primary shortcut must not silently change the selected pair.
    if c.page_keys != Some(selected) {
        c.page_keys = (selected != PageKeys::default_for(&c.shortcuts)).then_some(selected);
    }
    c.follow_panel = s.get_layout() == 0;
    if !c.follow_panel {
        c.vertical = s.get_layout() == 2;
    }
    c.annotations = s.get_annotations();
    c.completion = s.get_completion();
    c.rerank = s.get_rerank();
    c.developer = s.get_developer();
    c.spellings = dictionary::spellings(s);
    c.remember = s.get_remember();
    c.developer_preset = s.get_presets();
    c.learning = s.get_learning();
    c.privacy = s.get_privacy();
    c.surrounding = s.get_surrounding();
    c.diagnostic_log = s.get_diagnostic_log();
    c.sync.enabled = s.get_sync();
    c.sync.url = s.get_url().trim().to_owned();
    c.sync.preferences = s.get_prefs();
    c.validate()?;
    Ok(c)
}

struct Ui {
    paths: AppPaths,
    rt: Handle,
    draft: RefCell<Config>,
    saved: RefCell<Config>,
    pending: RefCell<Option<Config>>,
    source_check: RefCell<Option<tokio::task::JoinHandle<()>>>,
    practice: RefCell<practice::Practice>,
    window: slint::Weak<SettingsWindow>,
}

impl Ui {
    fn doctor(&self) {
        let weak = self.window.clone();
        let p = self.paths.clone();
        self.rt.spawn(async move {
            let report = crate::cli::doctor(&p).await;
            let _ = weak
                .upgrade_in_event_loop(move |w| w.global::<State>().set_diagnostic(report.into()));
        });
    }

    fn send(&self, r: Request, action: &str) {
        self.send_armed(r, action, None);
    }

    fn request(
        &self,
        r: Request,
        done: impl FnOnce(SettingsWindow, Result<Reply>) + Send + 'static,
    ) {
        let paths = self.paths.clone();
        let weak = self.window.clone();
        let changes_dictionaries = r.changes_dictionaries();
        self.rt.spawn(async move {
            let reply = platform::request(&paths, r).await.map_err(|error| {
                // The service already localizes these messages. Keep the
                // transport details in the error chain, away from the editor.
                let text = error.to_string();
                match text.strip_prefix("org.freedesktop.DBus.Error.Failed: ") {
                    Some(message) => error.context(message.to_owned()),
                    None => error,
                }
            });
            let _ = weak.upgrade_in_event_loop(move |w| {
                if changes_dictionaries && reply.is_ok() {
                    w.global::<State>().invoke_prepare_practice(true);
                }
                done(w, reply);
            });
        });
    }

    fn send_armed(&self, r: Request, action: &str, approval: Option<String>) {
        let action = action.to_owned();
        let phrases = matches!(r, Request::ImportPhrases { .. });
        let clears_words = matches!(
            r,
            Request::Clear {
                scope: Scope::Words | Scope::All
            }
        );
        let english = crate::i18n::is_english();
        let extension = match &r {
            Request::InstallDomain { name, file } => Some((name.clone(), file.clone())),
            Request::RemoveDomain { name } => Some((name.clone(), PathBuf::new())),
            _ => None,
        };
        self.request(r, move |w, reply| {
            let s = w.global::<State>();
            if matches!(action.as_str(), "import" | "undo-import") {
                s.set_importing(false);
            }
            if let Ok(result) = &reply {
                if action == "import"
                    && let Ok(token) = result.data::<String>()
                {
                    s.set_undo_import(token.into());
                    s.set_undo_phrases(phrases);
                }
                if clears_words
                    || action == "undo-import"
                    || (action == "restore" && result.data::<Scope>().ok() != Some(Scope::Config))
                {
                    s.set_undo_import("".into());
                }
            }
            if action == "status" && s.get_en() != english {
                return;
            }
            if action == "save" {
                if let Err(error) = reply {
                    s.set_save_error(tf!("Changes not saved: {}", error).into());
                    s.invoke_action("save-failed".into());
                } else {
                    s.invoke_action("saved".into());
                }
                return;
            }
            // Delayed extension replies must not clear a newly selected file
            // or dismiss another page's confirmation.
            let dictionary = w.global::<Dictionary>();
            if let Some((name, file)) = extension
                && (Page::from(s.get_page()) != Page::Dictionaries
                    || dictionary.get_tab() != 2
                    || s.get_domain() != name
                    || file != std::path::Path::new(s.get_file().as_str()))
            {
                return;
            }
            if reply.is_ok()
                && matches!(
                    action.as_str(),
                    "import" | "undo-import" | "restore" | "clear"
                )
                && Page::from(s.get_page()) == Page::Dictionaries
                && dictionary.get_tab() < 2
            {
                dictionary.invoke_search();
            }
            if let Some(key) = approval {
                if s.get_confirm().as_str() != format!("pending|{key}") {
                    return;
                }
                s.set_confirm(if reply.is_ok() {
                    key.into()
                } else {
                    SharedString::default()
                });
            }
            if let Err(err) = reply.and_then(|r| show_reply(&s, r, &action)) {
                s.set_notice(err.to_string().into());
            }
        });
    }

    fn refresh_language(&self, s: &State) -> Result<()> {
        if s.get_en() == crate::i18n::is_english() {
            return Ok(());
        }
        select_language(s.get_en())?;
        // Invalidate previously rendered text, keeping all user input intact.
        s.set_confirm("".into());
        s.set_notice("".into());
        s.set_file_preview("".into());
        s.set_status("".into());
        s.set_diagnostic("".into());
        s.set_update_status("".into());
        s.set_conflicts(ModelRc::default());
        s.set_conflict_id("".into());
        if let Some(w) = self.window.upgrade() {
            w.global::<Dictionary>().invoke_clear_search();
            let p = w.global::<Preferences>();
            p.set_auth_message("".into());
            p.set_applications(ModelRc::default());
        }
        Ok(())
    }

    fn act(self: &Rc<Self>, s: &State, action: &str) -> Result<()> {
        if action == "close" && s.get_proxy_dirty() {
            updates::save_proxy(self, s);
        }
        if action == "check-source" {
            self.check_source();
            self.refresh_app_rules();
            if Page::from(s.get_page()) == Page::About && s.get_update_supported() {
                updates::refresh_engine(self);
            }
            return Ok(());
        }
        if action == "open-keyboard" {
            self.open_keyboard();
            return Ok(());
        }
        if action == "minimize" {
            // Wayland cannot report a restored state. Send a fresh request on each click.
            if let Some(w) = self.window.upgrade() {
                w.window().with_winit_window(|win| win.set_minimized(true));
            }
            return Ok(());
        }
        if matches!(
            action,
            "autosave" | "saved" | "save-failed" | "close" | "discard-drafts"
        ) {
            return self.save(s, action);
        }
        if action.starts_with("update-") {
            return updates::request(self, s, action);
        }
        if let Some(kind) = action.strip_prefix("browse-") {
            return self.browse(s, kind);
        }
        if action == "install" {
            dictionary::prepare_install(s)?;
        }
        let file = || -> Result<PathBuf> {
            let p = PathBuf::from(s.get_file().as_str());
            ensure!(p.is_absolute(), tr!("Enter an absolute file path first"));
            Ok(p)
        };
        let scope = match s.get_scope() {
            1 => Scope::Words,
            2 => Scope::Preferences,
            3 => Scope::Learning,
            4 => Scope::Config,
            _ => Scope::All,
        };
        if matches!(
            action,
            "preview-import" | "import" | "preview-restore" | "restore"
        ) {
            let path = file()?;
            let metadata = fs::metadata(&path)?;
            ensure!(metadata.is_file(), tr!("Choose a regular file"));
            let import = action.ends_with("import");
            let key = format!(
                "{import}|{}|{}|{}|{}|{:?}",
                path.display(),
                s.get_overwrite(),
                s.get_transfer_phrases(),
                metadata.len(),
                metadata.modified()?
            );
            if action.starts_with("preview-") || s.get_confirm().as_str() != key {
                let (request, preview) = if import {
                    (
                        Request::import(path, false, s.get_overwrite(), s.get_transfer_phrases()),
                        "preview-import",
                    )
                } else {
                    (
                        Request::Restore {
                            file: path,
                            apply: false,
                        },
                        "preview-restore",
                    )
                };
                s.set_confirm(format!("pending|{key}").into());
                s.set_file_preview(tr!("Inspecting…").into());
                self.send_armed(request, preview, Some(key));
                return Ok(());
            }
        }
        if matches!(action, "remove" | "clear" | "install" | "remote" | "local") {
            let key = format!(
                "{action}|{}|{}|{:?}|{}|{}",
                s.get_file(),
                s.get_domain(),
                scope,
                s.get_conflict_id(),
                s.get_overwrite()
            );
            if key.as_str() != s.get_confirm().as_str() {
                s.set_confirm(key.into());
                if action == "clear" {
                    let scope = match scope {
                        Scope::All => tr!("words, phrases, preferences and learned frequencies"),
                        Scope::Words => tr!("words and phrases"),
                        Scope::Preferences => tr!("candidate preferences"),
                        Scope::Learning => tr!("learned frequencies"),
                        Scope::Config => bail!(tr!("Reset settings one page at a time")),
                    };
                    let msg = tf!(
                        "This will clear local {}. Backups remain intact. The remote file stays in place. Deletions of synced entries will propagate at the next sync.",
                        scope
                    );
                    s.set_file_preview(msg.into());
                }
                s.set_notice(tr!("Click the same button again to confirm.").into());
                return Ok(());
            }
        }
        if !matches!(action, "reset" | "list") {
            s.set_confirm("".into());
        }
        let request = match action {
            "reset" => {
                let page = Page::from(s.get_page());
                if s.get_confirm() != "reset" {
                    return Ok(());
                }
                if page == Page::Apps {
                    self.draft.borrow_mut().apps.clear();
                }
                if page == Page::Dictionaries {
                    self.draft.borrow_mut().inactive_domains.clear();
                }
                let mut defaults = Config::default();
                if page == Page::Input && s.get_reset_group() == InputGroup::Candidates {
                    defaults.shortcuts = parse_pairs(s.get_shortcuts())?;
                }
                fill(s, &defaults, Some(page));
                s.set_confirm("".into());
                s.set_notice("".into());
                return self.save(s, "autosave");
            }
            "reload" => {
                let (c, warning) = Config::load(&self.paths);
                fill(s, &c, None);
                self.refresh_language(s)?;
                self.saved.replace(c.clone());
                self.draft.replace(c);
                s.set_save_failed(false);
                s.set_closing(false);
                s.set_notice(warning.unwrap_or_default().into());
                self.clear_practice(s);
                return Ok(());
            }
            "clear-practice" => {
                self.clear_practice(s);
                return Ok(());
            }
            "preview" => {
                let cfg = Config {
                    scheme: scheme(s.get_scheme()),
                    keymap: parse_pairs(s.get_keymap())?,
                    ..Default::default()
                };
                cfg.validate()?;
                preview(s, &cfg);
                s.set_notice("".into());
                return Ok(());
            }
            "rule" | "unrule" => {
                let id = s.get_app().trim().to_string();
                ensure!(!id.is_empty(), tr!("Enter an app ID"));
                let mut c = self.draft.borrow_mut();
                if action == "rule" {
                    c.apps.insert(
                        id,
                        AppRule {
                            mode: match s.get_mode() {
                                1 => Some(Mode::Chinese),
                                2 => Some(Mode::English),
                                3 => Some(Mode::Bypass),
                                _ => None,
                            },
                            disable_learning: s.get_no_learn(),
                        },
                    );
                } else {
                    c.apps.remove(&id);
                }
                preferences::app_list(s, &c);
                drop(c);
                return self.save(s, "autosave");
            }
            "spelling-add" | "spelling-remove" => {
                dictionary::edit_spelling(s, action)?;
                return self.save(s, "autosave");
            }
            "enable" | "disable" => {
                let name = s.get_domain().to_string();
                ensure!(!name.is_empty(), tr!("Enter a dictionary ID"));
                let mut c = self.draft.borrow_mut();
                c.inactive_domains.retain(|x| *x != name);
                if action == "disable" {
                    c.inactive_domains.push(name);
                }
                dictionary::set_active(s, &c);
                drop(c);
                return self.save(s, "autosave");
            }
            "list" => Request::List,
            "install" => Request::InstallDomain {
                name: s.get_domain().to_string(),
                file: file()?,
            },
            "remove" => Request::RemoveDomain {
                name: s.get_domain().to_string(),
            },
            "import" => Request::import(file()?, true, s.get_overwrite(), s.get_transfer_phrases()),
            "undo-import" => Request::UndoImport {
                token: s.get_undo_import().to_string(),
            },
            "export" => Request::export(file()?, false, s.get_transfer_phrases()),
            "backup" => Request::Backup {
                file: file()?,
                scope,
            },
            "restore" => Request::Restore {
                file: file()?,
                apply: true,
            },
            "clear" => Request::Clear { scope },
            "conflicts" => Request::Conflicts,
            "local" | "remote" => Request::Resolve {
                id: s.get_conflict_id().into(),
                remote: action == "remote",
            },
            "doctor" => {
                self.check_source();
                self.doctor();
                self.send(Request::Status, "status");
                return Ok(());
            }
            "diagnostic" => {
                paths::atomic_write(&file()?, s.get_diagnostic().as_bytes(), false)?;
                s.set_notice(tr!("Redacted diagnostics exported").into());
                return Ok(());
            }
            "sync" => {
                ensure!(
                    !s.get_saving() && !s.get_save_failed(),
                    tr!("Wait for settings to be saved before syncing")
                );
                let weak = self.window.clone();
                self.rt.spawn(async move {
                    let message = match std::env::current_exe() {
                        Ok(exe) => {
                            match tokio::process::Command::new(exe).arg("sync").output().await {
                                Ok(r) if r.status.success() => {
                                    String::from_utf8_lossy(&r.stdout).trim().to_owned()
                                }
                                _ => tr!("Sync incomplete. Check your connection, credentials and conflicts.").into(),
                            }
                        }
                        Err(_) => tr!("Could not start sync").into(),
                    };
                    let _ = weak.upgrade_in_event_loop(move |w| {
                        w.global::<State>().set_notice(message.into())
                    });
                });
                return Ok(());
            }
            _ => bail!(tr!("Unknown action")),
        };
        if matches!(action, "import" | "undo-import") {
            s.set_importing(true);
        }
        self.send(request, action);
        Ok(())
    }
}

fn show_reply(s: &State, r: Reply, action: &str) -> Result<()> {
    match action {
        "status" => {
            s.set_status(r.message.into());
            return Ok(());
        }
        "list" => return dictionary::show_domains(s, &r),
        "install" | "remove" => {
            s.set_file("".into());
            s.set_domain("".into());
            s.invoke_action("list".into());
        }
        "preview-import" if !r.body.is_empty() => {
            let preview = r.data::<crate::storage::ImportPreview>()?;
            let mut summary = preview.summary();
            for example in preview.examples {
                summary.push('\n');
                summary.push_str(&example);
            }
            s.set_file_preview(summary.into());
            if preview.changes == 0 {
                s.set_confirm("".into());
                s.set_notice(tr!("No changes to import.").into());
            } else {
                s.set_notice("".into());
            }
            return Ok(());
        }
        "preview-import" | "preview-restore" => {
            s.set_file_preview(r.message.clone().into());
        }
        "clear" | "restore" | "import" | "undo-import" => {
            s.set_file_preview("".into());
            s.set_conflicts(ModelRc::default());
            s.set_conflict_id("".into());
            if action == "restore" && r.data::<Scope>().ok() == Some(Scope::Config) {
                s.invoke_action("reload".into());
            }
        }
        "conflicts" => {
            preferences::conflicts(s, r.data()?);
            return Ok(());
        }
        "remote" | "local" => {
            s.set_conflicts(ModelRc::default());
            s.set_conflict_id("".into());
        }
        _ => {}
    }
    let status = match action {
        "preview-import" | "preview-restore" => tr!("Preview only. Confirm to apply."),
        _ => r.message.as_str(),
    };
    s.set_notice(status.into());
    Ok(())
}
