//! The menu borrows the native candidate popup. It never changes the edit
//! buffer until a character is chosen or a preference has been saved.
use super::{Action, CandidateEdit, Conversion, Key, RankChange, Session, Snapshot};
use crate::engine::{
    learning::{JOINED, Preference, preference_key},
    pinyin::is_han,
};

#[derive(Clone, Copy)]
enum Item {
    Pin,
    Unpin,
    Demote,
    Reset,
    Hide,
    Forget,
    First(char),
    Last(char),
    Revise,
    Literal,
    Convert,
    Undo,
}

impl Item {
    fn label(self) -> String {
        match self {
            Self::Pin => tr!("Pin").into(),
            Self::Unpin => tr!("Unpin").into(),
            Self::Demote => tr!("Move down").into(),
            Self::Reset => tr!("Restore ranking").into(),
            Self::Hide => tr!("Hide").into(),
            Self::Forget => tr!("Forget usage").into(),
            Self::First(c) => tf!("First character · {}", c),
            Self::Last(c) => tf!("Last character · {}", c),
            Self::Revise => tr!("Edit word · Shift+←").into(),
            Self::Literal => tr!("Type as plain text").into(),
            Self::Convert => tr!("Resume conversion").into(),
            Self::Undo => tr!("Undo last change").into(),
        }
    }
}

pub struct CandidateMenu {
    target: usize,
    items: Vec<Item>,
    pub cursor: usize,
}

impl CandidateMenu {
    pub fn labels(&self) -> impl Iterator<Item = String> + '_ {
        self.items.iter().map(|i| i.label())
    }

    pub fn title(&self, session: &Session) -> String {
        let hint = tr!("Esc to go back");
        match session.candidates.get(self.target) {
            Some(c) => format!("{}  ·  {hint}", c.text),
            None => hint.into(),
        }
    }
}

impl Session {
    fn can_edit(&self) -> bool {
        self.personal_writable() && !self.saving
    }

    fn rank_change(&self, target: usize, after: Preference) -> Option<RankChange> {
        let choice = self.candidates.get(target)?;
        // A mixed path can have learning keys for just its Chinese segments.
        // Never store a literal identifier as part of a ranking preference.
        if !self.can_edit() || !choice.text.chars().all(is_han) {
            return None;
        }
        let key = choice.preference_key()?.into_owned();
        let scheme = self.config().scheme;
        let input = &self.input[..choice.end];
        let id = preference_key(scheme.name(), input, &key);
        let before = self
            .snapshot
            .personal
            .prefs
            .get(&id)
            .copied()
            .unwrap_or_default();
        Some(RankChange {
            scheme,
            input: input.into(),
            key,
            before,
            after,
        })
    }

    fn open_menu(&mut self, index: Option<usize>) -> Action {
        let target = match index {
            Some(i) if i < self.page_size() => self.page() * self.page_size() + i,
            Some(_) => return Action::default(),
            None => self.highlight,
        };
        let choice = self.candidates.get(target);
        if index.is_some() && choice.is_none() {
            return Action::default();
        }
        let mut items = vec![];
        if let Some(change) = self.rank_change(target, Preference::Normal) {
            items.push(if matches!(change.before, Preference::Pin(_)) {
                Item::Unpin
            } else {
                Item::Pin
            });
            items.push(if change.before == Preference::Demote {
                Item::Reset
            } else {
                Item::Demote
            });
            items.push(Item::Hide);
            let stats = &self.snapshot.personal.stats;
            if choice.is_some_and(|c| c.keys.len() == 1)
                && stats.get(&stats.usage_key(&change.key)).is_some()
            {
                items.push(Item::Forget);
            }
        }
        if let Some(c) = choice
            && c.text.chars().all(is_han)
        {
            let mut chars = c.text.chars();
            if let (Some(first), Some(last)) = (chars.next(), chars.next_back()) {
                items.push(Item::First(first));
                items.push(Item::Last(last));
            }
        }
        if self.can_revise(target) {
            items.push(Item::Revise);
        }
        if self.locked.is_empty() && !self.input.is_empty() {
            match self.conversion {
                Conversion::Pinyin => items.push(Item::Literal),
                Conversion::Literal => items.push(Item::Convert),
                Conversion::Technical => {}
            }
        }
        if self.can_edit() && self.undo.is_some() {
            items.push(Item::Undo);
        }
        if items.is_empty() {
            return Action::default();
        }
        self.menu = Some(CandidateMenu {
            target,
            items,
            cursor: 0,
        });
        Action::consumed()
    }

