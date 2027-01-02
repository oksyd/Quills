//! One writer per data directory. The hot path never touches the filesystem.
//! A bounded channel carries learning deltas and management transactions.
mod diagnostics;
use crate::{
    config::{Config, Mode, valid_app_id},
    engine::{
        Resources, Snapshot,
        dictionary::Lexicon,
        learning::{CandidateEdit, JOINED, Preference, Stat, preference_key},
    },
    paths::{self, AppPaths},
    storage::{Pref, Record, Reply, Request, Scope, database::Database},
};
use anyhow::{Context, Result, bail, ensure};
use diagnostics::{Event, record};
use parking_lot::RwLock;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;
use uuid::Uuid;

const FLUSH: Duration = Duration::from_secs(5);
const LIMIT: usize = 8192;

enum Work {
    SaveModes,
    Log(Event),
    Learn {
        generation: u64,
        keys: Vec<String>,
        now: u64,
    },
    Edit {
        generation: u64,
        edit: Box<CandidateEdit>,
        reply: oneshot::Sender<Result<()>>,
    },
    Manage(Box<Request>, oneshot::Sender<Result<Reply>>),
    Stop,
}

enum Warning {
    Configuration(String),
    Unavailable(String),
    MissingResources,
    Damaged,
    Busy,
    Full,
    SaveFailed,
    Retry,
    Cleanup,
}

impl Warning {
    // Compact status is visible without opening diagnostics. Never expose
    // raw filesystem errors, application IDs or configuration contents.
    fn summary(&self) -> String {
        match self {
            Self::Configuration(_) => {
                tr!("Could not load settings. Review the configuration.").into()
            }
            Self::Unavailable(_) => {
                tr!("Personal dictionary unavailable. Check access and free space.").into()
            }
            Self::Damaged => {
                tr!("Personal dictionary damaged. Writes paused. Check your backup.").into()
            }
            Self::Full => tr!("Learning paused. Check free space. Quills will retry.").into(),
            _ => self.message(),
        }
    }

    fn message(&self) -> String {
        match self {
            Self::Configuration(message) => message.clone(),
            Self::Unavailable(reason) => tf!("Personal data unavailable: {}", reason),
            Self::MissingResources => {
                tr!("Base dictionary unavailable. Reinstall Quills. Keys pass through unchanged.")
                    .into()
            }
            Self::Damaged => tr!("Personal data is damaged. Writes paused.").into(),
            Self::Busy => tr!("The queue is busy. App modes have not been saved.").into(),
            Self::Full => tr!("Write queue full. Learning paused.").into(),
            Self::SaveFailed => tr!("Cannot save app modes. Check the state directory.").into(),
            Self::Retry => tr!("Cannot save word frequencies. Retrying automatically.").into(),
            Self::Cleanup => tr!("App memory is off. Could not remove the old mode file.").into(),
        }
    }
}

struct Inner {
    tx: SyncSender<Work>,
    view: RwLock<Snapshot>,
    memory: RwLock<HashMap<String, Mode>>,
    paused_apps: RwLock<HashSet<String>>,
    recent_apps: RwLock<Vec<String>>,
    pub writable: AtomicBool,
    log_error: AtomicBool,
    warning: RwLock<Option<Warning>>,
    pub ibus: AtomicBool,
    pub changed: tokio::sync::watch::Sender<u64>,
}

#[derive(Clone)]
pub struct Service(Arc<Inner>);
pub struct Writer(thread::JoinHandle<Result<()>>);

impl Service {
    pub fn start(paths: AppPaths) -> Result<(Self, Writer)> {
        let (config, warning) = Config::load(&paths);
        crate::i18n::set_english(config.language == "en");
        let mut warning = warning.map(Warning::Configuration);
        let resources = load_resources(&paths, &config)
            .map_err(|_| {
                warning = Some(Warning::MissingResources);
            })
            .ok();
        let mut snap = Snapshot::new(config, resources);
        let db = match Database::open(&paths) {
            Ok(db) => match db.personal(&snap.config) {
                Ok(personal) => {
                    snap.personal = Arc::new(personal);
                    Some(db)
                }
                Err(_) => {
                    warning = Some(Warning::Damaged);
                    None
                }
            },
            Err(e) => {
                let code = e
                    .downcast_ref::<rusqlite::Error>()
                    .and_then(rusqlite::Error::sqlite_error_code);
                warning = Some(
                    if matches!(
                        code,
                        Some(
                            rusqlite::ErrorCode::DatabaseCorrupt
                                | rusqlite::ErrorCode::NotADatabase
                        )
                    ) {
                        Warning::Damaged
                    } else {
                        Warning::Unavailable(e.to_string())
                    },
                );
                None
            }
        };
        let memory = if snap.config.remember {
            fs::read_to_string(paths.state_dir.join("app-modes.toml"))
                .ok()
                .and_then(|text| toml::from_str::<HashMap<String, Mode>>(&text).ok())
                .unwrap_or_default()
                .into_iter()
                .filter(|(id, mode)| *mode != Mode::Bypass && id.len() <= 200)
                .take(512)
                .collect()
        } else {
            HashMap::new()
        };
        let (tx, rx) = mpsc::sync_channel(1024);
        let service = Self(Arc::new(Inner {
            tx,
            view: RwLock::new(snap),
            memory: RwLock::new(memory),
            paused_apps: RwLock::default(),
            recent_apps: RwLock::default(),
            writable: AtomicBool::new(db.is_some()),
            log_error: AtomicBool::new(false),
            ibus: AtomicBool::new(false),
            warning: RwLock::new(warning),
            changed: tokio::sync::watch::channel(0).0,
        }));
        let s = service.clone();
        let join = thread::Builder::new()
            .name("quills-writer".into())
            .spawn(move || worker(s, paths, db, rx))?;
        Ok((service, Writer(join)))
    }

