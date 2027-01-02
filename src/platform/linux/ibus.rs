//! IBus uses a private D-Bus connection and dynamically typed serializables.
//! No protocol objects or user text are exported on the management bus.
use crate::{
    config::{Mode, valid_app_id},
    engine::{
        Snapshot,
        session::{Action, EditResult, Key, PendingEdit, Preedit, Session},
    },
    service::Service,
    storage::Request,
};
use anyhow::Result;
use futures_util::StreamExt;
use parking_lot::RwLock;
use std::{
    collections::HashMap,
    sync::{
        Arc, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{sync::Mutex, time::Instant};
use unicode_segmentation::UnicodeSegmentation;
use zbus::{
    OwnedObjectPath, Variant,
    object_server::{ObjectServer, SignalEmitter},
};

const NAME: &str = "org.freedesktop.IBus.Quills";
const FACTORY: &str = "/org/freedesktop/IBus/Factory";
const ENGINE: &str = "org.freedesktop.IBus.Engine";
const INPUT_MODE: &str = "InputMode";
type Value = Variant<'static>;
type Attachments = HashMap<String, Value>;
type Contexts = Arc<RwLock<Vec<(String, Weak<Mutex<Context>>)>>>;

fn text(s: &str) -> Value {
    styled_text(s, 0..0)
}

fn styled_text(s: &str, pending: std::ops::Range<usize>) -> Value {
    let mut attrs = Vec::<Value>::new();
    if !pending.is_empty() {
        // IBusAttribute uses character offsets, including during word edits.
        attrs.push(Variant::from((
            "IBusAttribute",
            Attachments::new(),
            1u32, // IBUS_ATTR_TYPE_UNDERLINE
            1u32, // IBUS_ATTR_UNDERLINE_SINGLE
            pending.start as u32,
            pending.end as u32,
        )));
    }
    let attrs = Variant::from(("IBusAttrList", Attachments::new(), attrs));
    Variant::from(("IBusText", Attachments::new(), s.to_owned(), attrs))
}

fn cells(c: char) -> usize {
    if c.is_ascii() { 1 } else { 2 }
}

const PREVIEW_CELLS: usize = 80;

fn fitting_bytes(chars: impl Iterator<Item = char>, mut remaining: usize) -> usize {
    let mut bytes = 0;
    for c in chars {
        if cells(c) > remaining {
            break;
        }
        remaining -= cells(c);
        bytes += c.len_utf8();
    }
    bytes
}

// A URL or path can overflow even a vertical popup. Keep both ends of
// the label visible without changing the candidate used for insertion.
fn panel_label(mut label: String) -> String {
    fn half<'a>(graphemes: impl Iterator<Item = &'a str>) -> usize {
        let mut width = 0;
        let mut bytes = 0;
        for g in graphemes {
            width += if g.is_ascii() { 1 } else { 2 };
            if width > PREVIEW_CELLS / 2 {
                break;
            }
            bytes += g.len();
        }
        bytes
    }
    if label.len() > PREVIEW_CELLS {
        let left = half(label.graphemes(true));
        let right = label.len() - half(label.graphemes(true).rev());
        if left < right {
            label.replace_range(left..right, "…");
        }
    }
    label
}

fn panel_hint(s: &Session) -> Option<String> {
    if let Some(menu) = &s.menu {
        return Some(panel_label(menu.title(s)));
    }
    if !s.composing() {
        return None;
    }
    // Page numbers belong to the pager. Adding an auxiliary row on page
    // two moves the whole popup when Shell places it above the caret.
    let mut hint = s.candidate_hint();
    if s.private() {
        let private = tr!("Private mode");
        hint = Some(match hint {
            Some(detail) => format!("{private} · {detail}"),
            None => private.into(),
        });
    }
    hint.map(panel_label)
}

// Some single-line editors report an off-screen caret for long preedit
// text, moving the popup to another monitor. Show a window around the
// caret. IBus offsets count characters, while string slices count bytes.
fn panel_preedit(mut p: Preedit) -> Preedit {
    if p.text.len() <= PREVIEW_CELLS {
        return p;
    }
    let caret = p
        .text
        .char_indices()
        .nth(p.cursor)
        .map_or(p.text.len(), |(i, _)| i);
    let reserve = p.text[caret..].chars().take(12).map(cells).sum::<usize>();
    let start = caret - fitting_bytes(p.text[..caret].chars().rev(), PREVIEW_CELLS - reserve);
    let end = start + fitting_bytes(p.text[start..].chars(), PREVIEW_CELLS);
    if start == 0 && end == p.text.len() {
        return p;
    }
    let first = p.text[..start].chars().count();
    let last = first + p.text[start..end].chars().count();
    let offset = |i: usize| i.clamp(first, last) - first + usize::from(start > 0);
    p.cursor = offset(p.cursor);
    p.underline = offset(p.underline.start)..offset(p.underline.end);
    if end != p.text.len() {
        p.text.replace_range(end.., "…");
    }
    if start > 0 {
        p.text.replace_range(..start, "…");
    }
    p
}

fn lookup(session: &Session) -> Value {
    if let Some(menu) = &session.menu {
        let entries: Vec<_> = menu.labels().map(|label| text(&label)).collect();
        return table(entries.len(), menu.cursor, 1, entries);
    }
    let cfg = session.config();
    // IBus reports a caret rectangle but no monitor bounds or panel font.
    // Allow 96 half-width cells for a compact row including labels and
    // padding. Use one orientation for the whole list so pages don't flip.
    let mut candidates = Vec::with_capacity(session.candidates.len());
    let mut vertical = cfg.vertical;
    for page in session.candidates.chunks(cfg.page_size) {
        let mut width = 0;
        for candidate in page {
            let label = panel_label(candidate.label(cfg.annotations));
            if !vertical && !cfg.follow_panel {
                width += 5 + label.chars().map(cells).sum::<usize>();
                vertical = width > 96;
            }
            candidates.push(text(&label));
        }
    }
    let orientation = if cfg.follow_panel {
        2
    } else {
        i32::from(vertical)
    };
    table(cfg.page_size, session.highlight, orientation, candidates)
}

fn table(size: usize, cursor: usize, orientation: i32, candidates: Vec<Value>) -> Value {
    let labels: Vec<_> = (1..=size).map(|n| text(&format!("{n}."))).collect();
    Variant::from((
        "IBusLookupTable",
        Attachments::new(),
        size as u32,
        cursor as u32,
        true,
        false,
        orientation,
        candidates,
        labels,
    ))
}
fn property_list(props: Vec<Value>) -> Value {
    Variant::from(("IBusPropList", Attachments::new(), props))
}
fn app_modes() -> [(&'static str, &'static str, Option<Mode>); 4] {
    [
        ("app.auto", tr!("Use defaults"), None),
        ("app.chinese", tr!("Chinese"), Some(Mode::Chinese)),
        ("app.english", tr!("English"), Some(Mode::English)),
        ("app.bypass", tr!("Pass through"), Some(Mode::Bypass)),
    ]
}

fn editable_app(session: &Session, writable: bool) -> Option<&str> {
    session.app.as_deref().filter(|id| {
        writable && session.can_switch_mode() && !session.private() && valid_app_id(id)
    })
}

fn learning_app(session: &Session, writable: bool) -> Option<&str> {
    editable_app(session, writable)
        .filter(|_| session.config().learning && session.input_enabled() && !session.no_learning)
}

fn properties(session: &Session, writable: bool, refresh_app: bool) -> (Value, Vec<Value>) {
    let enabled = session.input_enabled();
    let app = editable_app(session, writable);
    let learning = learning_app(session, writable);
    let property =
        |key: &'static str, title: &str, active: bool, symbol: &str, children: Vec<Value>| {
            let kind = match key {
                "settings" => 0u32,
                "app" => 3,                        // IBUS_PROP_TYPE_MENU
                _ if key.starts_with("app.") => 2, // IBUS_PROP_TYPE_RADIO
                _ => 1,
            };
            Variant::from((
                "IBusProperty",
                Attachments::new(),
                key,
                kind,
                text(title),
                "",
                text(title),
                key != INPUT_MODE || session.can_switch_mode(),
                match key {
                    "app" => app.is_some(),
                    "pause_learning" => learning.is_some(),
                    _ => true,
                },
                u32::from(active),
                property_list(children),
                text(symbol),
            ))
        };
    let chinese = enabled && session.mode == Mode::Chinese;
    // Shell accepts at most two graphemes. Keep the brand in the native
    // indicator and let the extension replace it with the symbolic quill.
    let symbol = match (chinese, session.traditional) {
        (false, _) => "翎英",
        (true, false) => "翎简",
        (true, true) => "翎繁",
    };
    let mode = property(INPUT_MODE, tr!("Chinese"), chinese, symbol, vec![]);
    let title = tr!("Traditional Chinese");
    let script = property("traditional", title, session.traditional, title, vec![]);
    let mut props = vec![mode.clone(), script.clone()];
    for (key, title, active) in [
        (
            "punctuation",
            tr!("Chinese punctuation"),
            session.punctuation,
        ),
        ("full_width", tr!("Full width"), session.full_width),
        ("privacy", tr!("Private mode"), session.privacy_enabled()),
    ] {
        props.push(property(key, title, active, title, vec![]));
    }
    let title = learning
        .map(|id| {
            tf!(
                "Pause learning in {} until Quills restarts",
                crate::i18n::excerpt(id, 24)
            )
        })
        .unwrap_or_default();
    let pause = property(
        "pause_learning",
        &title,
        learning.is_some() && session.learning_paused,
        "",
        vec![],
    );
    props.push(pause.clone());
    let current = app
        .and_then(|id| session.config().apps.get(id))
        .and_then(|rule| rule.mode);
    let choices: Vec<_> = app_modes()
        .into_iter()
        .map(|(key, label, value)| property(key, label, current == value, label, vec![]))
        .collect();
    let title = app
        .map(|id| panel_label(tf!("Default mode for {}", id)))
        .unwrap_or_default();
    let submenu = property("app", &title, false, "", choices.clone());
    props.push(submenu.clone());
    let settings = tr!("Quills Settings");
    props.push(property("settings", settings, false, settings, vec![]));
    // Shell keeps the first registration. Update the indicator and script
    // switch together even when the Chinese/English toggle stays checked.
    let mut updates = vec![mode, script];
    if refresh_app {
        updates.extend([pause, submenu]);
        // IBusProperty.update() doesn't update the child radio buttons.
        if app.is_some() {
            updates.extend(choices);
        }
    }
    (property_list(props), updates)
}

