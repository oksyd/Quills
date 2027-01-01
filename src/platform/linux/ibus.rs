//! IBus uses a private D-Bus connection and dynamically typed serializables.
//! No protocol objects or user text are exported on the management bus.
use crate::{
    config::Mode,
    engine::session::{Key, Session},
    service::Service,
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
use tokio::sync::Mutex;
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
    styled_text(s, 0)
}

fn styled_text(s: &str, pending: usize) -> Value {
    let mut attrs = Vec::<Value>::new();
    if pending > 0 {
        // IBusAttribute uses character offsets. Underline the pending input,
        // leaving earlier confirmed text visually distinct.
        let end = s.chars().count();
        attrs.push(Variant::from((
            "IBusAttribute",
            Attachments::new(),
            1u32, // IBUS_ATTR_TYPE_UNDERLINE
            1u32, // IBUS_ATTR_UNDERLINE_SINGLE
            end.saturating_sub(pending) as u32,
            end as u32,
        )));
    }
    let attrs = Variant::from(("IBusAttrList", Attachments::new(), attrs));
    Variant::from(("IBusText", Attachments::new(), s.to_owned(), attrs))
}

fn lookup(session: &Session) -> Value {
    if let Some(menu) = &session.menu {
        let entries: Vec<_> = menu.labels().map(|label| text(&label)).collect();
        return table(entries.len(), menu.cursor, 1, entries);
    }
    let cfg = session.config();
    let candidates: Vec<_> = session
        .candidates
        .iter()
        .map(|c| text(&c.label(cfg.annotations)))
        .collect();
    let orientation = if cfg.follow_panel {
        2
    } else {
        i32::from(cfg.vertical)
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
fn properties(session: &Session) -> (Value, Value) {
    let enabled = session.input_enabled();
    let property = |key: &'static str, title: &str, active: bool, symbol: &str| {
        Variant::from((
            "IBusProperty",
            Attachments::new(),
            key,
            u32::from(key != "settings"),
            text(title),
            "",
            text(title),
            key != INPUT_MODE || session.can_switch_mode(),
            true,
            u32::from(active),
            property_list(vec![]),
            text(symbol),
        ))
    };
    let chinese = enabled && session.mode == Mode::Chinese;
    let mode = property(
        INPUT_MODE,
        tr!("Chinese"),
        chinese,
        if chinese { "翎" } else { "英" },
    );
    let mut props = vec![mode.clone()];
    for (key, title, active) in [
        (
            "traditional",
            tr!("Traditional Chinese"),
            session.traditional,
        ),
        (
            "punctuation",
            tr!("Chinese punctuation"),
            session.punctuation,
        ),
        ("full_width", tr!("Full width"), session.full_width),
        ("privacy", tr!("Private mode"), session.private()),
        ("settings", tr!("Quills Settings"), false),
    ] {
        props.push(property(key, title, active, title));
    }
    (property_list(props), mode)
}

fn app_id(client: &str) -> Option<String> {
    let (host, id) = client.split_once(':')?;
    if !matches!(
        host,
        "gtk" | "gtk2" | "gtk3" | "gtk4" | "qt" | "qt5" | "qt6" | "wayland" | "application"
    ) || id.is_empty()
        || id.len() > 200
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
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

struct Context {
    session: Session,
    service: Service,
    caps: u32,
    focus: Focus,
    surrounding_requested: bool,
}

impl Context {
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
        self.surrounding_requested = false;
        self.session.blur();
    }

    async fn render(&self, emitter: &SignalEmitter<'_>) -> zbus::Result<()> {
        let s = &self.session;
        let (preedit, cursor) = s.preedit();
        emitter
            .emit(
                ENGINE,
                "UpdatePreeditText",
                &(
                    styled_text(&preedit, s.pending_chars()),
                    cursor as u32,
                    s.composing(),
                    0u32,
                ),
            )
            .await?;
        emitter
            .emit(
                ENGINE,
                "UpdateLookupTable",
                &(lookup(s), s.menu.is_some() || !s.candidates.is_empty()),
            )
            .await?;
        let title = s.menu.as_ref().map(|menu| menu.title(s));
        let hint = title.as_deref().or(s.hint);
        emitter
            .emit(
                ENGINE,
                "UpdateAuxiliaryText",
                &(text(hint.unwrap_or_default()), hint.is_some()),
            )
            .await
    }
    async fn menu(&self, e: &SignalEmitter<'_>) -> zbus::Result<()> {
        let (menu, mode) = properties(&self.session);
        e.emit(ENGINE, "RegisterProperties", &(menu,)).await?;
        // GNOME Shell only reads the first registration after an engine switch.
        e.emit(ENGINE, "UpdateProperty", &(mode,)).await
    }
    async fn focus(
        &mut self,
        id: Option<String>,
        app: Option<String>,
        e: &SignalEmitter<'_>,
    ) -> zbus::Result<()> {
        let view = self.service.view();
        let remembered = app.as_deref().and_then(|id| self.service.recalled(id));
        if self.focus.enter(id) {
            self.session.identify(app, remembered);
        } else {
            self.surrounding_requested = false;
            self.session.focus(app, remembered, &view);
        }
        self.menu(e).await?;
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
        let was_private = self.session.private();
        let was_enabled = self.session.can_switch_mode();
        self.session
            .set_content(matches!(purpose, 8 | 9), hints & (1 << 11) != 0);
        if self.session.private() != was_private || self.session.can_switch_mode() != was_enabled {
            self.menu(e).await?;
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
            surrounding_requested: false,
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
        let mut ctx = self.0.lock().await;
        let snap = ctx.service.view();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let previous = ctx.session.composing();
        let old_mode = ctx.session.mode;
        ctx.session.read_only = !ctx.service.writable();
        let action = ctx.session.handle(key, mods, now, &snap);
        if let Some(edit) = action.edit {
            let version = ctx.session.version;
            let receiver = ctx.service.edit(&edit, snap.personal.generation);
            let weak = Arc::downgrade(&self.0);
            let emitter = e.to_owned();
            tokio::spawn(async move {
                let saved = match receiver {
                    Ok(rx) => matches!(rx.await, Ok(Ok(()))),
                    Err(_) => false,
                };
                let Some(context) = weak.upgrade() else {
                    return;
                };
                let mut ctx = context.lock().await;
                let latest = ctx.service.view();
                if ctx
                    .session
                    .edit_finished(version, *edit, saved, &latest, now / 1000)
                {
                    let _ = ctx.render(&emitter).await;
                }
            });
        }
        if let Some(commit) = action.commit {
            e.emit(ENGINE, "CommitText", &(text(&commit),)).await?;
            ctx.service
                .learn(action.learned, now / 1000, snap.personal.generation);
        }
        if action.mode_changed {
            if old_mode != ctx.session.mode {
                ctx.remember();
            }
            ctx.menu(e).await?;
        }
        ctx.sync_surrounding(e).await?;
        if action.handled || (previous && !ctx.session.composing()) {
            ctx.render(e).await?;
        }
        Ok(action.handled)
    }
}

fn translate(key: u32, state: u32) -> Option<(Key, u8)> {
    let release = state & (1 << 30) != 0;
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

#[zbus::interface(name = "org.freedesktop.IBus.Engine", spawn = false)]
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
        Ok(self
            .0
            .lock()
            .await
            .focus(Some(path.into()), app_id(client), &e)
            .await?)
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
        Ok(self.0.lock().await.menu(&e).await?)
    }
    async fn disable(&self, #[zbus(signal_emitter)] e: SignalEmitter<'_>) -> zbus::fdo::Result<()> {
        self.focus_out(e).await
    }
    fn set_cursor_location(&self, _x: i32, _y: i32, _width: i32, _height: i32) {}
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
        _state: u32,
        #[zbus(signal_emitter)] e: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        if name == "settings" {
            tokio::spawn(async {
                if let Ok(exe) = std::env::current_exe() {
                    let _ = tokio::process::Command::new(exe)
                        .arg("settings")
                        .status()
                        .await;
                }
            });
        } else {
            let mut ctx = self.0.lock().await;
            let name = if name == INPUT_MODE { "mode" } else { name };
            if name == "mode" && !ctx.session.can_switch_mode() {
                return Ok(());
            }
            ctx.session.toggle(name);
            if name == "mode" {
                ctx.remember();
            }
            ctx.sync_surrounding(&e).await?;
            ctx.menu(&e).await?;
            ctx.render(&e).await?;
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
                        if !matches!(ctx.focus, Focus::Idle) {
                            let emitter=SignalEmitter::new(&bus,path.as_str())?;
                            ctx.sync_surrounding(&emitter).await?;
                            if old!=ctx.session.version {
                                ctx.render(&emitter).await?;
                            }
                            ctx.menu(&emitter).await?;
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
    fn signatures() {
        let s = Session::new(&crate::engine::fixture());
        assert_eq!(text("你好").value_signature().to_string(), "(sa{sv}sv)");
        assert_eq!(
            lookup(&s).value_signature().to_string(),
            "(sa{sv}uubbiavav)"
        );
        let (menu, mode) = properties(&s);
        assert_eq!(menu.value_signature().to_string(), "(sa{sv}av)");
        assert_eq!(mode.value_signature().to_string(), "(sa{sv}suvsvbbuvv)");
    }
}
