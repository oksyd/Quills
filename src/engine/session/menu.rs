//! The menu borrows the native candidate popup. It never changes the edit
//! buffer until a character is chosen or a preference has been saved.
use super::{Action, CandidateEdit, Conversion, Key, RankChange, Session, Snapshot};
use crate::engine::{
    learning::{JOINED, Preference, preference_key},
    pinyin::is_han,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use unicode_segmentation::UnicodeSegmentation;

// A requested undo belongs to the write, even if the user immediately
// starts a new spelling. Only the original composition may refresh its UI.
#[derive(Debug)]
pub struct PendingEdit {
    pub change: CandidateEdit,
    inverse: Option<CandidateEdit>,
    undo_requested: AtomicBool,
}

impl PendingEdit {
    pub fn requested_undo(&self) -> Option<&CandidateEdit> {
        self.inverse
            .as_ref()
            .filter(|_| self.undo_requested.load(Ordering::Relaxed))
    }
}

#[derive(PartialEq)]
pub enum EditResult {
    Saved,
    Undone,
    Failed,
    UndoFailed,
}

#[derive(Clone)]
enum Item {
    AddWord { text: String, py: String },
    Preview,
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
    Unlock,
}

impl Item {
    fn label(&self) -> String {
        match self {
            Self::AddWord { text, py } => tf!("Add “{}” · {}", text, py),
            Self::Preview => tr!("Preview full text").into(),
            Self::Pin => tr!("Pin").into(),
            Self::Unpin => tr!("Unpin").into(),
            Self::Demote => tr!("Move down").into(),
            Self::Reset => tr!("Restore ranking").into(),
            Self::Hide => tr!("Hide").into(),
            Self::Forget => tr!("Forget usage").into(),
            Self::First(c) => tf!("First character · {}", c),
            Self::Last(c) => tf!("Last character · {}", c),
            Self::Revise => tr!("Edit word · Shift+←").into(),
            Self::Literal => tr!("Plain text · Shift+Enter").into(),
            Self::Convert => tr!("Resume conversion · Shift+Enter").into(),
            Self::Undo => tr!("Undo last change").into(),
            Self::Unlock => tr!("Undo selection · Shift+Esc").into(),
        }
    }
}

pub struct CandidateMenu {
    target: usize,
    items: Vec<Item>,
    pub cursor: usize,
    preview: Option<Preview>,
}

struct Preview {
    pages: Vec<String>,
    page: usize,
}

impl Preview {
    // A single bounded row works in horizontal panels and on narrow screens.
    // Keep combining marks and joined emoji attached to their base character.
    fn new(label: &str) -> Self {
        let mut pages = vec![];
        let mut start = 0;
        let mut width = 0;
        for (i, cluster) in label.grapheme_indices(true) {
            let cells = if cluster.is_ascii() { 1 } else { 2 };
            if width + cells > 40 {
                pages.push(label[start..i].into());
                width = 0;
                start = i;
            }
            width += cells;
        }
        pages.push(label[start..].into());
        Self { pages, page: 0 }
    }
}

impl CandidateMenu {
    pub fn labels(&self) -> impl Iterator<Item = String> + '_ {
        let preview = self.preview.as_ref().map(|p| p.pages[p.page].clone());
        preview.into_iter().chain(
            self.items
                .iter()
                .filter(|_| self.preview.is_none())
                .map(|i| i.label()),
        )
    }

    pub fn title(&self, session: &Session) -> String {
        if let Some(p) = &self.preview {
            return tf!(
                "Full text {} / {} · ← → to browse · Space to insert · Esc back",
                p.page + 1,
                p.pages.len()
            );
        }
        let hint = tr!("Esc to go back");
        let Some(choice) = session.candidates.get(self.target) else {
            return hint.into();
        };
        let label = crate::i18n::excerpt(&choice.text, 20);
        if let Some(py) = choice.corrected_reading() {
            return format!("{label} · {py}  ·  {hint}");
        }
        format!("{label}  ·  {hint}")
    }
}