    pub(super) fn menu_key(&mut self, key: Key, mods: u8, now: u64) -> Option<Action> {
        if let Key::Menu(index) = key {
            if self.saving || self.menu.take().is_some() {
                return Some(Action::consumed());
            }
            return Some(self.open_menu(index));
        }
        let menu = self.menu.as_mut()?;
        if mods & !1 != 0 {
            return Some(Action::default());
        }
        let last = menu.items.len() - 1;
        let selection = match key {
            Key::Escape => {
                self.menu = None;
                return Some(Action::consumed());
            }
            Key::Up | Key::Left => {
                menu.cursor = menu.cursor.saturating_sub(1);
                None
            }
            Key::Down | Key::Right => {
                menu.cursor = (menu.cursor + 1).min(last);
                None
            }
            Key::Home | Key::PageUp | Key::PanelPageUp => {
                menu.cursor = 0;
                None
            }
            Key::End | Key::PageDown | Key::PanelPageDown => {
                menu.cursor = last;
                None
            }
            Key::Enter | Key::Space => Some(menu.cursor),
            Key::Click(i) => Some(i),
            Key::Char(c @ '1'..='9') => Some((c as u8 - b'1') as usize),
            _ => {
                // Resume composition with the same keystroke.
                self.menu = None;
                return None;
            }
        };
        let Some(&item) = selection.and_then(|i| menu.items.get(i)) else {
            return Some(Action::consumed());
        };
        let target = menu.target;
        self.menu = None;
        Some(self.activate(item, target, now))
    }

    fn activate(&mut self, item: Item, target: usize, now: u64) -> Action {
        if matches!(item, Item::Revise) {
            self.start_revision(target, now);
            return Action::consumed();
        }
        if matches!(item, Item::Literal | Item::Convert) {
            self.conversion = if matches!(item, Item::Literal) {
                Conversion::Literal
            } else {
                Conversion::Pinyin
            };
            self.decoder.reset();
            self.refresh(now);
            return Action::consumed();
        }
        if let Item::First(c) | Item::Last(c) = item {
            let mut choice = self.candidates[target].clone();
            choice.text = c.to_string();
            choice.keys.clear();
            return self.confirm_choice(choice, "", now);
        }
        if !self.can_edit() {
            return Action::consumed();
        }
        let edit = if matches!(item, Item::Undo) {
            let Some(change) = self.undo.as_deref() else {
                return Action::consumed();
            };
            change.clone()
        } else {
            let after = match item {
                Item::Pin => Preference::Pin(0),
                Item::Demote => Preference::Demote,
                Item::Hide => Preference::Hide,
                _ => Preference::Normal,
            };
            let Some(change) = self.rank_change(target, after) else {
                return Action::consumed();
            };
            if matches!(item, Item::Forget) {
                CandidateEdit::Forget(self.snapshot.personal.stats.usage_key(&change.key))
            } else {
                CandidateEdit::Rank(change)
            }
        };
        self.version = self.version.wrapping_add(1);
        self.saving = true;
        self.hint = Some(tr!("Saving…"));
        Action {
            edit: Some(Box::new(edit)),
            ..Action::consumed()
        }
    }

    // A delayed reply cannot reorder a new composition, revive a closed
    // menu or put personal information into another field.
    pub fn edit_finished(
        &mut self,
        version: u64,
        edit: CandidateEdit,
        saved: bool,
        snapshot: &Snapshot,
        now: u64,
    ) -> bool {
        if self.version != version || !self.saving {
            return false;
        }
        self.update(snapshot);
        if self.version != version {
            return true;
        }
        self.saving = false;
        if !saved {
            self.hint = Some(tr!("Could not save the change"));
            return true;
        }
        let undo = match edit {
            CandidateEdit::Rank(mut change)
                if !matches!(
                    self.undo.as_deref(), Some(CandidateEdit::Rank(previous)) if previous == &change
                ) =>
            {
                std::mem::swap(&mut change.before, &mut change.after);
                Some(Box::new(CandidateEdit::Rank(change)))
            }
            CandidateEdit::Forget(key) => {
                self.recent = Default::default();
                self.snapshot
                    .personal
                    .stats
                    .get(&key)
                    .filter(|_| key.starts_with(JOINED))
                    .map(|stat| Box::new(CandidateEdit::RestoreWord(key, *stat)))
            }
            _ => None,
        };
        // Preserve all deferred configuration and dictionary changes.
        let personal = std::sync::Arc::make_mut(&mut self.snapshot.personal);
        personal.prefs = snapshot.personal.prefs.clone();
        personal.stats = snapshot.personal.stats.clone();
        self.decoder.reset();
        self.refresh(now);
        self.undo = undo;
        self.hint = self
            .undo
            .as_ref()
            .map(|_| tr!("Undo in the Shift+F10 menu"));
        true
    }
}