fn app_id(client: &str) -> Option<String> {
    let (host, id) = client.split_once(':')?;
    if !matches!(
        host,
        "gtk" | "gtk2" | "gtk3" | "gtk4" | "qt" | "qt5" | "qt6" | "wayland" | "application"
    ) || !valid_app_id(id)
    {
        return None;
    }
    Some(id.into())
}

#[derive(Default)]
enum Focus {
    #[default]
    Idle,
    Anonymous,
    Known(String),
}

impl Focus {
    // IBus can send FocusIn, ProcessKeyEvent, FocusInId in that order
    // when its asynchronous property query completes after the first key.
    fn enter(&mut self, id: Option<String>) -> bool {
        let late_id = matches!(self, Self::Anonymous) && id.is_some();
        *self = id.map_or(Self::Anonymous, Self::Known);
        late_id
    }
}

// GNOME's app search focuses its entry on the first printable key. Allow a
// frame at 30 Hz plus scheduling time for the entry to get its own caret.
const SHELL_FOCUS_WINDOW: Duration = Duration::from_millis(40);

struct ShellFocus {
    entered: Instant,
    first_x: Option<i32>,
}

impl ShellFocus {
    fn new() -> Self {
        Self {
            entered: Instant::now(),
            first_x: None,
        }
    }

