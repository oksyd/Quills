//! The UI runs on the main thread. All management calls return through the
//! event loop, and the practice session has no connection to the writer.
mod dictionary;
mod editing;
mod keys;
mod preferences;
mod updates;

use crate::{
    config::{AppRule, Config, Fuzzy, Mode, Scheme},
    engine::{
        Resources, Snapshot,
        learning::{Preference, word_key},
        pinyin,
        session::{Key, Session},
    },
    paths::{self, AppPaths},
    platform,
    storage::{Phrase, Pref, Record, Reply, Request, Rows, Scope, Word},
};
use anyhow::{Context, Result, bail, ensure};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, winit_030::WinitWindowAccessor};
use std::{cell::RefCell, collections::BTreeMap, fs, path::PathBuf, rc::Rc, time::Instant};
use tokio::runtime::{Handle, Runtime};

slint::include_modules!();
const NAME: &str = "org.quills.Settings";
const PATH: &str = "/org/quills/Settings";
struct Activation(parking_lot::Mutex<slint::Weak<SettingsWindow>>);

/// Local logical pixels keep the restored size independent of display scale.
/// Position and placement belong to the desktop compositor.
#[derive(serde::Serialize, serde::Deserialize)]
struct WindowState {
    page: i32,
    width: u32,
    height: u32,
}

impl WindowState {
    fn restore(paths: &AppPaths, window: &SettingsWindow) {
        let state = fs::read_to_string(paths.state_dir.join("window.toml"))
            .ok()
            .and_then(|s| toml::from_str::<Self>(&s).ok());
        let page = if let Some(saved) = state {
            if (880..=8192).contains(&saved.width) && (640..=8192).contains(&saved.height) {
                window.window().set_size(slint::LogicalSize::new(
                    saved.width as f32,
                    saved.height as f32,
                ));
            }
            saved.page
        } else {
            fs::read_to_string(paths.state_dir.join("page"))
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0)
        };
        window.global::<State>().set_page(page.clamp(0, 6));
    }
    fn save(paths: &AppPaths, window: &SettingsWindow) -> Result<()> {
        let win = window.window();
        let size = win.size().to_logical(win.scale_factor());
        let state = Self {
            page: window.global::<State>().get_page(),
            width: size.width.round() as u32,
            height: size.height.round() as u32,
        };
        paths::create_dir(&paths.state_dir)?;
        paths::atomic_write(
            &paths.state_dir.join("window.toml"),
            toml::to_string(&state)?.as_bytes(),
            true,
        )
    }
}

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
    keys::install(&window);
    preferences::install(&window, rt.handle().clone());
    use slint::winit_030::{
        EventResult,
        winit::{event::WindowEvent, window::Theme},
    };
    let theme_window = window.as_weak();
    window.window().on_winit_window_event(move |_, event| {
        if let Some(w) = theme_window.upgrade() {
            let theme = match event {
                WindowEvent::ThemeChanged(theme) => Some(*theme),
                WindowEvent::Focused(true) => {
                    w.window().with_winit_window(|win| win.theme()).flatten()
                }
                _ => None,
            };
            if let Some(t) = theme {
                w.global::<State>().set_system_dark(t == Theme::Dark);
            }
        }
        EventResult::Propagate
    });
    if let Some(bus) = &bus {
        rt.block_on(
            bus.object_server()
                .at(PATH, Activation(parking_lot::Mutex::new(window.as_weak()))),
        )?;
    }
    let (config, warning) = Config::load(&paths);
    let s = window.global::<State>();
    s.set_version(env!("CARGO_PKG_VERSION").into());
    WindowState::restore(&paths, &window);
    s.set_notice(warning.unwrap_or_default().into());
    select_language(config.language == "en")?;
    fill(&s, &config, None);
    let ui = Rc::new(Ui {
        paths: paths.clone(),
        window: window.as_weak(),
        rt: rt.handle().clone(),
        saved: RefCell::new(config.clone()),
        pending: RefCell::new(None),
        draft: RefCell::new(config),
        clock: Instant::now(),
        practice: RefCell::new(None),
    });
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
    let controller = ui.clone();
    s.on_press(move |event, mods, released| {
        if let Some(c) = event.chars().next() {
            controller.input(practice_key(c, released), mods as u8);
        }
    });
    let controller = ui.clone();
    s.on_choose(move |n| controller.input(Key::Click(n as usize), 0));
    let close_window = window.as_weak();
    window.window().on_close_requested(move || {
        if let Some(w) = close_window.upgrade() {
            w.global::<State>().invoke_action("close".into());
        }
        slint::CloseRequestResponse::KeepWindowShown
    });
    ui.send(Request::Status, "status");
    if s.get_page() == 6 {
        ui.act(&s, "update-status")?;
    }
    window.run()?;
    WindowState::save(&paths, &window)?;
    drop(bus);
    Ok(())
}

