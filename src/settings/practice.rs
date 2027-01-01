//! A local practice session uses the live configuration without recording selections.
use super::{State, Ui};
use crate::{
    config::Mode,
    engine::{
        Resources, Snapshot,
        session::{Key, Session},
    },
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::rc::Rc;

pub(super) fn install(s: &State, ui: Rc<Ui>) {
    let controller = ui.clone();
    s.on_press(move |event, mods, released| {
        if let Some(c) = event.chars().next() {
            controller.input(practice_key(c, released), mods as u8);
        }
    });
    s.on_choose(move |n| ui.input(Key::Click(n as usize), 0));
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
            session.read_only = true;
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
        self.practice.replace(None);
        s.set_practice_english(s.get_english());
        s.set_practice("".into());
        s.set_preedit_prefix("".into());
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
    use super::preedit_prefix;

    #[test]
    fn cursor_tracks_characters_after_a_partial_selection() {
        assert_eq!(preedit_prefix("yin'ling", 0), "");
        assert_eq!(preedit_prefix("我写ti'an", 4), "我写ti");
        assert_eq!(preedit_prefix("我写ti'an", 7), "我写ti'an");
        assert_eq!(preedit_prefix("", 0), "");
    }
}