    fn advanced(&mut self, x: i32, width: i32, height: i32) -> bool {
        if height <= 0 {
            return false;
        }
        // Initial layout can move the caret by its own width before the
        // first character advances it.
        let start = *self.first_x.get_or_insert(x);
        x.abs_diff(start) > width.max(0) as u32
    }
}

struct Context {
    session: Session,
    service: Service,
    caps: u32,
    focus: Focus,
    shell_focus: Option<ShellFocus>,
    surrounding_requested: bool,
    preedit: Option<Preedit>,
    auxiliary: Option<String>,
}

impl Context {
    fn sync_learning(&mut self) {
        let paused = self.service.learning_paused(self.session.app.as_deref());
        self.session.pause_learning(paused);
    }

    fn accepts_surrounding(&self) -> bool {
        !matches!(self.focus, Focus::Idle) && self.caps & 32 != 0 && self.session.accepts_context()
    }

    // Capabilities, focus, content type and user settings arrive separately.
    // Ask once when all of them permit it. Drop any old context as soon as
    // one of them stops allowing it, including on a host capability change.
    async fn sync_surrounding(&mut self, e: &SignalEmitter<'_>) -> zbus::Result<()> {
        let enabled = self.accepts_surrounding();
        if enabled && !self.surrounding_requested {
            e.emit(ENGINE, "RequireSurroundingText", &()).await?;
        } else if !enabled && self.surrounding_requested {
            self.session.set_context("");
        }
        self.surrounding_requested = enabled;
        Ok(())
    }

    fn blur(&mut self) {
        self.focus = Focus::Idle;
        self.shell_focus = None;
        self.surrounding_requested = false;
        self.session.blur();
    }

    async fn render(&mut self, emitter: &SignalEmitter<'_>) -> zbus::Result<()> {
        let s = &self.session;
        let preedit = panel_preedit(s.display_preedit());
        if self.preedit.is_some() && !s.composing() {
            self.shell_focus = None;
        }
        // Replacing identical preedit text can move the application's caret
        // and reanchor the native popup during a simple page change.
        if self.preedit.as_ref() != Some(&preedit) {
            emitter
                .emit(
                    ENGINE,
                    "UpdatePreeditText",
                    &(
                        styled_text(&preedit.text, preedit.underline.clone()),
                        preedit.cursor as u32,
                        s.composing(),
                        0u32,
                    ),
                )
                .await?;
            self.preedit = s.composing().then_some(preedit);
        }
        // Shell needs the inline preedit to move its caret. Keep both popup
        // surfaces closed until that happens, even if another key arrives.
        if s.composing() && self.shell_focus.is_some() {
            return Ok(());
        }
        // Show the incoming surface before hiding the outgoing one. Shell
        // closes the popup when both the lookup and the hint are hidden.
        let title = panel_hint(s);
        let hint = title.as_deref();
        if let Some(hint) = hint
            && self.auxiliary.as_deref() != Some(hint)
        {
            emitter
                .emit(ENGINE, "UpdateAuxiliaryText", &(text(hint), true))
                .await?;
            self.auxiliary = Some(hint.to_owned());
        }
        emitter
            .emit(
                ENGINE,
                "UpdateLookupTable",
                &(lookup(s), s.menu.is_some() || !s.candidates.is_empty()),
            )
            .await?;
        if hint.is_none() && (self.auxiliary.take().is_some() || !s.composing()) {
            emitter
                .emit(ENGINE, "UpdateAuxiliaryText", &(text(""), false))
                .await?;
        }
        Ok(())
    }
    async fn menu(&self, e: &SignalEmitter<'_>, refresh_app: bool) -> zbus::Result<()> {
        let (menu, updates) = properties(&self.session, self.service.writable(), refresh_app);
        e.emit(ENGINE, "RegisterProperties", &(menu,)).await?;
        for property in updates {
            e.emit(ENGINE, "UpdateProperty", &(property,)).await?;
        }
        Ok(())
    }
    async fn focus(
        &mut self,
        id: Option<String>,
        app: Option<String>,
        e: &SignalEmitter<'_>,
    ) -> zbus::Result<()> {
        let view = self.service.view();
        let remembered = app.as_deref().and_then(|id| self.service.recalled(id));
        self.shell_focus = None;
        if self.focus.enter(id) {
            self.session.identify(app, remembered);
        } else {
            self.surrounding_requested = false;
            self.session.focus(app, remembered, &view);
        }
        self.sync_learning();
        self.menu(e, true).await?;
        self.sync_surrounding(e).await?;
        self.render(e).await
    }
    fn remember(&self) {
        if !self.session.private()
            && self.session.config().remember
            && let Some(id) = &self.session.app
        {
            self.service.remember(id, self.session.mode);
        }
    }
    async fn content(
        &mut self,
        purpose: u32,
        hints: u32,
        e: &SignalEmitter<'_>,
    ) -> zbus::Result<()> {
        let was_private = self.session.privacy_enabled();
        let was_enabled = self.session.can_switch_mode();
        // Only explicit IBusInputPurpose values qualify. Free-form, name
        // and terminal fields still follow the user's chosen mode.
        let direct = matches!(purpose, 2..=6 | 8 | 9 | 11..=13);
        let private = matches!(purpose, 8 | 9) || hints & (1 << 11) != 0;
        self.session.set_content(direct, private);
        if self.session.privacy_enabled() != was_private
            || self.session.can_switch_mode() != was_enabled
        {
            self.menu(e, true).await?;
        }
        self.sync_surrounding(e).await?;
        self.render(e).await
    }
}