    pub fn view(&self) -> Snapshot {
        self.0.view.read().clone()
    }
    pub fn writable(&self) -> bool {
        self.0.writable.load(Ordering::Relaxed)
    }
    pub fn changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.0.changed.subscribe()
    }
    pub fn ibus(&self, active: bool) {
        if self.0.ibus.swap(active, Ordering::Relaxed) != active
            && self.0.view.read().config.diagnostic_log
        {
            let _ = self.0.tx.try_send(Work::Log(if active {
                Event::IbusConnected
            } else {
                Event::IbusDisconnected
            }));
        }
    }
    pub fn remember(&self, id: &str, mode: Mode) {
        let cfg = self.0.view.read();
        if !cfg.config.remember || cfg.config.privacy || mode == Mode::Bypass || !self.writable() {
            return;
        }
        let mut memory = self.0.memory.write();
        if memory.get(id) == Some(&mode) || (memory.len() >= 512 && !memory.contains_key(id)) {
            return;
        }
        memory.insert(id.into(), mode);
        if self.0.tx.try_send(Work::SaveModes).is_err() {
            *self.0.warning.write() = Some(Warning::Busy);
        }
    }
    pub fn recalled(&self, id: &str) -> Option<Mode> {
        self.0.memory.read().get(id).copied()
    }

    pub fn learning_paused(&self, app: Option<&str>) -> bool {
        app.is_some_and(|id| self.0.paused_apps.read().contains(id))
    }

    // Shared across the application's input contexts, never serialized to
    // settings, mode history, sync records or backups.
    pub fn pause_learning(&self, id: &str, paused: bool) {
        if !valid_app_id(id) {
            return;
        }
        let mut apps = self.0.paused_apps.write();
        let changed = if paused {
            apps.insert(id.to_owned())
        } else {
            apps.remove(id)
        };
        drop(apps);
        if changed {
            if paused {
                self.0.recent_apps.write().retain(|app| app != id);
            }
            self.0.changed.send_modify(|_| {});
        }
    }
    // The picker needs the actual identifiers reported by IBus. Keep a
    // short list in memory only, separate from persisted mode preferences.
    pub fn note_app(&self, id: &str) {
        let view = self.0.view.read();
        let cfg = &view.config;
        if cfg.privacy
            || !cfg.learning
            || self.learning_paused(Some(id))
            || cfg.apps.get(id).is_some_and(|rule| rule.disable_learning)
        {
            return;
        }
        let mut recent = self.0.recent_apps.write();
        if recent.first().is_some_and(|first| first == id) {
            return;
        }
        recent.retain(|app| app != id);
        recent.insert(0, id.to_owned());
        recent.truncate(4);
    }
    pub fn learn(&self, keys: Vec<String>, now: u64, epoch: u64) {
        if keys.is_empty() || !self.writable() {
            return;
        }
        let mut snap = self.0.view.write();
        if epoch != snap.personal.generation || !snap.config.learning || snap.config.privacy {
            return;
        }
        if self
            .0
            .tx
            .try_send(Work::Learn {
                generation: epoch,
                keys: keys.clone(),
                now,
            })
            .is_err()
        {
            self.pause();
            return;
        }
        let cfg = snap.config.clone();
        Arc::make_mut(&mut snap.personal).learn(&keys, now, &cfg);
    }
    fn pause(&self) {
        self.0.writable.store(false, Ordering::Relaxed);
        *self.0.warning.write() = Some(Warning::Full);
    }

    // Enqueue in keystroke order, even when the caller is still awaiting
    // the acknowledgement of an earlier edit.
    pub fn edit(
        &self,
        edit: &CandidateEdit,
        generation: u64,
    ) -> Result<oneshot::Receiver<Result<()>>> {
        ensure!(self.writable(), tr!("Write access required"));
        let (reply, receiver) = oneshot::channel();
        self.0
            .tx
            .try_send(Work::Edit {
                generation,
                edit: Box::new(edit.clone()),
                reply,
            })
            .map_err(|_| anyhow::anyhow!(tr!("The writer is busy. Try again later")))?;
        Ok(receiver)
    }

    pub(crate) fn queue_request(
        &self,
        request: Request,
    ) -> Result<oneshot::Receiver<Result<Reply>>> {
        let (sender, receiver) = oneshot::channel();
        self.0
            .tx
            .try_send(Work::Manage(Box::new(request), sender))
            .map_err(|_| anyhow::anyhow!(tr!("The writer is busy. Try again later")))?;
        Ok(receiver)
    }

    pub async fn request(&self, request: Request) -> Result<Reply> {
        self.queue_request(request)?
            .await
            .context(tr!("The writer thread has stopped"))?
    }
    pub fn stop(&self, writer: Writer) -> Result<()> {
        let _ = self.0.tx.send(Work::Stop);
        writer
            .0
            .join()
            .map_err(|_| anyhow::anyhow!(tr!("The background thread stopped unexpectedly")))?
    }

    // This must stay available when the writer queue is full. Only a
    // pending automatic retry calls for a follow-up after the next flush.
    pub fn health(&self) -> (String, u64) {
        let warning = self.0.warning.read();
        let Some(warning) = warning.as_ref() else {
            return Default::default();
        };
        let retry = match warning {
            Warning::Full | Warning::Retry => FLUSH.as_secs() + 1,
            _ => 0,
        };
        (warning.summary(), retry)
    }

    fn status(&self) -> String {
        let snap = self.view();
        tf!(
            "IBus {} · Base entries: {} · Personal entries: {} · {}{}",
            if self.0.ibus.load(Ordering::Relaxed) {
                tr!("connected")
            } else {
                tr!("disconnected. Check your input sources or sign in again")
            },
            snap.resources.as_ref().map_or(0, |r| r.base.len()),
            snap.personal.words.len(),
            self.0
                .warning
                .read()
                .as_ref()
                .map_or_else(|| tr!("Local data OK").to_owned(), Warning::message),
            if snap.config.diagnostic_log && self.0.log_error.load(Ordering::Relaxed) {
                tr!(" · Cannot write the diagnostic log")
            } else {
                ""
            }
        )
    }
}

