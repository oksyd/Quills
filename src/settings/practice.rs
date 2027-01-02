//! A local practice session uses the live configuration without recording selections.
use super::{Page, State, Ui};
use crate::{
    config::{Config, Mode},
    engine::{
        Snapshot,
        session::{Key, Session},
    },
    paths::AppPaths,
    service,
    storage::database::Database,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::{rc::Rc, sync::Arc, time::SystemTime};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Default)]
pub(super) struct Practice {
    current: Option<(Snapshot, Session)>,
    loading: Option<slint::JoinHandle<()>>,
    queued: Vec<(Key, u8, u64)>,
    stale: bool,
}

fn snapshot(paths: &AppPaths, config: Config) -> anyhow::Result<(Snapshot, bool)> {
    let resources = service::load_resources(paths, &config)?;
    let mut snap = Snapshot::new(config, Some(resources));
    let personal = Database::practice(paths, &snap.config);
    let available = personal.is_ok();
    if let Ok(data) = personal {
        snap.personal = Arc::new(data);
    }
    Ok((snap, available))
}

pub(super) fn install(s: &State, ui: Rc<Ui>) {
    s.on_inline_text(|text| crate::i18n::inline_text(&text).into());
    let prepare = ui.clone();
    s.on_prepare_practice(move |changed| {
        let Some(window) = prepare.window.upgrade() else {
            return;
        };
        let state = window.global::<State>();
        if changed || state.get_practice_limited() {
            prepare.practice.borrow_mut().stale = true;
        }
        if state.get_active() && Page::from(state.get_page()) == Page::General {
            prepare.prepare_practice();
        }
    });
    let controller = ui.clone();
    s.on_press(move |event, mods, released| {
        if let Some(c) = event.chars().next() {
            controller.input(practice_key(c, mods as u8, released), mods as u8);
        }
    });
    s.on_choose(move |n| ui.input(Key::Click(n as usize), 0));
}