struct Factory {
    service: Service,
    ids: AtomicU64,
    contexts: Contexts,
}
#[zbus::interface(name = "org.freedesktop.IBus.Factory")]
impl Factory {
    async fn create_engine(
        &self,
        name: &str,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        if name != "quills" {
            return Err(zbus::fdo::Error::InvalidArgs(tr!("Unknown engine").into()));
        }
        let id = self.ids.fetch_add(1, Ordering::Relaxed);
        let path = format!("/org/freedesktop/IBus/Engine/Quills/{id}");
        let ctx = Arc::new(Mutex::new(Context {
            session: Session::new(&self.service.view()),
            service: self.service.clone(),
            caps: 0,
            focus: Focus::Idle,
            shell_focus: None,
            surrounding_requested: false,
            preedit: None,
            auxiliary: None,
        }));
        server.at(path.as_str(), Engine(ctx.clone())).await?;
        server.at(path.as_str(), Lifecycle).await?;
        let mut contexts = self.contexts.write();
        contexts.retain(|(_, state)| state.strong_count() > 0);
        contexts.push((path.clone(), Arc::downgrade(&ctx)));
        OwnedObjectPath::try_from(path)
            .map_err(|_| zbus::fdo::Error::Failed(tr!("Invalid engine path").into()))
    }
}

struct Lifecycle;
#[zbus::interface(name = "org.freedesktop.IBus.Service")]
impl Lifecycle {
    async fn destroy(&self, #[zbus(signal_emitter)] e: SignalEmitter<'_>) {
        let conn = e.connection().clone();
        let path = e.path().to_owned();
        tokio::spawn(async move {
            let _ = conn.object_server().remove::<Engine, _>(&path).await;
            let _ = conn.object_server().remove::<Lifecycle, _>(&path).await;
        });
    }
}

struct Engine(Arc<Mutex<Context>>);

impl Engine {
    async fn dispatch(&self, key: Key, mods: u8, e: &SignalEmitter<'_>) -> zbus::Result<bool> {
        self.apply(e, |session, now, snap| session.handle(key, mods, now, snap))
            .await
    }

    fn save_edit(
        &self,
        service: &Service,
        edit: Arc<PendingEdit>,
        generation: u64,
        now: u64,
        e: &SignalEmitter<'_>,
    ) {
        async fn saved(reply: Result<tokio::sync::oneshot::Receiver<Result<()>>>) -> bool {
            match reply {
                Ok(rx) => matches!(rx.await, Ok(Ok(()))),
                Err(_) => false,
            }
        }
        let service = service.clone();
        let reply = service.edit(&edit.change, generation);
        let weak = Arc::downgrade(&self.0);
        let emitter = e.to_owned();
        tokio::spawn(async move {
            let success = saved(reply).await;
            let Some(context) = weak.upgrade() else {
                if success && let Some(undo) = edit.requested_undo() {
                    let _ = service.edit(undo, generation);
                }
                return;
            };
            // Serialize the acknowledgement with Shift+Esc. Release the
            // context during disk I/O so typing and focus changes stay live.
            let mut ctx = context.lock().await;
            let result = if !success {
                EditResult::Failed
            } else if let Some(undo) = edit.requested_undo() {
                let reply = service.edit(undo, generation);
                drop(ctx);
                let undone = saved(reply).await;
                ctx = context.lock().await;
                if undone {
                    EditResult::Undone
                } else {
                    EditResult::UndoFailed
                }
            } else {
                EditResult::Saved
            };
            if ctx
                .session
                .edit_finished(&edit, result, &service.view(), now)
            {
                let _ = ctx.render(&emitter).await;
            }
        });
    }

    // The entry and its inline preedit can take separate frames to lay out.
    // Bound the wait for clients that never advance the caret during preedit.
    fn schedule_popup(&self, e: &SignalEmitter<'_>, entered: Instant) {
        let weak = Arc::downgrade(&self.0);
        let emitter = e.to_owned();
        tokio::spawn(async move {
            tokio::time::sleep_until(entered + SHELL_FOCUS_WINDOW * 2).await;
            let Some(context) = weak.upgrade() else {
                return;
            };
            let mut ctx = context.lock().await;
            if ctx.shell_focus.as_ref().map(|f| f.entered) != Some(entered) {
                return;
            }
            ctx.shell_focus = None;
            if ctx.session.composing() {
                let _ = ctx.render(&emitter).await;
            }
        });
    }