pub(crate) fn load_resources(paths: &AppPaths, cfg: &Config) -> Result<Resources> {
    let mut res = Resources::load(&paths.resource_dir, cfg)?;
    if let Ok(entries) = fs::read_dir(paths.data_dir.join("dictionaries")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "qd")
                && let Some(id) = path.file_stem().and_then(|s| s.to_str())
                && let Ok(lex) = Lexicon::open(&path, cfg)
            {
                res.domains.push((id.to_owned(), lex));
            }
        }
        res.domains.sort_by(|a, b| a.0.cmp(&b.0));
    }
    Ok(res)
}

fn save_modes(service: &Service, paths: &AppPaths) -> Result<()> {
    let modes = service.0.memory.read().clone();
    if modes.is_empty() || !service.view().config.remember {
        return Ok(());
    }
    paths::create_dir(&paths.state_dir)?;
    paths::atomic_write(
        &paths.state_dir.join("app-modes.toml"),
        toml::to_string(&modes)?.as_bytes(),
        true,
    )
}

struct Pending {
    epoch: u64,
    increments: HashMap<String, Stat>,
    retry: Option<(String, HashMap<String, Stat>)>,
}

impl Pending {
    fn new(epoch: u64) -> Self {
        Self {
            epoch,
            increments: HashMap::new(),
            retry: None,
        }
    }
    fn flush(&mut self, mut db: Option<&mut Database>) -> Result<()> {
        // A failed COMMIT can leave the writer unsure whether SQLite persisted
        // it. Keep that exact batch immutable so newer events cannot be lost
        // when the last successful ID is checked on retry.
        loop {
            if self.retry.is_none() {
                if self.increments.is_empty() {
                    return Ok(());
                }
                self.retry = Some((
                    Uuid::new_v4().to_string(),
                    std::mem::take(&mut self.increments),
                ));
            }
            if let Some((batch, increments)) = &self.retry {
                db.as_deref_mut()
                    .context(tr!("Write access required"))?
                    .flush(batch, self.epoch, increments)?;
            }
            self.retry = None;
        }
    }
}