fn practice_key(c: char, released: bool) -> Key {
    use slint::platform::Key as K;
    if c == char::from(K::Shift) || c == char::from(K::ShiftR) {
        return if released {
            Key::ShiftUp
        } else {
            Key::ShiftDown
        };
    }
    for (code, key) in [
        (K::Backspace, Key::Backspace),
        (K::Delete, Key::Delete),
        (K::Escape, Key::Escape),
        (K::Return, Key::Enter),
        (K::Home, Key::Home),
        (K::End, Key::End),
        (K::LeftArrow, Key::Left),
        (K::RightArrow, Key::Right),
        (K::UpArrow, Key::Up),
        (K::DownArrow, Key::Down),
        (K::PageUp, Key::PageUp),
        (K::PageDown, Key::PageDown),
    ] {
        if c == char::from(code) {
            return key;
        }
    }
    if c == ' ' {
        Key::Space
    } else if c.is_ascii_graphic() {
        Key::Char(c)
    } else {
        Key::Other
    }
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

fn fill(s: &State, c: &Config, only: Option<i32>) {
    if only.is_none_or(|n| n == 0) {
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
    if only.is_none_or(|n| n == 1) {
        s.set_scheme(c.scheme as i32);
        if s.get_input().is_empty() {
            s.set_preference_scheme(c.scheme as i32);
        }
        s.set_keymap(pairs(&c.keymap));
        s.set_shortcuts(pairs(&c.shortcuts));
        s.set_correction(c.correction);
        s.set_technical(c.technical);
        s.set_punctuation(c.chinese_punctuation);
        s.set_full_width(c.full_width);
        s.set_fuzzy_z(c.fuzzy.z_zh);
        s.set_fuzzy_c(c.fuzzy.c_ch);
        s.set_fuzzy_s(c.fuzzy.s_sh);
        s.set_fuzzy_n(c.fuzzy.n_l);
        s.set_fuzzy_an(c.fuzzy.an_ang);
        s.set_fuzzy_en(c.fuzzy.en_eng);
        s.set_fuzzy_in(c.fuzzy.in_ing);
        preview(s, c);
    }
    if only.is_none_or(|n| n == 2) {
        s.set_count(c.page_size as i32);
        s.set_layout(if c.follow_panel {
            0
        } else if c.vertical {
            2
        } else {
            1
        });
        s.set_completion(c.completion);
        s.set_annotations(c.annotations);
        s.set_rerank(c.rerank);
    }
    if only.is_none_or(|n| n == 3) {
        s.set_developer(c.developer);
        dictionary::fill(s, c);
    }
    if only.is_none_or(|n| n == 4) {
        s.set_remember(c.remember);
        s.set_presets(c.developer_preset);
        preferences::app_list(s, c);
    }
    if only.is_none_or(|n| n == 5) {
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
    c.follow_panel = s.get_layout() == 0;
    c.vertical = s.get_layout() != 1;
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
    clock: Instant,
    practice: RefCell<Option<(Snapshot, Session)>>,
    window: slint::Weak<SettingsWindow>,
}

impl Ui {
    fn input(&self, key: Key, mods: u8) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        let s = w.global::<State>();
        let mut practice = self.practice.borrow_mut();
        // Reuse the decoder and dictionaries between keystrokes. A change of
        // scheme or index takes effect after the current composition ends.
        let draft = self.draft.borrow();
        if practice.is_none() {
            let Ok(res) = Resources::load(&self.paths.resource_dir, &draft) else {
                s.set_notice(tr!("Dictionary missing. Reinstall Quills.").into());
                return;
            };
            let snap = Snapshot::new(draft.clone(), Some(res));
            let mut session = Session::new(&snap);
            session.practice = true;
            *practice = Some((snap, session));
        }
        let (snap, session) = practice.as_mut().unwrap();
        if !session.composing() && snap.config.as_ref() != &*draft {
            let old = snap.config.as_ref();
            if old.scheme != draft.scheme
                || old.keymap != draft.keymap
                || old.completion != draft.completion
                || old.rerank != draft.rerank
            {
                let Ok(res) = Resources::load(&self.paths.resource_dir, &draft) else {
                    s.set_notice(tr!("Dictionary missing. Reinstall Quills.").into());
                    return;
                };
                snap.resources = Some(std::sync::Arc::new(res));
            }
            snap.config = std::sync::Arc::new(draft.clone());
            snap.revision += 1;
        }
        drop(draft);
        let result = session.handle(key, mods, self.clock.elapsed().as_millis() as u64, snap);
        s.set_practice_english(session.mode == Mode::English);
        let mut output = s.get_practice().to_string();
        if let Some(text) = result.commit {
            output.push_str(&text);
        } else if !result.handled && mods & !1 == 0 {
            match key {
                Key::Char(c) if c.is_ascii_graphic() => output.push(c),
                Key::Space => output.push(' '),
                Key::Backspace => {
                    output.pop();
                }
                _ => {}
            }
        }
        s.set_practice(output.into());
        let (preedit, pos) = session.preedit();
        // Measure the prefix in the actual display font. A cursor
        // glyph would change the layout and leak into the accessible value.
        s.set_preedit_prefix(preedit_prefix(&preedit, pos).into());
        s.set_composed(preedit.into());
        let n = session.page_size();
        let choices: Vec<SharedString> = session
            .candidates
            .iter()
            .skip(session.page() * n)
            .take(n)
            .map(|c| c.label(session.config().annotations).into())
            .collect();
        s.set_choices(ModelRc::new(VecModel::from(choices)));
        s.set_chosen((session.highlight % n) as i32);
    }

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

    fn send_armed(&self, r: Request, action: &str, approval: Option<String>) {
        let paths = self.paths.clone();
        let weak = self.window.clone();
        let action = action.to_owned();
        let english = crate::i18n::is_english();
        self.rt.spawn(async move {
            let reply = platform::request(&paths, r).await;
            let _ = weak.upgrade_in_event_loop(move |w| {
                let s = w.global::<State>();
                if action == "status" && s.get_en() != english {
                    return;
                }
                if action == "save" {
                    if let Err(error) = reply {
                        let error = error.to_string();
                        let reason = error
                            .strip_prefix("org.freedesktop.DBus.Error.Failed: ")
                            .unwrap_or(&error);
                        s.set_save_error(tf!("Changes not saved: {}", reason).into());
                        s.invoke_action("save-failed".into());
                    } else {
                        s.invoke_action("saved".into());
                    }
                    return;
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
        s.set_results(ModelRc::default());
        s.set_conflicts(ModelRc::default());
        s.set_conflict_id("".into());
        if let Some(w) = self.window.upgrade() {
            let p = w.global::<Preferences>();
            p.set_auth_message("".into());
            p.set_applications(ModelRc::default());
        }
        Ok(())
    }

    fn act(&self, s: &State, action: &str) -> Result<()> {
        if action == "minimize" {
            // Wayland cannot report a restored state. Send a fresh request on each click.
            if let Some(w) = self.window.upgrade() {
                w.window().with_winit_window(|win| win.set_minimized(true));
            }
            return Ok(());
        }
        if matches!(action, "autosave" | "saved" | "save-failed" | "close") {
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
                "{import}|{}|{}|{}|{:?}",
                path.display(),
                s.get_overwrite(),
                metadata.len(),
                metadata.modified()?
            );
            if action.starts_with("preview-") || s.get_confirm().as_str() != key {
                let (request, preview) = if import {
                    (
                        Request::Import {
                            file: path,
                            apply: false,
                            overwrite: s.get_overwrite(),
                        },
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
        if matches!(
            action,
            "remove" | "delete" | "clear" | "install" | "remote" | "local"
        ) {
            let key = format!(
                "{action}|{}|{}|{}|{:?}|{}|{}",
                s.get_id(),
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
        if action != "reset" {
            s.set_confirm("".into());
        }
        let weight = || {
            s.get_weight()
                .parse::<u32>()
                .context(tr!("Weight or rank must be a non-negative integer"))
        };
        let request = match action {
            "reset" => {
                let page = s.get_page();
                if s.get_confirm() != "reset" {
                    s.set_confirm("reset".into());
                    s.set_notice(
                        tr!("Click again to reset this page. Personal words are kept.").into(),
                    );
                    return Ok(());
                }
                s.set_confirm("".into());
                if page == 4 {
                    self.draft.borrow_mut().apps.clear();
                }
                if page == 3 {
                    self.draft.borrow_mut().inactive_domains.clear();
                }
                fill(s, &Config::default(), Some(page));
                s.set_notice("".into());
                return self.save(s, "autosave");
            }
            "reload" => {
                let (c, warning) = Config::load(&self.paths);
                fill(s, &c, None);
                self.refresh_language(s)?;
                self.send(Request::Status, "status");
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
            "word" => Request::Save(Record::Word(Word {
                id: s.get_id().trim_start_matches("w:").to_owned(),
                text: s.get_word().into(),
                py: s.get_reading().into(),
                weight: weight()?,
                note: s.get_note().into(),
            })),
            "phrase" => Request::Save(Record::Phrase(Phrase {
                id: s.get_id().trim_start_matches("p:").to_owned(),
                text: s.get_word().into(),
                code: s.get_reading().into(),
                rank: weight()?,
            })),
            "pref" => Request::Save(Record::Pref(Pref {
                input: s.get_input().into(),
                scheme: scheme(s.get_preference_scheme()).name().into(),
                key: word_key(
                    &s.get_word(),
                    &pinyin::reading(&s.get_word(), &s.get_reading()),
                ),
                state: match s.get_preference() {
                    0 => Preference::Pin(0),
                    1 => Preference::Demote,
                    2 => Preference::Hide,
                    _ => Preference::Normal,
                },
            })),
            "search" => Request::Search {
                query: s.get_search().into(),
            },
            "new" => {
                s.set_word("".into());
                s.set_reading("".into());
                s.set_note("".into());
                s.set_id("".into());
                s.set_weight("1000".into());
                s.set_input("".into());
                s.set_preference(0);
                s.set_preference_scheme(s.get_scheme());
                return Ok(());
            }
            "delete" => Request::Delete {
                id: s.get_id().into(),
            },
            "import" => Request::Import {
                file: file()?,
                apply: true,
                overwrite: s.get_overwrite(),
            },
            "export" => Request::Export {
                file: file()?,
                overwrite: false,
            },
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
        self.send(request, action);
        Ok(())
    }

    fn clear_practice(&self, s: &State) {
        self.practice.replace(None);
        s.set_practice_english(s.get_english());
        s.set_practice("".into());
        s.set_preedit_prefix("".into());
        s.set_composed("".into());
        s.set_choices(ModelRc::default());
        s.set_chosen(0);
    }
}

fn preedit_prefix(text: &str, cursor: usize) -> &str {
    let end = text
        .char_indices()
        .nth(cursor)
        .map_or(text.len(), |(index, _)| index);
    &text[..end]
}

fn result_rows(rows: Rows, phrases: bool) -> Vec<EntryRow> {
    if phrases {
        return rows
            .phrases
            .into_iter()
            .take(100)
            .map(|p| EntryRow {
                label: format!(
                    "{}    ·    {}",
                    p.code.chars().take(15).collect::<String>(),
                    p.text
                        .chars()
                        .take(28)
                        .collect::<String>()
                        .replace(['\r', '\n'], " ")
                )
                .into(),
                key: format!("p:{}", p.id).into(),
                word: p.text.into(),
                reading: p.code.into(),
                weight: p.rank.to_string().into(),
                ..Default::default()
            })
            .collect();
    }
    let mut out = vec![];
    for w in rows.words.into_iter().take(100) {
        out.push(EntryRow {
            label: format!(
                "{}    ·    {}",
                w.text.chars().take(18).collect::<String>(),
                w.py.chars().take(24).collect::<String>()
            )
            .into(),
            key: format!("w:{}", w.id).into(),
            word: w.text.into(),
            reading: w.py.into(),
            note: w.note.into(),
            weight: w.weight.to_string().into(),
            ..Default::default()
        });
    }
    for p in rows.preferences.into_iter().take(100) {
        if let Some((text, py)) = p.key.split_once('\t') {
            let (preference, tag) = preferences::preference_label(&p.state);
            out.push(EntryRow {
                label: format!(
                    "{tag}    ·    {}    ·    {}    ·    {}",
                    p.scheme,
                    p.input.chars().take(16).collect::<String>(),
                    text.chars().take(16).collect::<String>()
                )
                .into(),
                word: text.into(),
                reading: py.into(),
                weight: "1000".into(),
                input: p.input.into(),
                preference,
                scheme: (0..5).find(|i| scheme(*i).name() == p.scheme).unwrap_or(0),
                ..Default::default()
            });
        }
    }
    out
}

fn show_reply(s: &State, r: Reply, action: &str) -> Result<()> {
    match action {
        "status" => {
            s.set_connected(r.data::<bool>().unwrap_or(false));
            s.set_status(r.message.into());
            return Ok(());
        }
        "list" => return dictionary::show_domains(s, &r),
        "install" | "remove" => {
            s.set_file("".into());
            s.set_domain("".into());
            s.invoke_action("list".into());
        }
        "preview-import" | "preview-restore" => {
            s.set_file_preview(r.message.clone().into());
        }
        "word" | "phrase" => {
            if (action == "phrase") != (s.get_dictionary_tab() == 1) {
                return Ok(());
            }
            s.set_id(r.data::<String>()?.into());
            s.set_results(ModelRc::default());
        }
        "delete" => {
            s.set_results(ModelRc::default());
            s.invoke_action("new".into());
        }
        "pref" => s.set_results(ModelRc::default()),
        "search" => {
            let rows = result_rows(r.data()?, s.get_dictionary_tab() == 1);
            s.set_results(ModelRc::new(VecModel::from(rows)));
        }
        "clear" | "restore" | "import" => {
            s.set_file_preview("".into());
            s.set_results(ModelRc::default());
            s.set_conflicts(ModelRc::default());
            s.set_conflict_id("".into());
            s.invoke_action("new".into());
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

#[cfg(test)]
mod practice_tests {
    use super::preedit_prefix;

    #[test]
    fn cursor_tracks_characters_after_a_partial_selection() {
        assert_eq!(preedit_prefix("yin'ling", 0), "");
        assert_eq!(preedit_prefix("我写ti'an", 4), "我写ti");
        assert_eq!(preedit_prefix("我写ti'an", 7), "我写ti'an");
        assert_eq!(preedit_prefix("", 0), "");
    }
}