    async fn apply(
        &self,
        e: &SignalEmitter<'_>,
        event: impl FnOnce(&mut Session, u64, &Snapshot) -> Action,
    ) -> zbus::Result<bool> {
        let mut ctx = self.0.lock().await;
        let snap = ctx.service.view();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let previous = ctx.session.composing();
        let old_mode = ctx.session.mode;
        let old_script = ctx.session.traditional;
        let was_private = ctx.session.private();
        ctx.session.read_only = !ctx.service.writable();
        ctx.sync_learning();
        let action = event(&mut ctx.session, now, &snap);
        if (action.commit.is_some() || action.mode_changed && old_mode != ctx.session.mode)
            && !was_private
            && !ctx.session.private()
            && !ctx.session.no_learning
            && !ctx.session.learning_paused
            && let Some(id) = &ctx.session.app
        {
            ctx.service.note_app(id);
        }
        if let Some(edit) = action.edit {
            self.save_edit(&ctx.service, edit, snap.personal.generation, now / 1000, e);
        }
        if let Some(commit) = action.commit {
            e.emit(ENGINE, "CommitText", &(text(&commit),)).await?;
            if !action.learned.is_empty()
                && !ctx.service.learning_paused(ctx.session.app.as_deref())
            {
                ctx.service
                    .learn(action.learned, now / 1000, snap.personal.generation);
            }
        }
        if action.mode_changed && old_mode != ctx.session.mode && !was_private {
            ctx.remember();
        }
        if previous && !ctx.session.composing() {
            // Script and app changes wait for the current composition to end.
            ctx.session.update(&snap);
        }
        if action.mode_changed
            || old_mode != ctx.session.mode
            || old_script != ctx.session.traditional
        {
            ctx.menu(
                e,
                !action.mode_changed || was_private != ctx.session.private(),
            )
            .await?;
        }
        ctx.sync_surrounding(e).await?;
        if !previous
            && ctx.session.composing()
            && let Some(focus) = &ctx.shell_focus
        {
            if focus.entered.elapsed() < SHELL_FOCUS_WINDOW {
                self.schedule_popup(e, focus.entered);
            } else {
                ctx.shell_focus = None;
            }
        }
        if action.handled || (previous && !ctx.session.composing()) {
            ctx.render(e).await?;
        }
        Ok(action.handled)
    }
}

fn translate(key: u32, state: u32) -> Option<(Key, u8)> {
    let release = state & (1 << 30) != 0;
    // The lock mask follows the keyboard across focus changes. Uppercase
    // letters typed with Shift alone still belong to mixed Pinyin input.
    if key == 0xffe5 || state & 2 != 0 {
        return (!release).then_some((Key::CapsLock, 0));
    }
    let mods = (state & 1) as u8
        | (((state >> 2) & 1) as u8) << 1
        | (((state >> 3) & 1) as u8) << 2
        | if state & ((1 << 26) | (1 << 6) | (1 << 28) | (1 << 7)) != 0 {
            8
        } else {
            0
        };
    let key = match key {
        0xffe1 | 0xffe2 => {
            if release {
                Key::ShiftUp
            } else {
                Key::ShiftDown
            }
        }
        _ if release => return None,
        0x20 => Key::Space,
        0xff0d | 0xff8d => Key::Enter,
        0xff1b => Key::Escape,
        0xff08 => Key::Backspace,
        0xffff => Key::Delete,
        0xff50 => Key::Home,
        0xff57 => Key::End,
        0xff51 => Key::Left,
        0xff53 => Key::Right,
        0xff52 => Key::Up,
        0xff54 => Key::Down,
        0xff55 => Key::PageUp,
        0xff56 => Key::PageDown,
        0xffc7 if mods == 1 => Key::Menu(None), // Shift+F10
        0xff67 if mods == 0 => Key::Menu(None),
        0x21..=0x7e => Key::Char(key as u8 as char),
        0xffb0..=0xffb9 => Key::Char((key - 0xffb0 + 48) as u8 as char),
        _ => Key::Other,
    };
    Some((key, mods))
}