fn practice_key(c: char, mods: u8, released: bool) -> Key {
    use slint::platform::Key as K;
    if (c == char::from(K::F10) && mods == 1) || (c == char::from(K::Menu) && mods == 0) {
        return Key::Menu(None);
    }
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

impl Ui {
    // Build indexes off the UI thread. Returning from a dictionary editor
    // refreshes the next spelling, never the candidates already on screen.
    fn prepare_practice(self: &Rc<Self>) {
        let mut practice = self.practice.borrow_mut();
        if practice.loading.is_some() {
            return;
        }
        let draft = self.draft.borrow();
        if let Some((snap, session)) = &practice.current
            && (session.composing()
                || (!practice.stale
                    && !draft.requires_resource_reload(&snap.config)
                    && draft.privacy == snap.config.privacy))
        {
            return;
        }
        practice.stale = false;
        let paths = self.paths.clone();
        let config = draft.clone();
        let load = self.rt.spawn_blocking(move || snapshot(&paths, config));
        let weak = Rc::downgrade(self);
        practice.loading = Some(
            slint::spawn_local(async move {
                let result = load.await;
                let Some(ui) = weak.upgrade() else { return };
                let Some(w) = ui.window.upgrade() else { return };
                let s = w.global::<State>();
                let mut practice = ui.practice.borrow_mut();
                practice.loading = None;
                let Ok(Ok((mut snap, available))) = result else {
                    practice.queued.clear();
                    practice.current = None;
                    s.set_notice(tr!("Dictionary missing. Reinstall Quills.").into());
                    return;
                };
                s.set_practice_limited(!available);
                let mut session = if let Some((old, session)) = practice.current.take() {
                    snap.revision = old.revision.wrapping_add(1);
                    session
                } else {
                    Session::new(&snap)
                };
                session.read_only = true;
                session.update(&snap);
                practice.current = Some((snap, session));
                let queued = std::mem::take(&mut practice.queued);
                drop(practice);
                for (key, mods, time) in queued {
                    ui.input_at(key, mods, time);
                }
            })
            .expect("practice runs on the UI thread"),
        );
    }

    fn input(self: &Rc<Self>, key: Key, mods: u8) {
        let time = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        self.input_at(key, mods, time.as_millis() as u64);
    }

    fn input_at(self: &Rc<Self>, key: Key, mods: u8, time: u64) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        let s = w.global::<State>();
        self.prepare_practice();
        let mut practice = self.practice.borrow_mut();
        if practice.loading.is_some() {
            practice.queued.push((key, mods, time));
            return;
        }
        let Some((snap, session)) = &mut practice.current else {
            return;
        };
        let draft = self.draft.borrow();
        if !session.composing() && snap.config.as_ref() != &*draft {
            snap.config = Arc::new(draft.clone());
            snap.revision = snap.revision.wrapping_add(1);
        }
        drop(draft);
        let result = session.handle(key, mods, time, snap);
        s.set_practice_english(session.mode == Mode::English);
        let mut output = s.get_practice().to_string();
        if let Some(text) = result.commit {
            output.push_str(&text);
        } else if !result.handled && mods & !1 == 0 {
            match key {
                Key::Char(c) if c.is_ascii_graphic() => output.push(c),
                Key::Space => output.push(' '),
                Key::Backspace => {
                    if let Some((i, _)) = output.grapheme_indices(true).next_back() {
                        output.truncate(i);
                    }
                }
                _ => {}
            }
        }
        s.set_practice(output.into());
        let preedit = session.display_preedit();
        // Measure the prefix in the actual display font. A cursor
        // glyph would change the layout and leak into the accessible value.
        s.set_preedit_prefix(preedit_prefix(&preedit.text, preedit.cursor).into());
        s.set_underline_start(preedit_prefix(&preedit.text, preedit.underline.start).into());
        s.set_underline_end(preedit_prefix(&preedit.text, preedit.underline.end).into());
        s.set_composed(preedit.text.into());
        s.set_practice_actions(session.menu.is_some());
        if let Some(menu) = &session.menu {
            let actions: Vec<SharedString> = menu.labels().map(Into::into).collect();
            s.set_choices(ModelRc::new(VecModel::from(actions)));
            s.set_chosen(menu.cursor as i32);
            s.set_practice_page(SharedString::default());
            s.set_practice_hint(menu.title(session).into());
            return;
        }
        s.set_practice_hint(session.practice_hint().unwrap_or_default().into());
        let n = session.page_size();
        let pages = session.candidates.len().div_ceil(n);
        if pages > 1 {
            s.set_practice_page(format!("{} / {pages}", session.page() + 1).into());
            let pair = session.config().effective_page_keys().pair();
            s.set_practice_keys(
                pair.map(|(prev, next)| format!("{prev}  {next}").into())
                    .unwrap_or_default(),
            );
        } else {
            s.set_practice_page(SharedString::default());
        }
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

    pub(super) fn clear_practice(&self, s: &State) {
        if let Some(task) = self.practice.take().loading {
            task.abort();
        }
        s.set_practice_english(s.get_english());
        s.set_practice_limited(false);
        s.set_practice("".into());
        s.set_preedit_prefix("".into());
        s.set_underline_start("".into());
        s.set_underline_end("".into());
        s.set_practice_hint("".into());
        s.set_practice_actions(false);
        s.set_composed("".into());
        s.set_practice_page(SharedString::default());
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        paths,
        storage::{Phrase, Record, Request, Word},
    };

    #[test]
    fn practice_reads_saved_choices_without_taking_the_writer_lock() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = paths::fixture(tmp.path());
        let mut config = Config::default();
        assert_eq!(Database::practice(&paths, &config)?.words.len(), 0);
        assert!(!paths.database().exists());
        let mut db = Database::open(&paths)?;
        for record in [
            Record::Word(Word {
                id: String::new(),
                text: "银翎笔".into(),
                py: "yin ling bi".into(),
                weight: 100,
                note: String::new(),
            }),
            Record::Phrase(Phrase {
                id: String::new(),
                code: "qdemo".into(),
                text: "Quills demo".into(),
                rank: 1,
            }),
        ] {
            db.execute(Request::Save(record), &config)?;
        }
        let domains = paths.data_dir.join("dictionaries");
        std::fs::create_dir_all(&domains)?;
        std::fs::copy(
            paths.resource_dir.join("dictionaries/developer.qd"),
            domains.join("extra.qd"),
        )?;
        let (snap, available) = snapshot(&paths, config.clone())?;
        assert!(available);
        assert_eq!(snap.resources.as_ref().unwrap().domains[0].0, "extra");
        assert_eq!(snap.personal.words.len(), 1);
        let mut session = Session::new(&snap);
        session.read_only = true;
        for c in "qdemo".chars() {
            session.handle(Key::Char(c), 0, 10_000, &snap);
        }
        let result = session.handle(Key::Space, 0, 10_000, &snap);
        assert_eq!(result.commit.as_deref(), Some("Quills demo"));
        assert!(result.learned.is_empty());
        assert_eq!(
            db.conn
                .query_row("SELECT count(*) FROM word_stats", [], |row| row
                    .get::<_, u64>(0))?,
            0
        );
        config.privacy = true;
        let data = Database::practice(&paths, &config)?;
        assert_eq!(data.words.len(), 0);
        assert!(data.phrases.is_empty());
        Ok(())
    }

    #[test]
    fn cursor_tracks_characters_after_a_partial_selection() {
        assert_eq!(preedit_prefix("yin'ling", 0), "");
        assert_eq!(preedit_prefix("我写ti'an", 4), "我写ti");
        assert_eq!(preedit_prefix("我写ti'an", 7), "我写ti'an");
        assert_eq!(preedit_prefix("", 0), "");
    }
}