impl Session {
    pub fn candidate_hint(&self) -> Option<String> {
        if let Some(hint) = self.hint {
            return Some(hint.into());
        }
        let choice = self.candidates.get(self.highlight)?;
        if choice.needs_preview() {
            return Some(tr!("Full text · Shift+F10").into());
        }
        if !self.config().annotations
            && let Some(py) = choice.corrected_reading()
        {
            return Some(tf!("Correction · {}", py));
        }
        None
    }

    pub fn practice_hint(&self) -> Option<String> {
        self.candidate_hint()
            .or_else(|| self.practice_shortcut().map(str::to_owned))
    }

    fn practice_shortcut(&self) -> Option<&'static str> {
        if !self.locked.is_empty() {
            Some(tr!("Undo selection · Shift+Esc"))
        } else if self.page() > 0 {
            None
        } else if self.can_revise(self.highlight) {
            Some(tr!("Edit word · Shift+←"))
        } else if self.input.len() >= 3
            && self.conversion == Conversion::Pinyin
            && self
                .candidates
                .first()
                .is_none_or(|c| c.kind != super::Kind::Exact || c.end < self.input.len())
        {
            Some(tr!("Plain text · Shift+Enter"))
        } else {
            None
        }
    }

    fn can_edit(&self) -> bool {
        self.personal_writable() && self.saving.is_none()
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
        if choice.is_some_and(|c| c.needs_preview()) {
            items.push(Item::Preview);
        }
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
        if self.can_edit()
            && let Some((text, py)) = self.combined_word(target)
        {
            items.push(Item::AddWord { text, py });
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
        let undo = self.can_edit() && self.undo.is_some();
        // Reserve a number for undo. Plain text is always available with
        // Shift+Enter, even when all nine number keys are already in use.
        let reserved = usize::from(undo || !self.locked.is_empty());
        if !self.input.is_empty() && items.len() + reserved < 9 {
            match self.conversion {
                Conversion::Pinyin => items.push(Item::Literal),
                Conversion::Literal => items.push(Item::Convert),
                Conversion::Technical if choice.is_some() => items.push(Item::Literal),
                Conversion::Technical => {}
            }
        }
        let mut cursor = 0;
        if undo {
            // Keep the numbered commands stable. A right click still targets
            // the clicked word, while the keyboard offers an immediate undo.
            if index.is_none() && self.hint.is_some() {
                cursor = items.len();
            }
            items.push(Item::Undo);
        } else if !self.locked.is_empty() {
            items.push(Item::Unlock);
        }
        if items.is_empty() {
            return Action::default();
        }
        self.menu = Some(CandidateMenu {
            target,
            items,
            cursor,
            preview: None,
        });
        Action::consumed()
    }

    pub(super) fn menu_key(&mut self, key: Key, mods: u8, now: u64) -> Option<Action> {
        if key == Key::Escape && mods == 1 && self.menu.is_none() {
            if let Some(edit) = &self.saving {
                edit.undo_requested.store(true, Ordering::Relaxed);
                return Some(Action::consumed());
            }
            return Some(if self.can_edit() && self.undo.is_some() {
                self.activate(Item::Undo, self.highlight, now)
            } else {
                self.unlock_last(now)
            });
        }
        if let Key::Menu(index) = key {
            if self.saving.is_some() || self.menu.take().is_some() {
                return Some(Action::consumed());
            }
            return Some(self.open_menu(index));
        }
        let menu = self.menu.as_mut()?;
        if mods & !1 != 0 {
            return Some(Action::default());
        }
        if let Some(preview) = &mut menu.preview {
            let last = preview.pages.len() - 1;
            match key {
                Key::Left | Key::Up | Key::PageUp | Key::PanelPageUp => {
                    preview.page = preview.page.saturating_sub(1)
                }
                Key::Right | Key::Down | Key::PageDown | Key::PanelPageDown => {
                    preview.page = (preview.page + 1).min(last)
                }
                Key::Home => preview.page = 0,
                Key::End => preview.page = last,
                Key::Enter | Key::Space | Key::Click(0) | Key::Char('1') => {
                    let target = menu.target;
                    self.menu = None;
                    return Some(self.confirm(target, "", now, true));
                }
                Key::Escape => self.menu = None,
                Key::Char('2'..='9') | Key::Click(_) => {}
                _ => {
                    self.menu = None;
                    return None;
                }
            }
            return Some(Action::consumed());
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
        let Some(item) = selection.and_then(|i| menu.items.get(i)).cloned() else {
            return Some(Action::consumed());
        };
        let target = menu.target;
        if matches!(item, Item::Preview) {
            menu.preview = Some(Preview::new(&self.candidates[target].label(false)));
            menu.cursor = 0;
            return Some(Action::consumed());
        }
        self.menu = None;
        Some(self.activate(item, target, now))
    }

    fn activate(&mut self, item: Item, target: usize, now: u64) -> Action {
        if matches!(item, Item::Unlock) {
            return self.unlock_last(now);
        }
        if matches!(item, Item::Revise) {
            self.start_revision(target, now);
            return Action::consumed();
        }
        if matches!(item, Item::Literal | Item::Convert) {
            return self.toggle_literal(now);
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
        let edit = if let Item::AddWord { ref text, ref py } = item {
            CandidateEdit::AddWord {
                text: text.clone(),
                py: py.clone(),
            }
        } else if matches!(item, Item::Undo) {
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
        let inverse = match &edit {
            CandidateEdit::Rank(change) if !matches!(item, Item::Undo) => {
                let mut inverse = change.clone();
                std::mem::swap(&mut inverse.before, &mut inverse.after);
                Some(CandidateEdit::Rank(inverse))
            }
            CandidateEdit::Forget(key) if key.starts_with(JOINED) => self
                .snapshot
                .personal
                .stats
                .get(key)
                .map(|stat| CandidateEdit::RestoreWord(key.clone(), *stat)),
            _ => None,
        };
        let pending = Arc::new(PendingEdit {
            change: edit,
            inverse,
            undo_requested: AtomicBool::new(false),
        });
        self.saving = Some(pending.clone());
        self.hint = Some(tr!("Saving…"));
        Action {
            edit: Some(pending),
            ..Action::consumed()
        }
    }

    // A delayed reply cannot reorder a new composition, revive a closed
    // menu or put personal information into another field.
    pub fn edit_finished(
        &mut self,
        edit: &Arc<PendingEdit>,
        result: EditResult,
        snapshot: &Snapshot,
        now: u64,
    ) -> bool {
        if self
            .saving
            .as_ref()
            .is_none_or(|current| !Arc::ptr_eq(current, edit))
        {
            return false;
        }
        self.update(snapshot);
        if self.saving.take().is_none() {
            return true;
        }
        if result == EditResult::Failed {
            self.hint = Some(tr!("Could not save the change"));
            return true;
        }
        if matches!(edit.change, CandidateEdit::AddWord { .. }) {
            // Keep the final syllable and its candidate numbers stable.
            Arc::make_mut(&mut self.snapshot.personal).words = snapshot.personal.words.clone();
            self.decoder.reset();
            self.hint = Some(tr!("Added to My words"));
            return true;
        }
        if matches!(edit.change, CandidateEdit::Forget(_)) {
            self.recent = Default::default();
        }
        // Preserve all deferred configuration and dictionary changes.
        let personal = Arc::make_mut(&mut self.snapshot.personal);
        personal.prefs = snapshot.personal.prefs.clone();
        personal.stats = snapshot.personal.stats.clone();
        self.decoder.reset();
        self.refresh(now);
        if result != EditResult::Undone {
            self.undo = edit.inverse.clone().map(Box::new);
        }
        self.hint = if result == EditResult::UndoFailed {
            Some(tr!("Could not save the change"))
        } else {
            self.undo.as_ref().map(|_| tr!("Saved · Shift+Esc to undo"))
        };
        true
    }
}