#[zbus::interface(name = "org.freedesktop.IBus.Engine")]
impl Engine {
    async fn process_key_event(
        &self,
        keyval: u32,
        _keycode: u32,
        state: u32,
        #[zbus(signal_emitter)] e: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<bool> {
        let Some((key, mods)) = translate(keyval, state) else {
            return Ok(false);
        };
        Ok(self.dispatch(key, mods, &e).await?)
    }
    async fn focus_in(
        &self,
        #[zbus(signal_emitter)] e: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        Ok(self.0.lock().await.focus(None, None, &e).await?)
    }
    async fn focus_in_id(
        &self,
        path: &str,
        client: &str,
        #[zbus(signal_emitter)] e: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let mut ctx = self.0.lock().await;
        ctx.focus(Some(path.into()), app_id(client), &e).await?;
        if client == "gnome-shell" && !ctx.session.composing() {
            ctx.shell_focus = Some(ShellFocus::new());
        }
        Ok(())
    }
    async fn focus_out(
        &self,
        #[zbus(signal_emitter)] e: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let mut ctx = self.0.lock().await;
        ctx.blur();
        Ok(ctx.render(&e).await?)
    }
    async fn focus_out_id(
        &self,
        path: &str,
        #[zbus(signal_emitter)] e: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let mut ctx = self.0.lock().await;
        if !matches!(&ctx.focus, Focus::Known(id) if id != path) {
            ctx.blur();
            ctx.render(&e).await?;
        }
        Ok(())
    }
    async fn reset(&self, #[zbus(signal_emitter)] e: SignalEmitter<'_>) -> zbus::fdo::Result<()> {
        let mut ctx = self.0.lock().await;
        ctx.session.reset();
        Ok(ctx.render(&e).await?)
    }
    async fn enable(&self, #[zbus(signal_emitter)] e: SignalEmitter<'_>) -> zbus::fdo::Result<()> {
        Ok(self.0.lock().await.menu(&e, true).await?)
    }
    async fn disable(&self, #[zbus(signal_emitter)] e: SignalEmitter<'_>) -> zbus::fdo::Result<()> {
        self.focus_out(e).await
    }
    async fn set_cursor_location(
        &self,
        x: i32,
        _y: i32,
        width: i32,
        height: i32,
        #[zbus(signal_emitter)] e: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let mut ctx = self.0.lock().await;
        if ctx.session.composing()
            && let Some(focus) = &mut ctx.shell_focus
            && focus.advanced(x, width, height)
        {
            ctx.shell_focus = None;
            ctx.render(&e).await?;
        }
        Ok(())
    }
    async fn set_capabilities(
        &self,
        caps: u32,
        #[zbus(signal_emitter)] e: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let mut ctx = self.0.lock().await;
        ctx.caps = caps;
        Ok(ctx.sync_surrounding(&e).await?)
    }
    async fn set_content_type(
        &self,
        purpose: u32,
        hints: u32,
        #[zbus(signal_emitter)] e: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        Ok(self.0.lock().await.content(purpose, hints, &e).await?)
    }
    #[zbus(property, name = "ContentType")]
    async fn set_content(
        &self,
        value: (u32, u32),
        #[zbus(signal_emitter)] e: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.set_content_type(value.0, value.1, e).await
    }
    #[zbus(property)]
    fn focus_id(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn active_surrounding_text(&self) -> bool {
        false
    }
    async fn set_surrounding_text(&self, value: Variant<'_>, cursor: u32, _anchor: u32) {
        let mut ctx = self.0.lock().await;
        if !ctx.accepts_surrounding() {
            return;
        }
        if let Variant::Structure(data) = value
            && let Some(Variant::Str(s)) = data.fields().get(2)
        {
            let end = s
                .char_indices()
                .nth(cursor as usize)
                .map_or(s.len(), |(i, _)| i);
            ctx.session.set_context(&s[..end]);
        }
    }
    async fn page_up(&self, #[zbus(signal_emitter)] e: SignalEmitter<'_>) -> zbus::fdo::Result<()> {
        self.dispatch(Key::PanelPageUp, 0, &e).await?;
        Ok(())
    }
    async fn page_down(
        &self,
        #[zbus(signal_emitter)] e: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.dispatch(Key::PanelPageDown, 0, &e).await?;
        Ok(())
    }
    async fn cursor_up(
        &self,
        #[zbus(signal_emitter)] e: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.dispatch(Key::Up, 0, &e).await?;
        Ok(())
    }
    async fn cursor_down(
        &self,
        #[zbus(signal_emitter)] e: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.dispatch(Key::Down, 0, &e).await?;
        Ok(())
    }
    async fn candidate_clicked(
        &self,
        index: u32,
        button: u32,
        _state: u32,
        #[zbus(signal_emitter)] e: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let key = match button {
            1 => Key::Click(index as usize),
            3 => Key::Menu(Some(index as usize)),
            _ => return Ok(()),
        };
        self.dispatch(key, 0, &e).await?;
        Ok(())
    }
    async fn property_activate(
        &self,
        name: &str,
        state: u32,
        #[zbus(signal_emitter)] e: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        if name == "pause_learning" {
            let mut ctx = self.0.lock().await;
            if state <= 1
                && let Some(app) = learning_app(&ctx.session, ctx.service.writable())
            {
                ctx.service.pause_learning(app, state == 1);
                ctx.sync_learning();
            }
        } else if let Some((_, _, mode)) = app_modes().into_iter().find(|(key, _, _)| *key == name)
        {
            // GNOME also sends UNCHECKED for each sibling. Only the checked
            // option is a request. Capture the current app before yielding.
            if state != 1 {
                return Ok(());
            }
            let ctx = self.0.lock().await;
            if let Some(app) = editable_app(&ctx.session, ctx.service.writable()) {
                let result = ctx
                    .service
                    .queue_request(Request::SetAppMode {
                        app: app.to_owned(),
                        mode,
                    })
                    .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))?;
                let context = Arc::downgrade(&self.0);
                let emitter = e.to_owned();
                tokio::spawn(async move {
                    if !matches!(result.await, Ok(Ok(_)))
                        && let Some(ctx) = context.upgrade()
                    {
                        let _ = ctx.lock().await.menu(&emitter, true).await;
                    }
                });
            }
        } else if name == "settings" {
            tokio::spawn(async {
                if let Ok(exe) = std::env::current_exe() {
                    let _ = tokio::process::Command::new(exe)
                        .arg("settings")
                        .status()
                        .await;
                }
            });
        } else {
            let name = if name == INPUT_MODE { "mode" } else { name };
            self.apply(&e, |session, millis, snapshot| {
                session.update(snapshot);
                session.toggle(name, millis / 1000)
            })
            .await?;
        }
        Ok(())
    }
    fn property_show(&self, _name: &str) {}
    fn property_hide(&self, _name: &str) {}
}