fn worker(s: Service, paths: AppPaths, mut db: Option<Database>, rx: Receiver<Work>) -> Result<()> {
    if db.is_some() {
        record(&s, &paths, Event::Started);
    }
    let mut pending = Pending::new(s.view().personal.generation);
    let mut deadline = Instant::now() + FLUSH;
    loop {
        let timeout = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(timeout) {
            Ok(Work::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                let result = pending.flush(db.as_mut());
                if db.is_some() {
                    if result.is_err() {
                        record(&s, &paths, Event::WriteFailed);
                    }
                    record(&s, &paths, Event::Stopped);
                }
                return result;
            }
            Ok(Work::Log(event)) => {
                if db.is_some() {
                    record(&s, &paths, event);
                }
            }
            Ok(Work::SaveModes) => {
                if db.is_some() {
                    let failed = save_modes(&s, &paths).is_err();
                    let mut warning = s.0.warning.write();
                    if failed {
                        *warning = Some(Warning::SaveFailed);
                    } else if matches!(*warning, Some(Warning::SaveFailed | Warning::Busy)) {
                        *warning = None;
                    }
                }
            }
            Ok(Work::Learn {
                generation,
                keys,
                now,
            }) => {
                if pending.epoch != generation {
                    continue;
                }
                for key in keys {
                    if pending.increments.len() >= LIMIT && !pending.increments.contains_key(&key) {
                        s.pause();
                        break;
                    }
                    let stat = pending.increments.entry(key).or_default();
                    stat.count += 1;
                    stat.last = stat.last.max(now);
                }
            }
            Ok(Work::Edit {
                generation,
                edit,
                reply,
            }) => {
                let _ = reply.send(save_candidate(
                    &s,
                    &paths,
                    db.as_mut(),
                    &mut pending,
                    generation,
                    *edit,
                ));
            }
            Ok(Work::Manage(r, reply)) => {
                let logging = s.0.view.read().config.diagnostic_log;
                let result = manage(&s, &paths, db.as_mut(), &mut pending, *r);
                if !logging && db.is_some() && s.0.view.read().config.diagnostic_log {
                    record(&s, &paths, Event::Enabled);
                }
                let _ = reply.send(result);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if Instant::now() >= deadline {
            if pending.flush(db.as_mut()).is_err() {
                if db.is_some() && !matches!(*s.0.warning.read(), Some(Warning::Retry)) {
                    record(&s, &paths, Event::WriteFailed);
                }
                *s.0.warning.write() = Some(Warning::Retry);
            } else if db.is_some()
                && (!s.0.writable.swap(true, Ordering::Relaxed)
                    || matches!(*s.0.warning.read(), Some(Warning::Retry)))
            {
                record(&s, &paths, Event::WriteRecovered);
                *s.0.warning.write() = None;
            }
            deadline = Instant::now() + FLUSH;
        }
    }
}

fn save_candidate(
    service: &Service,
    paths: &AppPaths,
    database: Option<&mut Database>,
    pending: &mut Pending,
    generation: u64,
    edit: CandidateEdit,
) -> Result<()> {
    let db = database.context(tr!("Write access required"))?;
    let snap = service.view();
    ensure!(
        generation == snap.personal.generation && !snap.config.privacy && snap.config.enabled,
        tr!("Could not save the change")
    );
    // Only the writer changes preferences. Build the replacement outside
    // the view lock and preserve confirmations that arrive during disk I/O.
    let mut prefs = snap.personal.prefs.clone();
    let mut restored = None;
    let forgotten = match edit {
        CandidateEdit::AddWord { text, py } => {
            let word = crate::storage::Word {
                // A concurrent edit must not be overwritten by a stale popup.
                id: Uuid::new_v4().to_string(),
                text,
                py,
                weight: 1000,
                note: String::new(),
            };
            return manage(
                service,
                paths,
                Some(db),
                pending,
                Request::Save(Record::Word(word)),
            )
            .map(|_| ());
        }
        CandidateEdit::Rank(change) => {
            let scheme = change.scheme.name();
            let id = preference_key(scheme, &change.input, &change.key);
            ensure!(
                prefs.get(&id).copied().unwrap_or_default() == change.before,
                tr!("Could not save the change")
            );
            let pref = Pref {
                scheme: scheme.into(),
                input: change.input,
                key: change.key,
                state: change.after,
            };
            db.execute(Request::Save(Record::Pref(pref)), &snap.config)?;
            if change.after == Preference::Normal {
                Arc::make_mut(&mut prefs).remove(&id);
            } else {
                Arc::make_mut(&mut prefs).insert(id, change.after);
            }
            None
        }
        CandidateEdit::Forget(key) => {
            pending.flush(Some(db))?;
            let count = db.forget(&key)?;
            Some((key, count))
        }
        CandidateEdit::RestoreWord(key, stat) => {
            ensure!(
                key.starts_with(JOINED) && snap.config.learning,
                tr!("Could not save the change")
            );
            pending.flush(Some(db))?;
            db.restore_word(&key, stat)?;
            restored = Some((key, stat));
            None
        }
    };
    let revision = {
        let mut current = service.0.view.write();
        let personal = Arc::make_mut(&mut current.personal);
        personal.prefs = prefs;
        if let Some((key, count)) = forgotten {
            personal.stats.forget(&key, count);
        }
        if let Some((key, mut stat)) = restored {
            if let Some(new) = personal.stats.get(&key) {
                stat.count = stat.count.saturating_add(new.count);
                stat.last = stat.last.max(new.last);
            }
            personal.stats.set(key, stat, &snap.config);
        }
        current.revision = current.revision.wrapping_add(1);
        current.revision
    };
    service.0.changed.send_replace(revision);
    Ok(())
}

fn manage(
    s: &Service,
    paths: &AppPaths,
    mut database: Option<&mut Database>,
    pending: &mut Pending,
    r: Request,
) -> Result<Reply> {
    let mut snap = s.view();
    let mut reset_stats = false;
    let mut refresh_personal = false;
    let mut reload = false;
    let response = match r {
        Request::Status => return Reply::with(s.status(), s.0.ibus.load(Ordering::Relaxed)),
        Request::Settings => return Reply::with(s.status(), snap.config.as_ref()),
        Request::RecentApps => return Reply::with("", &*s.0.recent_apps.read()),
        Request::List => {
            let res = snap
                .resources
                .as_ref()
                .context(tr!("Base dictionary unavailable"))?;
            let mut desc = tf!(
                "base v1 · {} · {} · Enabled\ndeveloper v1 · {} · {}\npersonal · {} · SQLite",
                paths.resource_dir.display(),
                res.base.len(),
                res.developer.as_ref().map_or(0, Lexicon::len),
                if snap.config.developer {
                    tr!("Enabled")
                } else {
                    tr!("Disabled")
                },
                snap.personal.words.len()
            );
            // Keep the human-facing CLI summary independent of the settings list.
            let mut domains = Vec::with_capacity(res.domains.len());
            for (id, lex) in &res.domains {
                let active = !snap.config.inactive_domains.contains(id);
                domains.push((id, lex.len(), active));
                desc.push_str(&format!(
                    "\n{id} v1 · {} · {}",
                    lex.len(),
                    if active {
                        tr!("Enabled")
                    } else {
                        tr!("Disabled")
                    }
                ));
            }
            return Reply::with(desc, domains);
        }
        Request::SetAppMode { app, mode } => {
            ensure!(valid_app_id(&app), tr!("Invalid application ID in apps"));
            ensure!(!snap.config.privacy, tr!("Private mode"));
            let mut config = Box::new((*snap.config).clone());
            let rule = config.apps.entry(app.clone()).or_default();
            rule.mode = mode;
            if mode.is_none() && !rule.disable_learning {
                config.apps.remove(&app);
            }
            return manage(s, paths, database, pending, Request::Configure(config));
        }
        Request::SavePreferences {
            mut config,
            edited_apps,
        } => {
            // An open settings window can predate a rule set from the panel.
            // Merge on the writer so an unrelated autosave cannot erase it.
            let mut apps = snap.config.apps.clone();
            for app in edited_apps {
                if let Some(rule) = config.apps.get(&app) {
                    apps.insert(app, rule.clone());
                } else {
                    apps.remove(&app);
                }
            }
            config.apps = apps;
            return crate::i18n::with_english(config.language == "en", || {
                manage(s, paths, database, pending, Request::Configure(config))
            });
        }
        Request::Configure(cfg) => {
            ensure!(
                database.is_some(),
                tr!("Another session holds the write lock or personal data is unavailable")
            );
            cfg.validate()?;
            if cfg.requires_resource_reload(&snap.config) {
                snap.resources = Some(Arc::new(load_resources(paths, &cfg)?));
                refresh_personal = true;
            }
            cfg.save(paths)?;
            crate::i18n::set_english(cfg.language == "en");
            if !cfg.remember && snap.config.remember {
                let file = paths.state_dir.join("app-modes.toml");
                if let Err(e) = fs::remove_file(file)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    *s.0.warning.write() = Some(Warning::Cleanup);
                }
            }
            snap.config = Arc::new(*cfg);
            Reply::message(tr!("Settings saved"))
        }
        Request::InstallDomain { name, file } => {
            ensure!(database.is_some(), tr!("No write access"));
            let target = domain_path(paths, &name)?;
            paths::create_dir(paths::parent(&target))?;
            ensure!(
                file.metadata()?.len() <= 256 << 20,
                tr!("Dictionary too large")
            );
            let staged = tempfile::NamedTempFile::new_in(paths::parent(&target))?;
            std::io::copy(&mut fs::File::open(file)?, &mut staged.as_file())?;
            staged.as_file().sync_all()?;
            Lexicon::open(staged.path(), &snap.config)?;
            staged.persist(target)?;
            reload = true;
            Reply::message(tr!("Domain dictionary installed"))
        }
        Request::RemoveDomain { name } => {
            ensure!(database.is_some(), tr!("No write access"));
            fs::remove_file(domain_path(paths, &name)?)?;
            reload = true;
            Reply::message(tr!("Domain dictionary removed"))
        }
        Request::Backup {
            file,
            scope: Scope::Config,
        } => {
            paths::atomic_write(
                &file,
                toml::to_string_pretty(snap.config.as_ref())?.as_bytes(),
                false,
            )?;
            return Ok(Reply::message(tr!("Settings backed up")));
        }
        Request::Restore { ref file, apply } if is_config(file)? => {
            let text = fs::read_to_string(file)?;
            ensure!(
                text.lines()
                    .any(|l| !l.trim().starts_with('#') && l.contains('=')),
                tr!("The settings backup is empty")
            );
            let new = Config::parse(&text)?;
            if !apply {
                return Ok(Reply::message(tr!(
                    "This backup will replace current settings"
                )));
            }
            paths::create_dir(&paths.config_dir)?;
            paths::atomic_write(
                &paths
                    .config_dir
                    .join(format!("rollback-{}.toml", Uuid::new_v4())),
                toml::to_string_pretty(snap.config.as_ref())?.as_bytes(),
                false,
            )?;
            let saved = manage(
                s,
                paths,
                database,
                pending,
                Request::Configure(Box::new(new)),
            )?;
            return Reply::with(saved.message, Scope::Config);
        }
        request => {
            if database.is_none() {
                bail!("{}", s.status());
            }
            if matches!(
                request,
                Request::Backup { .. } | Request::Restore { apply: true, .. }
            ) {
                pending.flush(database.as_deref_mut())?;
            }
            if matches!(request, Request::SyncMerge(_) | Request::SyncPlan(_)) {
                ensure!(snap.config.sync.enabled, tr!("Sync is disabled"));
            }
            reset_stats = matches!(
                request,
                Request::Clear {
                    scope: Scope::Learning | Scope::All
                } | Request::Restore { apply: true, .. }
            );
            let changed = request.changes_dictionaries();
            let reply = database
                .as_deref_mut()
                .unwrap()
                .execute(request, &snap.config)?;
            if !changed {
                return Ok(reply);
            }
            refresh_personal = true;
            reply
        }
    };
    if reload {
        snap.resources = Some(Arc::new(load_resources(paths, &snap.config)?));
    }
    if refresh_personal {
        let personal = database
            .context(tr!("Personal data unavailable"))?
            .personal(&snap.config)?;
        if reset_stats {
            *pending = Pending::new(personal.generation);
        }
        snap.personal = Arc::new(personal);
    }
    snap.revision = snap.revision.wrapping_add(1);
    let revision = snap.revision;
    {
        let mut current = s.0.view.write();
        if !snap.config.remember {
            s.0.memory.write().clear();
        }
        if snap.config.privacy || !snap.config.learning || reset_stats {
            s.0.recent_apps.write().clear();
        } else if snap.config.apps != current.config.apps {
            s.0.recent_apps.write().retain(|id| {
                !snap
                    .config
                    .apps
                    .get(id)
                    .is_some_and(|rule| rule.disable_learning)
            });
        }
        if !refresh_personal {
            snap.personal = current.personal.clone();
        } else if !reset_stats {
            let mut stats = current.personal.stats.clone();
            if current.config.scheme != snap.config.scheme
                || current.config.keymap != snap.config.keymap
            {
                stats.reindex(&snap.config);
            }
            Arc::make_mut(&mut snap.personal).stats = stats;
        }
        *current = snap;
    }
    s.0.changed.send_replace(revision);
    Ok(response)
}

fn is_config(file: &Path) -> Result<bool> {
    use std::io::Read;
    let mut magic = [0u8; 16];
    let mut f = fs::File::open(file)?;
    if f.metadata()?.len() > 1024 * 1024 {
        return Ok(false);
    }
    let n = f.read(&mut magic)?;
    Ok(n < 16 || &magic != b"SQLite format 3\0")
}

pub(crate) fn valid_domain_name(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
        && !matches!(id, "base" | "developer" | "personal")
}

fn domain_path(paths: &AppPaths, id: &str) -> Result<std::path::PathBuf> {
    ensure!(valid_domain_name(id), tr!("Invalid domain dictionary ID"));
    Ok(paths.data_dir.join("dictionaries").join(format!("{id}.qd")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        engine::session::{EditResult, Key, Session},
        storage::Word,
    };

    #[test]
    fn health_summaries_never_expose_configuration_or_filesystem_details() {
        for warning in [
            Warning::Unavailable("sensitive".into()),
            Warning::Configuration("sensitive".into()),
        ] {
            for english in [false, true] {
                crate::i18n::with_english(english, || {
                    let summary = warning.summary();
                    assert!(!summary.is_empty() && !summary.contains("sensitive"));
                });
            }
        }
    }

    #[tokio::test]
    async fn damaged_database_keeps_input_available_and_reports_a_safe_status() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = paths::fixture(tmp.path());
        fs::create_dir_all(&paths.data_dir)?;
        let damaged = [0x42u8; 4096];
        fs::write(paths.database(), damaged)?;
        let (service, writer) = Service::start(paths.clone())?;
        let (message, retry) = service.health();
        assert_eq!(retry, 0);
        assert!(!message.is_empty() && !message.contains(tmp.path().to_str().unwrap()));
        assert!(matches!(*service.0.warning.read(), Some(Warning::Damaged)));
        assert!(!service.writable());
        type_and_commit(&service);
        for language in ["zh", "en"] {
            let mut config = (*service.view().config).clone();
            config.language = language.to_owned();
            let error = service
                .request(Request::SavePreferences {
                    config: Box::new(config),
                    edited_apps: Default::default(),
                })
                .await
                .unwrap_err();
            assert_eq!(error.to_string().is_ascii(), language == "en");
        }
        service.stop(writer)?;
        assert_eq!(fs::read(paths.database())?, damaged);
        Ok(())
    }

    #[tokio::test]
    async fn temporary_pause_is_shared_by_app_and_never_saved() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = paths::fixture(tmp.path());
        let (service, writer) = Service::start(paths.clone())?;
        assert_eq!(service.health(), (String::new(), 0));
        let mut changes = service.changes();
        service.note_app("editor");
        service.pause_learning("editor", true);
        assert!(changes.has_changed()?);
        changes.borrow_and_update();
        service.pause_learning("editor", true);
        service.pause_learning("invalid/id", true);
        assert!(!changes.has_changed()?);
        assert!(service.clone().learning_paused(Some("editor")));
        assert!(!service.learning_paused(Some("other")));
        service.note_app("editor");
        assert!(
            service
                .request(Request::RecentApps)
                .await?
                .data::<Vec<String>>()?
                .is_empty()
        );
        service.stop(writer)?;
        let (service, writer) = Service::start(paths)?;
        assert!(!service.learning_paused(Some("editor")));
        service.stop(writer)
    }

    #[test]
    fn domain_names_stay_in_the_dictionary_directory() {
        assert!(valid_domain_name("编程词库_2026-beta"));
        assert!(valid_domain_name(&"a".repeat(64)));
        assert!(!valid_domain_name(&"词".repeat(22)));
        for invalid in [
            "",
            ".",
            "../词库",
            "a/b",
            "a\\b",
            "a\nb",
            "base",
            "developer",
            "personal",
        ] {
            assert!(!valid_domain_name(invalid));
        }
    }

    #[tokio::test]
    async fn app_mode_preserves_learning_and_survives_an_open_settings_window() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = paths::fixture(tmp.path());
        let (service, writer) = Service::start(paths.clone())?;
        let app = "org.quills.Editor";
        let mut cfg = Config::default();
        cfg.apps.entry(app.into()).or_default().disable_learning = true;
        service
            .request(Request::Configure(Box::new(cfg.clone())))
            .await?;
        let change = |mode| Request::SetAppMode {
            app: app.into(),
            mode,
        };
        service.request(change(Some(Mode::English))).await?;
        cfg.full_width = true;
        service
            .request(Request::SavePreferences {
                config: Box::new(cfg),
                edited_apps: Default::default(),
            })
            .await?;
        let (config, _) = Config::load(&paths);
        assert!(config.full_width && config.apps[app].disable_learning);
        assert_eq!(config.apps[app].mode, Some(Mode::English));
        service.request(change(None)).await?;
        let config = service.view().config;
        assert_eq!(config.apps[app].mode, None);
        assert!(config.apps[app].disable_learning);
        let other = |mode| Request::SetAppMode {
            app: "other".into(),
            mode,
        };
        service.request(other(Some(Mode::Chinese))).await?;
        service.request(other(None)).await?;
        assert!(!service.view().config.apps.contains_key("other"));
        assert!(
            service
                .request(Request::SetAppMode {
                    app: "bad/path".into(),
                    mode: None
                })
                .await
                .is_err()
        );
        service
            .request(Request::Configure(Box::new(Config {
                privacy: true,
                ..Default::default()
            })))
            .await?;
        assert!(service.request(change(Some(Mode::English))).await.is_err());
        service.stop(writer)
    }

    #[tokio::test]
    async fn recent_apps_are_bounded_and_respect_learning_controls() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = paths::fixture(tmp.path());
        let (service, writer) = Service::start(paths.clone())?;
        async fn recent(service: &Service) -> Result<Vec<String>> {
            service.request(Request::RecentApps).await?.data()
        }
        for app in ["one", "two", "three", "four", "five", "three", "three"] {
            service.note_app(app);
        }
        assert_eq!(recent(&service).await?, ["three", "five", "four", "two"]);
        let mut cfg = (*service.view().config).clone();
        cfg.apps.entry("five".into()).or_default().disable_learning = true;
        service
            .request(Request::Configure(Box::new(cfg.clone())))
            .await?;
        service.note_app("five");
        assert_eq!(recent(&service).await?, ["three", "four", "two"]);
        cfg.privacy = true;
        service
            .request(Request::Configure(Box::new(cfg.clone())))
            .await?;
        service.note_app("private");
        assert!(recent(&service).await?.is_empty());
        cfg.privacy = false;
        cfg.learning = false;
        service.request(Request::Configure(Box::new(cfg))).await?;
        service.note_app("disabled");
        assert!(recent(&service).await?.is_empty());
        service.request(Request::Configure(Box::default())).await?;
        service.note_app("editor");
        service
            .request(Request::Clear {
                scope: Scope::Learning,
            })
            .await?;
        assert!(recent(&service).await?.is_empty());
        service.note_app("temporary");
        service.stop(writer)?;
        let (restarted, writer) = Service::start(paths)?;
        assert!(recent(&restarted).await?.is_empty());
        restarted.stop(writer)
    }

    #[tokio::test]
    async fn dictionary_list_tracks_installs_and_preferences() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = paths::fixture(tmp.path());
        let (service, writer) = Service::start(paths.clone())?;
        let name = "程序开发".to_owned();
        service
            .request(Request::InstallDomain {
                name: name.clone(),
                file: paths.resource_dir.join("dictionaries/developer.qd"),
            })
            .await?;
        let list = service.request(Request::List).await?;
        let active: Vec<(String, usize, bool)> = list.data()?;
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].0, name);
        assert!(active[0].1 > 0 && active[0].2);
        let mut cfg = (*service.view().config).clone();
        cfg.inactive_domains.push(name.clone());
        service.request(Request::Configure(Box::new(cfg))).await?;
        let inactive: Vec<(String, usize, bool)> = service.request(Request::List).await?.data()?;
        assert_eq!(inactive, [(name.clone(), active[0].1, false)]);
        service.request(Request::RemoveDomain { name }).await?;
        let removed: Vec<(String, usize, bool)> = service.request(Request::List).await?.data()?;
        assert!(removed.is_empty());
        service.stop(writer)
    }

    fn type_and_commit(service: &Service) {
        let snap = service.view();
        let mut s = Session::new(&snap);
        for c in "nihao".chars() {
            assert!(s.handle(Key::Char(c), 0, 10000, &snap).handled);
        }
        let action = s.handle(Key::Space, 0, 10000, &snap);
        assert_eq!(action.commit.as_deref(), Some("你好"));
        service.learn(action.learned, 10, snap.personal.generation);
    }

    #[tokio::test]
    async fn assembled_words_follow_learning_across_restart_forget_undo_and_clear() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = paths::fixture(tmp.path());
        let (service, writer) = Service::start(paths.clone())?;
        let word = "joined\t星芽\txing ya";
        let generation = service.view().personal.generation;
        service.learn(vec![word.into()], 10, generation);
        service.stop(writer)?;
        let (service, writer) = Service::start(paths.clone())?;
        let snap = service.view();
        assert_eq!(snap.personal.words.len(), 0);
        let mut s = Session::new(&snap);
        for c in "xingya".chars() {
            assert!(s.handle(Key::Char(c), 0, 11000, &snap).handled);
        }
        assert_eq!(s.candidates[0].text, "星芽");
        for undo in [false, true] {
            let view = service.view();
            s.handle(Key::Menu(None), 0, 11000, &view);
            if undo {
                s.handle(Key::End, 0, 11000, &view);
            }
            let key = if undo { Key::Enter } else { Key::Char('4') };
            let change = s.handle(key, 0, 11000, &view).edit.unwrap();
            service.edit(&change.change, generation)?.await??;
            assert!(s.edit_finished(&change, EditResult::Saved, &service.view(), 11));
            assert_eq!(s.candidates[0].text == "星芽", undo);
            assert_eq!(service.view().personal.stats.get(word).is_some(), undo);
        }
        assert_eq!(
            service.view().personal.stats[word],
            Stat { count: 1, last: 10 }
        );
        service
            .request(Request::Clear {
                scope: Scope::Learning,
            })
            .await?;
        s.update(&service.view());
        assert!(!s.composing());
        assert!(service.view().personal.stats.is_empty());
        service.stop(writer)?;
        let db = Database::open(&paths)?;
        assert!(db.personal(&Config::default())?.stats.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn candidate_edits_persist_and_forget_only_earlier_uses_of_one_word() -> Result<()> {
        use crate::{config::Scheme, engine::learning::RankChange};
        let tmp = tempfile::tempdir()?;
        let paths = paths::fixture(tmp.path());
        let (service, writer) = Service::start(paths.clone())?;
        let generation = service.view().personal.generation;
        let key = "你好\tni hao";
        let other = "你\tni";
        let pin = CandidateEdit::Rank(RankChange {
            scheme: Scheme::Full,
            input: "nihao".into(),
            key: key.into(),
            before: Preference::Normal,
            after: Preference::Pin(0),
        });
        service.learn(vec![key.into(), key.into(), other.into()], 10, generation);
        service.edit(&pin, generation)?.await??;
        assert!(service.edit(&pin, generation)?.await?.is_err());
        let id = preference_key("full", "nihao", key);
        assert_eq!(service.view().personal.prefs[&id], Preference::Pin(0));
        let forget = CandidateEdit::Forget(key.into());
        let reply = service.edit(&forget, generation)?;
        service.learn(vec![key.into()], 20, generation);
        reply.await??;
        let snap = service.view();
        assert_eq!(snap.personal.stats[key], Stat { count: 1, last: 20 });
        assert_eq!(snap.personal.stats[other], Stat { count: 1, last: 10 });
        assert_eq!(snap.personal.generation, generation);
        service.edit(&forget, generation)?.await??;
        assert!(service.view().personal.stats.get(key).is_none());
        service.stop(writer)?;
        let db = Database::open(&paths)?;
        let p = db.personal(&Config::default())?;
        assert_eq!(p.stats.len(), 1);
        assert_eq!(p.stats[other].count, 1);
        assert_eq!(p.prefs[&id], Preference::Pin(0));
        Ok(())
    }

    #[tokio::test]
    async fn stale_or_private_edits_do_not_touch_personal_data() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let (service, writer) = Service::start(paths::fixture(tmp.path()))?;
        let key = "你\tni";
        let generation = service.view().personal.generation;
        service.learn(vec![key.into()], 10, generation);
        let forget = CandidateEdit::Forget(key.into());
        assert!(service.edit(&forget, generation + 1)?.await?.is_err());
        let mut cfg = (*service.view().config).clone();
        cfg.privacy = true;
        service.request(Request::Configure(Box::new(cfg))).await?;
        assert!(service.edit(&forget, generation)?.await?.is_err());
        assert_eq!(service.view().personal.stats[key].count, 1);
        service.stop(writer)
    }

    #[tokio::test]
    async fn sqlite_lock_does_not_block_input_or_replay_cleared_learning() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = paths::fixture(tmp.path());
        let (service, writer) = Service::start(paths.clone())?;
        assert!(service.writable());
        let lock = rusqlite::Connection::open(paths.database())?;
        lock.execute_batch("BEGIN IMMEDIATE")?;
        let record = Request::Save(Record::Word(Word {
            id: String::new(),
            text: "银翎".into(),
            py: "yin ling".into(),
            weight: 88,
            note: String::new(),
        }));
        let request = tokio::spawn({
            let s = service.clone();
            let save = record.clone();
            async move { s.request(save).await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!request.is_finished());
        let start = Instant::now();
        for _ in 0..20 {
            type_and_commit(&service);
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        assert_eq!(service.view().personal.stats["你好\tni hao"].count, 20);
        assert!(request.await?.is_err());
        tokio::time::sleep(Duration::from_millis(150)).await;
        lock.execute_batch("ROLLBACK")?;
        service.request(record).await?;
        assert_eq!(service.view().personal.stats["你好\tni hao"].count, 20);
        service
            .request(Request::Clear {
                scope: Scope::Learning,
            })
            .await?;
        service.learn(vec!["stale".into()], 20, 0);
        assert!(service.view().personal.stats.is_empty());
        type_and_commit(&service);
        service.stop(writer)?;
        drop(lock);
        let db = Database::open(&paths)?;
        let p = db.personal(&Config::default())?;
        assert_eq!(p.generation, 1);
        assert_eq!(p.words.len(), 1);
        assert_eq!(p.stats.len(), 1);
        assert_eq!(p.stats["你好\tni hao"].count, 1);
        Ok(())
    }

    #[test]
    fn retry_keeps_committed_batch_separate_from_new_events() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = paths::fixture(tmp.path());
        let mut db = Database::open(&paths)?;
        let mut p = Pending::new(0);
        p.increments.insert("A".into(), Stat { count: 2, last: 1 });
        assert!(p.flush(None).is_err());
        let (batch, increments) = p.retry.as_ref().unwrap();
        db.flush(batch, 0, increments)?;
        p.increments.insert("A".into(), Stat { count: 1, last: 2 });
        p.flush(Some(&mut db))?;
        assert_eq!(
            db.personal(&Config::default())?.stats["A"],
            Stat { count: 3, last: 2 }
        );
        Ok(())
    }

    #[tokio::test]
    async fn opt_in_app_memory_does_not_include_private_sessions() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = paths::fixture(tmp.path());
        let file = paths.state_dir.join("app-modes.toml");
        let (service, writer) = Service::start(paths.clone())?;
        service.remember("editor", Mode::English);
        assert!(service.recalled("editor").is_none());
        let mut cfg = Config {
            remember: true,
            ..Default::default()
        };
        service
            .request(Request::Configure(Box::new(cfg.clone())))
            .await?;
        service.remember("editor", Mode::English);
        cfg.privacy = true;
        service.request(Request::Configure(Box::new(cfg))).await?;
        service.remember("private-app", Mode::Chinese);
        service.stop(writer)?;
        assert!(!fs::read_to_string(&file)?.contains("private-app"));
        let (service, writer) = Service::start(paths)?;
        assert_eq!(service.recalled("editor"), Some(Mode::English));
        service.request(Request::Configure(Box::default())).await?;
        assert!(service.recalled("editor").is_none());
        assert!(!file.exists());
        service.stop(writer)
    }

    #[test]
    fn invalid_resources_and_busy_writer_degrade_independently() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut paths = paths::fixture(tmp.path());
        let _guard = Database::open(&paths)?;
        let (basic, writer) = Service::start(paths.clone())?;
        assert!(!basic.writable());
        type_and_commit(&basic);
        assert!(basic.view().personal.stats.is_empty());
        basic.stop(writer)?;
        paths.resource_dir = tmp.path().join("missing");
        let (passthrough, writer) = Service::start(paths)?;
        let snap = passthrough.view();
        let mut s = Session::new(&snap);
        assert!(!s.handle(Key::Char('a'), 0, 0, &snap).handled);
        passthrough.stop(writer)
    }
}