async fn connect(service: &Service) -> Result<()> {
    let contexts = Contexts::default();
    let factory = Factory {
        service: service.clone(),
        ids: AtomicU64::new(1),
        contexts: contexts.clone(),
    };
    // The daemon addresses Factory/Engine directly, with no Destination
    // header. A regular bus object server filters those calls out. Use
    // peer dispatch on the IBus socket and perform the two bus calls here.
    let bus = zbus::connection::Builder::ibus()
        .p2p()
        // IBus can send successive ContentType updates without waiting for
        // replies. Order Properties.Set with engine methods so an old field
        // cannot override a private one or race its first key.
        .serve_calls_sequentially(true)
        .serve_at(FACTORY, factory)
        .build()
        .await?;
    const DBUS: Option<&str> = Some("org.freedesktop.DBus");
    const PATH: &str = "/org/freedesktop/DBus";
    bus.call_method(DBUS, PATH, DBUS, "Hello", &()).await?;
    let reply = bus
        .call_method(DBUS, PATH, DBUS, "RequestName", &(NAME, 4u32))
        .await?;
    let status: u32 = reply.body().deserialize()?;
    anyhow::ensure!(
        matches!(status, 1 | 4),
        tr!("IBus engine name is already in use")
    );
    service.ibus(true);
    let mut stream = zbus::MessageStream::from(&bus);
    let mut changes = service.changes();
    loop {
        tokio::select! {
            message=stream.next()=>if !matches!(message,Some(Ok(_))){break;},
            _=changes.changed()=>{
                let active=contexts.read().clone();
                for (path,state) in active {
                    if let Some(s)=state.upgrade() {
                        let mut ctx=s.lock().await;
                        let old=ctx.session.version;
                        ctx.session.update(&service.view());
                        ctx.sync_learning();
                        if !matches!(ctx.focus, Focus::Idle) {
                            let emitter=SignalEmitter::new(&bus,path.as_str())?;
                            ctx.sync_surrounding(&emitter).await?;
                            if old!=ctx.session.version {
                                ctx.render(&emitter).await?;
                            }
                            ctx.menu(&emitter, true).await?;
                        }
                    }
                }
                contexts.write().retain(|(_,s)|s.strong_count()>0);
            }
        }
    }
    Ok(())
}

pub async fn run(service: Service) {
    loop {
        let _ = connect(&service).await;
        service.ibus(false);
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_caret_must_advance_past_its_initial_layout() {
        let mut focus = ShellFocus::new();
        assert!(!focus.advanced(0, 0, 0));
        assert!(!focus.advanced(814, 2, 17));
        assert!(!focus.advanced(816, 2, 17));
        assert!(focus.advanced(825, 2, 17));

        let mut focus = ShellFocus::new();
        assert!(!focus.advanced(0, 0, 17));
        assert!(focus.advanced(-8, 0, 17));
    }

    #[test]
    fn late_focus_id_preserves_only_the_current_context() {
        let view = crate::engine::fixture();
        let mut session = Session::new(&view);
        let mut focus = Focus::Idle;
        assert!(!focus.enter(None));
        session.focus(None, None, &view);
        assert!(session.handle(Key::Char('n'), 0, 1, &view).handled);
        assert!(focus.enter(Some("/editor".into())));
        session.identify(app_id("gtk4:editor"), None);
        assert_eq!(session.preedit(), ("n".into(), 1));
        assert!(!focus.enter(Some("/other".into())));
        session.focus(app_id("qt6:other"), None, &view);
        assert!(!session.handle(Key::Space, 0, 2, &view).handled);
        assert_eq!(app_id("editor"), None);
        assert_eq!(app_id("gtk4:title with spaces"), None);
    }

    #[test]
    fn orientation_is_stable_across_pages_and_respects_desktop_layout() {
        let orientation = |s: &Session| {
            let Variant::Structure(table) = lookup(s) else {
                panic!("expected a lookup table")
            };
            i32::try_from(table.fields()[6].clone()).unwrap()
        };
        for (vertical, follow_panel, short, long) in [
            (false, false, 0, 1),
            (true, false, 1, 1),
            (false, true, 2, 2),
        ] {
            let mut view = crate::engine::fixture();
            let config = Arc::make_mut(&mut view.config);
            config.vertical = vertical;
            config.follow_panel = follow_panel;
            config.annotations = false;
            let mut s = Session::new(&view);
            s.handle(Key::Char('n'), 0, 0, &view);
            let mut choice = s.candidates[0].clone();
            choice.text = "你".into();
            s.candidates = vec![choice; 2 * s.page_size()];
            assert_eq!(orientation(&s), short);
            for c in s.candidates.iter_mut().skip(view.config.page_size) {
                c.text = "我们明天几点出发".into();
            }
            assert_eq!(orientation(&s), long);
            s.handle(Key::PanelPageDown, 0, 0, &view);
            assert_eq!(s.page(), 1);
            assert_eq!(orientation(&s), long);
        }
    }

    #[test]
    fn preedit_window_keeps_the_caret_and_underline_in_character_offsets() {
        let text = "你".repeat(10) + &"abcde".repeat(24);
        for cursor in 0..=130 {
            let p = panel_preedit(Preedit {
                text: text.clone(),
                cursor,
                underline: cursor.saturating_sub(1)..(cursor + 2).min(130),
            });
            let shown = p.text.chars().collect::<Vec<_>>();
            assert!(shown.len() <= PREVIEW_CELLS + 2);
            assert_eq!(p.underline.start, p.cursor.saturating_sub(1));
            assert_eq!(p.underline.end, p.cursor + 2.min(130 - cursor));
            assert_eq!(shown.get(p.cursor).copied(), text.chars().nth(cursor));
            if cursor > 0 {
                assert_eq!(Some(shown[p.cursor - 1]), text.chars().nth(cursor - 1));
            }
        }
    }

    #[test]
    fn eliding_a_long_preview_preserves_the_full_url_and_its_conversion() {
        let view = crate::engine::fixture();
        let mut s = Session::new(&view);
        let url = format!("https://example.org/{}/demo.txt", "0".repeat(96));
        let raw = format!("qingchakan{url}");
        for c in raw.chars() {
            s.handle(Key::Char(c), 0, 0, &view);
        }
        let preview = panel_label(s.candidates[0].label(false));
        assert!(preview.starts_with("请查看https://example.org/"));
        assert!(preview.contains('…') && preview.ends_with("/demo.txt"));
        assert!(preview.chars().map(cells).sum::<usize>() <= 82);
        assert_eq!(s.display_preedit().text, raw);
        assert_eq!(
            s.handle(Key::Space, 0, 0, &view).commit,
            Some(format!("请查看{url}"))
        );
    }

    #[test]
    fn paging_keeps_the_auxiliary_row_stable_and_private_fields_hide_it() {
        let view = crate::engine::fixture();
        let mut s = Session::new(&view);
        for c in "ni".chars() {
            s.handle(Key::Char(c), 0, 0, &view);
        }
        assert_eq!(panel_hint(&s), None);
        s.handle(Key::PanelPageDown, 0, 0, &view);
        assert_eq!(s.page(), 1);
        assert_eq!(panel_hint(&s), None);
        s.set_content(false, true);
        assert!(panel_hint(&s).is_none());
        for c in "ni".chars() {
            s.handle(Key::Char(c), 0, 0, &view);
        }
        assert_eq!(panel_hint(&s).as_deref(), Some(tr!("Private mode")));
        s.set_content(true, true);
        assert!(panel_hint(&s).is_none());
    }

    #[test]
    fn reading_a_long_multiline_phrase_preserves_the_original_text() {
        let side = "a".repeat(38);
        let long = format!("{side}👩‍💻{}e\u{301}{side}", "字".repeat(40));
        assert_eq!(panel_label(long), format!("{side}👩‍💻…e\u{301}{side}"));
        let view = crate::engine::fixture();
        let mut s = Session::new(&view);
        for c in "ni".chars() {
            s.handle(Key::Char(c), 0, 0, &view);
        }
        let phrase = format!("{}👩‍💻\r\n{}\n好", "a".repeat(39), "嗯".repeat(26));
        s.candidates[0].text.clone_from(&phrase);
        let label = s.candidates[0].label(false);
        assert_eq!(label.matches('↵').count(), 2);
        assert!(!label.contains(['\r', '\n']));
        for exit in [Key::Escape, Key::Space] {
            for key in [Key::Menu(None), Key::Enter] {
                let action = s.handle(key, 0, 0, &view);
                assert!(action.commit.is_none() && action.learned.is_empty());
                if key == Key::Menu(None) {
                    let title = panel_hint(&s).unwrap();
                    assert!(title.starts_with(&format!("{}…", "a".repeat(20))));
                    assert!(!title.contains(['\n', '\r']));
                }
            }
            let mut shown = String::new();
            for page in 0..3 {
                let chunk = s.menu.as_ref().unwrap().labels().next().unwrap();
                if page == 1 {
                    assert!(chunk.starts_with("👩‍💻"));
                }
                shown.push_str(&chunk);
                s.handle(Key::Right, 0, 0, &view);
            }
            assert_eq!(shown, label);
            let result = s.handle(exit, 0, 0, &view);
            if exit == Key::Escape {
                assert!(result.commit.is_none() && s.composing() && s.menu.is_none());
                assert_eq!(s.highlight, 0);
            } else {
                assert_eq!(result.commit.as_deref(), Some(phrase.as_str()));
            }
        }
    }

    #[test]
    fn app_rules_require_an_identified_writable_nonprivate_context() {
        let view = crate::engine::fixture();
        let mut session = Session::new(&view);
        assert!(editable_app(&session, true).is_none());
        session.focus(app_id("gtk4:org.quills.Editor"), None, &view);
        assert_eq!(editable_app(&session, true), Some("org.quills.Editor"));
        assert!(editable_app(&session, false).is_none());
        for (direct, private) in [(true, false), (false, true), (true, true)] {
            session.set_content(direct, private);
            assert!(editable_app(&session, true).is_none());
        }
        session.set_content(false, false);
        session.blur();
        assert!(editable_app(&session, true).is_none());
    }

    #[test]
    fn direct_fields_temporarily_disable_the_mode_indicator() {
        let mut session = Session::new(&crate::engine::fixture());
        for (traditional, chinese) in [(false, "翎简"), (true, "翎繁")] {
            session.traditional = traditional;
            for direct in [false, true, false] {
                session.set_content(direct, direct);
                let (_, updates) = properties(&session, true, true);
                let Variant::Structure(mode) = &updates[0] else {
                    panic!("expected an IBus property");
                };
                assert_eq!(mode.fields()[7], Variant::Bool(!direct));
                assert_eq!(mode.fields()[9], Variant::U32(u32::from(!direct)));
                let symbol = if direct { "翎英" } else { chinese };
                assert_eq!(mode.fields()[11], Variant::new(text(symbol)));
            }
        }
    }

    #[test]
    fn signatures() {
        let s = Session::new(&crate::engine::fixture());
        assert_eq!(text("你好").value_signature().to_string(), "(sa{sv}sv)");
        assert_eq!(
            lookup(&s).value_signature().to_string(),
            "(sa{sv}uubbiavav)"
        );
        let (menu, updates) = properties(&s, true, true);
        assert_eq!(menu.value_signature().to_string(), "(sa{sv}av)");
        assert_eq!(
            updates[0].value_signature().to_string(),
            "(sa{sv}suvsvbbuvv)"
        );
    }
}
