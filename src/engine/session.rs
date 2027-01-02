mod adaptation;
mod menu;
mod preedit;
mod revision;
mod typing;
use typing::{NumberRun, PageMark, Quotes};

use super::{
    Snapshot,
    decoder::{Candidate, Kind},
    learning::{CandidateEdit, RankChange},
    technical,
};
use crate::config::{self, Mode, ShortcutKey};
pub use menu::{CandidateMenu, EditResult, PendingEdit};
pub use preedit::Preedit;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Key {
    Char(char),
    Space,
    Enter,
    Escape,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    PanelPageUp,
    PanelPageDown,
    Home,
    End,
    ShiftDown,
    ShiftUp,
    CapsLock,
    Other,
    Click(usize),
    Menu(Option<usize>),
}

#[derive(Debug, Default)]
pub struct Action {
    pub handled: bool,
    pub commit: Option<String>,
    pub learned: Vec<String>,
    pub mode_changed: bool,
    pub edit: Option<Arc<PendingEdit>>,
}

impl Action {
    fn consumed() -> Self {
        Self {
            handled: true,
            ..Self::default()
        }
    }
    fn submit(text: String) -> Self {
        Self {
            commit: Some(text),
            ..Self::consumed()
        }
    }
}

struct Locked {
    original: String,
    choice: Candidate,
    // An explicitly moved caret belongs to the spelling, not the candidate.
    caret: Option<usize>,
}

#[derive(PartialEq, Eq)]
enum Conversion {
    Pinyin,
    Technical,
    Literal,
}

pub struct Session {
    snapshot: Snapshot,
    decoder: technical::Composer,
    pub mode: Mode,
    pub app: Option<String>,
    remembered: Option<Mode>,
    pub private_field: bool,
    direct_field: bool,
    focused: bool,
    shift: Option<u64>,
    number: NumberRun,
    page_mark: Option<PageMark>,
    after_han: bool,
    after_version: bool,
    quotes: Quotes,
    context: String,
    recent: adaptation::Recent,
    locked: Vec<Locked>,
    input: String,
    conversion: Conversion,
    // A change to private mode protects the entire unfinished composition,
    // even if the user turns it off again before committing.
    private_composition: bool,
    cursor: usize,
    pub candidates: Vec<Candidate>,
    pub highlight: usize,
    pub menu: Option<CandidateMenu>,
    revision: Option<revision::Revision>,
    undo: Option<Box<CandidateEdit>>,
    saving: Option<Arc<PendingEdit>>,
    pub hint: Option<&'static str>,
    pub read_only: bool,
    pub manual_privacy: bool,
    pub traditional: bool,
    pub punctuation: bool,
    pub full_width: bool,
    pub no_learning: bool,
    pub learning_paused: bool,
    paused_composition: bool,
    pub version: u64,
}

impl Session {
    pub fn new(snapshot: &Snapshot) -> Self {
        let c = &snapshot.config;
        Self {
            snapshot: snapshot.clone(),
            decoder: technical::Composer::default(),
            mode: c.mode,
            app: None,
            remembered: None,
            private_field: false,
            direct_field: false,
            focused: true,
            shift: None,
            number: NumberRun::default(),
            page_mark: None,
            after_han: false,
            after_version: false,
            quotes: Quotes::default(),
            context: String::new(),
            recent: Default::default(),
            locked: vec![],
            input: String::new(),
            conversion: Conversion::Pinyin,
            private_composition: false,
            cursor: 0,
            candidates: vec![],
            highlight: 0,
            menu: None,
            revision: None,
            undo: None,
            saving: None,
            hint: None,
            read_only: false,
            manual_privacy: false,
            traditional: c.traditional,
            punctuation: c.chinese_punctuation,
            full_width: c.full_width,
            no_learning: false,
            learning_paused: false,
            paused_composition: false,
            version: 0,
        }
    }

    pub fn focus(&mut self, app: Option<String>, remembered: Option<Mode>, snapshot: &Snapshot) {
        self.reset();
        self.focused = true;
        self.snapshot = snapshot.clone();
        self.mode = snapshot.config.mode;
        self.traditional = snapshot.config.traditional;
        self.punctuation = snapshot.config.chinese_punctuation;
        self.full_width = snapshot.config.full_width;
        self.identify(app, remembered);
    }

    /// The host may attach the application ID to an already focused context.
    /// Don't drop its first keystrokes while the host negotiates capabilities.
    pub fn identify(&mut self, app: Option<String>, remembered: Option<Mode>) {
        if self.app != app {
            self.learning_paused = false;
            self.recent = Default::default();
            self.set_context("");
        }
        self.app = app;
        let cfg = &self.snapshot.config;
        self.remembered = remembered.filter(|_| self.app.is_some() && cfg.remember);
        let rule = cfg.app_rule(self.app.as_deref(), self.remembered);
        self.mode = rule.mode.unwrap_or(self.mode);
        self.no_learning = rule.disable_learning;
        if self.mode != Mode::Chinese {
            self.reset();
        }
    }
    pub fn blur(&mut self) {
        self.reset();
        self.focused = false;
        self.app = None;
        self.learning_paused = false;
        self.remembered = None;
    }

    pub fn reset(&mut self) {
        self.quotes = Quotes::default();
        self.reset_input();
    }

    fn reset_input(&mut self) {
        self.cancel();
        self.shift = None;
        self.number = NumberRun::default();
        self.quotes.last = None;
        self.after_han = false;
        self.context.clear();
        self.recent = Default::default();
    }

    fn cancel(&mut self) {
        self.invalidate_choices();
        self.revision = None;
        self.page_mark = None;
        self.locked.clear();
        self.input.clear();
        self.conversion = Conversion::Pinyin;
        self.private_composition = false;
        self.paused_composition = false;
        self.after_version = false;
        self.cursor = 0;
        self.decoder.reset();
        self.candidates.clear();
    }

    pub fn set_content(&mut self, direct: bool, private: bool) {
        if self.direct_field != direct || self.private_field != private {
            self.reset();
        }
        self.direct_field = direct;
        self.private_field = private;
    }

    pub fn private(&self) -> bool {
        self.private_composition || self.privacy_enabled()
    }
    pub fn privacy_enabled(&self) -> bool {
        self.private_field || self.manual_privacy || self.snapshot.config.privacy
    }
    fn personal_writable(&self) -> bool {
        !self.read_only
            && !self.private()
            && !self.no_learning
            && !self.learning_paused
            && !self.paused_composition
    }
    pub fn pause_learning(&mut self, paused: bool) {
        if paused == self.learning_paused {
            return;
        }
        self.learning_paused = paused;
        self.paused_composition |= self.composing();
        self.recent = Default::default();
        self.undo = None;
        if self.menu.take().is_some() {
            self.version = self.version.wrapping_add(1);
        }
    }
    pub fn can_switch_mode(&self) -> bool {
        self.snapshot.config.enabled && self.snapshot.resources.is_some() && !self.direct_field
    }
    pub fn input_enabled(&self) -> bool {
        self.can_switch_mode() && self.mode != Mode::Bypass
    }
    pub fn accepts_context(&self) -> bool {
        self.focused
            && !self.private()
            && self.input_enabled()
            && self.snapshot.config.surrounding
            && self.mode == Mode::Chinese
    }
    pub fn set_context(&mut self, before: &str) {
        let next = if self.accepts_context() {
            let idx = before.char_indices().rev().nth(63).map_or(0, |(i, _)| i);
            &before[idx..]
        } else {
            ""
        };
        if self.context != next {
            if let Some(quote) = self.quotes.last
                && !next.ends_with(if quote == '"' {
                    ['“', '”']
                } else {
                    ['‘', '’']
                })
            {
                self.quotes.last = None;
            }
            self.context.clear();
            self.context.push_str(next);
            // Preserve the visible numbering, but score the next edit against
            // the new context even if its initial letters have not changed.
            if self.locked.is_empty() {
                self.decoder.reset();
            }
        }
    }
    pub fn composing(&self) -> bool {
        !self.input.is_empty() || !self.locked.is_empty()
    }
    fn selected(&self) -> String {
        self.locked.iter().map(|l| l.choice.text.as_str()).collect()
    }
    pub fn preedit(&self) -> (String, usize) {
        let mut s = self.selected();
        if let Some(edit) = &self.revision {
            edit.preview(&mut s, self.candidates.get(self.highlight));
            return (s, edit.caret(self.pending_range()));
        }
        let pos = s.chars().count() + self.cursor;
        s.push_str(&self.input);
        (s, pos)
    }
    pub fn pending_range(&self) -> std::ops::Range<usize> {
        let prefix = self
            .locked
            .iter()
            .map(|l| l.choice.text.chars().count())
            .sum::<usize>();
        if let Some(edit) = &self.revision {
            return edit.range(prefix);
        }
        prefix..prefix + self.input.len()
    }
    pub fn page_size(&self) -> usize {
        self.snapshot.config.page_size
    }
    pub fn page(&self) -> usize {
        self.highlight / self.page_size()
    }
    pub fn config(&self) -> &config::Config {
        &self.snapshot.config
    }

    fn invalidate_choices(&mut self) {
        self.version = self.version.wrapping_add(1);
        self.highlight = 0;
        self.hint = None;
        self.menu = None;
        self.undo = None;
        self.saving = None;
    }

    fn conversion_snapshot(&self) -> Snapshot {
        let mut snap = self.snapshot.clone();
        if self.traditional != snap.config.traditional {
            Arc::make_mut(&mut snap.config).traditional = self.traditional;
        }
        if self.punctuation != snap.config.chinese_punctuation {
            Arc::make_mut(&mut snap.config).chinese_punctuation = self.punctuation;
        }
        snap
    }

    fn toggle_literal(&mut self, now: u64) -> Action {
        self.revision = None;
        self.conversion = if self.conversion == Conversion::Literal {
            Conversion::Pinyin
        } else {
            Conversion::Literal
        };
        self.decoder.reset();
        self.refresh(now);
        Action::consumed()
    }

    fn refresh(&mut self, now: u64) {
        if !self.composing() {
            self.cancel();
            return;
        }
        self.invalidate_choices();
        if self.conversion == Conversion::Literal && !self.input.is_empty() {
            self.candidates.clear();
            self.hint = Some(tr!("Plain text · Enter to insert · Shift+Enter to go back"));
            return;
        }
        let prefix = if self.locked.is_empty() {
            self.context.clone()
        } else {
            self.selected()
        };
        let snap = self.conversion_snapshot();
        let private = self.private();
        let (candidates, protected) =
            self.decoder
                .decode(&self.input, &prefix, &snap, private, now);
        self.conversion = if protected {
            Conversion::Technical
        } else {
            Conversion::Pinyin
        };
        self.candidates = candidates;
        if self.after_version && !protected && self.locked.is_empty() {
            technical::continue_clause(&mut self.candidates, self.input.len(), &snap);
        }
        self.adapt(&prefix);
    }

    fn insert(&mut self, c: char, now: u64) -> Action {
        if self.input.len() >= 4096
            || (self.conversion == Conversion::Pinyin && self.input.len() >= 128)
        {
            self.hint = Some(tr!("Confirm the current input first"));
            return Action::consumed();
        }
        self.input.insert(self.cursor, c);
        self.cursor += 1;
        self.refresh(now);
        Action::consumed()
    }

    fn finish(&mut self, mut text: String, tail: &str, learn: bool) -> Action {
        text.push_str(tail);
        self.after_han = text.chars().next_back().is_some_and(super::pinyin::is_han);
        let mut action = Action::submit(text);
        if learn && self.snapshot.config.learning && self.personal_writable() {
            action.learned = self.confirmed_words();
        }
        self.cancel();
        action
    }

    fn confirm(&mut self, index: usize, tail: &str, now: u64, explicit: bool) -> Action {
        let Some(choice) = self.candidates.get(index).cloned() else {
            if self.input.is_empty() && !self.locked.is_empty() && !explicit {
                return self.finish(self.selected(), tail, true);
            }
            if !explicit {
                self.hint = Some(tr!(
                    "No candidates. Press Enter to insert the original text"
                ));
            }
            return Action::consumed();
        };
        if let Some(edit) = self.revision.take() {
            return self.confirm_choice(edit.finish(choice, self.input.len()), tail, now);
        }
        if (!tail.is_empty() && choice.end != self.input.len())
            || (choice.kind == Kind::Completion && !explicit)
        {
            self.hint = Some(tr!("Select a candidate first"));
            return Action::consumed();
        }
        self.confirm_choice(choice, tail, now)
    }

    fn confirm_choice(&mut self, choice: Candidate, tail: &str, now: u64) -> Action {
        self.lock_choice(choice);
        if self.input.is_empty() {
            return self.finish(self.selected(), tail, true);
        }
        self.refresh(now);
        Action::consumed()
    }

    fn lock_choice(&mut self, choice: Candidate) {
        let caret = (self.cursor != self.input.len()).then_some(self.cursor);
        let end = choice.end + usize::from(self.input[choice.end..].starts_with('\''));
        let original = self.input.drain(..end).collect();
        self.locked.push(Locked {
            original,
            choice,
            caret,
        });
        self.decoder.reset();
        self.cursor = self.input.len();
    }

    fn unlock_last(&mut self, now: u64) -> Action {
        let Some(prev) = self.locked.pop() else {
            return Action::default();
        };
        self.input.insert_str(0, &prev.original);
        // Backspacing at the lock and explicit syllable separators are
        // editing boundaries. Otherwise an end caret follows the suffix.
        let boundary = self.cursor == 0 || prev.original.ends_with('\'');
        self.cursor = prev
            .caret
            .unwrap_or(if boundary {
                prev.original.len()
            } else {
                self.input.len()
            })
            .min(self.input.len());
        self.conversion = Conversion::Pinyin;
        self.decoder.reset();
        self.refresh(now);
        // A suffix edit may have moved the old candidate to another page.
        // Restore its identity, never an unrelated candidate at the old index.
        if let Some(index) = self
            .candidates
            .iter()
            .position(|c| c.text == prev.choice.text && c.end == prev.choice.end)
        {
            self.highlight = index;
        }
        Action::consumed()
    }

    pub fn toggle(&mut self, which: &str, now: u64) -> Action {
        if !self.focused || !self.can_switch_mode() {
            return Action::default();
        }
        let mut action = Action {
            mode_changed: true,
            ..Action::consumed()
        };
        match which {
            "mode" => {
                // Never commit a highlighted candidate or a word preview.
                if self.composing() {
                    action.commit = Some(self.selected() + &self.input);
                }
                self.mode = if self.mode == Mode::Chinese {
                    Mode::English
                } else {
                    Mode::Chinese
                };
                if self.snapshot.config.remember && self.app.is_some() && !self.private() {
                    self.remembered = Some(self.mode);
                }
                // A quoted phrase may include words typed in English.
                self.reset_input();
            }
            "privacy" | "traditional" => {
                if which == "privacy" {
                    self.manual_privacy = !self.manual_privacy;
                    self.private_composition = self.composing();
                    self.context.clear();
                    self.recent = Default::default();
                } else {
                    self.traditional = !self.traditional;
                }
                if self.composing() {
                    self.revision = None;
                    self.decoder.reset();
                    self.refresh(now);
                }
            }
            "punctuation" => {
                self.punctuation = !self.punctuation;
                self.quotes = Quotes::default();
            }
            "full_width" => self.full_width = !self.full_width,
            _ => return Action::default(),
        }
        self.shift = None;
        self.page_mark = None;
        action
    }
    pub fn update(&mut self, snapshot: &Snapshot) {
        if snapshot.revision != self.snapshot.revision {
            let new = &snapshot.config;
            let old = self.snapshot.config.clone();
            if !new.remember {
                self.remembered = None;
            }
            let rule = new.app_rule(self.app.as_deref(), self.remembered);
            let rule_changed = rule.mode != old.app_rule(self.app.as_deref(), self.remembered).mode;
            if new.privacy != old.privacy
                || snapshot.personal.generation != self.snapshot.personal.generation
                || snapshot.resources.is_none()
                || !new.enabled
                || (rule_changed && rule.mode == Some(Mode::Bypass))
                || (!new.learning && old.learning)
                || rule.disable_learning != self.no_learning
                || (!new.surrounding && old.surrounding)
            {
                self.reset();
            }
            if self.composing() {
                return;
            }
            if new.traditional != old.traditional {
                self.traditional = new.traditional;
            }
            if new.chinese_punctuation != old.chinese_punctuation {
                self.punctuation = new.chinese_punctuation;
                self.quotes = Quotes::default();
            }
            if new.full_width != old.full_width {
                self.full_width = new.full_width;
            }
            if new.mode != old.mode || new.remember != old.remember || rule_changed {
                self.mode = rule.mode.unwrap_or(new.mode);
            }
            self.no_learning = rule.disable_learning;
        } else if self.composing() {
            return;
        }
        self.snapshot = snapshot.clone();
    }

    pub fn handle(&mut self, key: Key, mods: u8, millis: u64, snapshot: &Snapshot) -> Action {
        self.update(snapshot);
        if !self.focused || !self.input_enabled() {
            return Action::default();
        }
        let now = millis / 1000;
        let shift = self.shift.take();
        let active = self.composing();
        if !active && !matches!(key, Key::Char('a'..='z') | Key::ShiftDown | Key::ShiftUp) {
            self.after_version = false;
        }
        if key == Key::CapsLock {
            // Leave Caps Lock and every locked keystroke to the client. Finish
            // pending spelling once, without changing the remembered mode.
            let commit = active.then(|| self.selected() + &self.input);
            if active {
                self.cancel();
            }
            self.number = NumberRun::default();
            self.after_han = false;
            self.page_mark = None;
            self.quotes.last = None;
            return Action {
                commit,
                ..Action::default()
            };
        }
        let is_shift = matches!(key, Key::ShiftDown | Key::ShiftUp);
        let page_mark = if is_shift {
            None
        } else {
            self.page_mark.take()
        };
        if !is_shift {
            let last = self.quotes.last.take();
            if !active
                && key == Key::Backspace
                && mods == 0
                && let Some(quote) = last
            {
                self.quotes.flip(quote);
            }
        }
        if key == Key::Enter && mods == 1 && !self.input.is_empty() {
            if let Some(PageMark::Equals(count)) = page_mark {
                self.restore_equals(count);
            }
            return self.toggle_literal(now);
        }
        if active
            && !is_shift
            && self.revision.is_none()
            && let Some(action) = self.menu_key(key, mods, now)
        {
            return action;
        }
        // Keep the displayed numbering if the user has already navigated
        // away by the time a background write finishes.
        if !is_shift && self.saving.take().is_some() {
            self.hint = None;
        }
        let combo = match key {
            Key::ShiftDown => {
                // GTK on XWayland can replay an unhandled press. Keep the
                // first timestamp so a replay cannot shorten a long hold.
                if mods == 0 || (mods == 1 && shift.is_none()) {
                    self.shift = Some(shift.unwrap_or(millis));
                }
                return Action::default();
            }
            Key::ShiftUp
                if mods & !1 == 0 && shift.is_some_and(|t| millis.saturating_sub(t) <= 300) =>
            {
                Some((0, ShortcutKey::Shift))
            }
            Key::Char(c)
                if mods & !1 != 0
                    || (active
                        && self.conversion == Conversion::Pinyin
                        && "-=,.[]".contains(c)
                        && !self.candidates.is_empty()) =>
            {
                Some((mods, ShortcutKey::Char(c.to_ascii_lowercase())))
            }
            Key::Space if mods != 0 => Some((mods, ShortcutKey::Char(' '))),
            Key::PageUp => Some((mods, ShortcutKey::PageUp)),
            Key::PageDown => Some((mods, ShortcutKey::PageDown)),
            _ => None,
        };
        if let Some(binding) = combo {
            let map = &self.snapshot.config.shortcuts;
            if active && let Some(next) = self.paging_direction(binding, page_mark.as_ref()) {
                if let (0, ShortcutKey::Char(c)) = binding
                    && next
                {
                    self.remember_page_key(c, page_mark);
                }
                return self.turn_page(next);
            }
            if let Some((name, _)) = map.iter().find(|(action, value)| {
                (!active || action.as_str() == "mode" || binding.1 != ShortcutKey::Shift)
                    && !matches!(action.as_str(), "page_up" | "page_down")
                    && config::shortcut(value) == Some(binding)
            }) {
                let name = name.clone();
                return self.toggle(&name, now);
            }
        }
        // A Shift edge isn't a text boundary. In particular, on a US
        // keyboard the port separator after a digit is typed with Shift+;.
        if key == Key::ShiftUp {
            return Action::default();
        }
        let number = std::mem::take(&mut self.number);
        let after_han = std::mem::take(&mut self.after_han);
        if !active && key == Key::Enter && mods & !1 == 0 {
            self.quotes = Quotes::default();
        }
        if mods & !1 != 0 || self.mode == Mode::English {
            return Action::default();
        }
        if active && let Some(action) = self.revision_key(key, mods, now) {
            return action;
        }
        if mods == 1
            && let Some(action) = self.edit_syllable(key, now)
        {
            return action;
        }
        if let Key::Char(c) = key
            && c.is_ascii_graphic()
        {
            return self.type_character(c, now, page_mark, number, after_han);
        }
        if !active {
            if self.full_width && key == Key::Space {
                return Action::submit("　".into());
            }
            return Action::default();
        }
        let n = self.candidates.len();
        if self.revision.is_none() && self.conversion != Conversion::Literal {
            self.hint = None;
        }
        match key {
            Key::Space if self.conversion != Conversion::Pinyin && self.candidates.is_empty() => {
                return self.finish(self.selected() + &self.input, " ", false);
            }
            Key::Space => return self.confirm(self.highlight, "", now, self.highlight > 0),
            Key::Enter if self.conversion == Conversion::Literal => {
                return self.finish(self.selected() + &self.input, "", false);
            }
            Key::Enter => {
                let mut raw: String = self.locked.iter().map(|l| l.original.as_str()).collect();
                raw.push_str(&self.input);
                return self.finish(raw, "", false);
            }
            Key::Click(i) => return self.choose_page(i, now),
            Key::Escape => self.cancel(),
            Key::Backspace => {
                if self.cursor == 0 {
                    if !self.locked.is_empty() {
                        return self.unlock_last(now);
                    }
                    return Action::consumed();
                }
                self.cursor -= 1;
                self.input.remove(self.cursor);
                self.refresh(now);
            }
            Key::Delete => {
                if self.cursor < self.input.len() {
                    self.input.remove(self.cursor);
                    self.refresh(now);
                }
            }
            Key::Home => self.cursor = 0,
            Key::End => self.cursor = self.input.len(),
            Key::Left => self.cursor = self.cursor.saturating_sub(1),
            Key::Right => self.cursor = (self.cursor + 1).min(self.input.len()),
            Key::Up => self.highlight = self.highlight.saturating_sub(1),
            Key::Down => self.highlight = (self.highlight + 1).min(n.saturating_sub(1)),
            // The panel sends semantic actions, independently of key bindings.
            Key::PanelPageUp | Key::PanelPageDown => {
                return self.turn_page(key == Key::PanelPageDown);
            }
            _ => return Action::default(),
        }
        Action::consumed()
    }

    fn turn_page(&mut self, next: bool) -> Action {
        if self.revision.is_none() && self.conversion != Conversion::Literal {
            self.hint = None;
        }
        let n = self.candidates.len();
        if next {
            if (self.page() + 1) * self.page_size() < n {
                self.highlight = (self.highlight + self.page_size()).min(n - 1);
            }
        } else if self.page() > 0 {
            self.highlight -= self.page_size();
        }
        Action::consumed()
    }

    fn choose_page(&mut self, i: usize, now: u64) -> Action {
        if i >= self.page_size() {
            return Action::consumed();
        }
        self.confirm(self.page() * self.page_size() + i, "", now, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Scheme, engine::fixture};
    fn key(s: &mut Session, k: Key) -> Action {
        let snap = s.snapshot.clone();
        s.handle(k, 0, 2000, &snap)
    }
    fn shifted(s: &mut Session, k: Key) -> Action {
        let snap = s.snapshot.clone();
        assert!(!s.handle(Key::ShiftDown, 0, 2000, &snap).handled);
        let result = s.handle(k, 1, 2020, &snap);
        assert!(!s.handle(Key::ShiftUp, 1, 2040, &snap).handled);
        result
    }
    fn type_in(s: &mut Session, raw: &str) {
        for c in raw.chars() {
            let action = key(s, Key::Char(c));
            assert!(
                action.handled && action.commit.is_none(),
                "{raw} consumed {c} incorrectly"
            );
        }
    }
    fn first(s: &Session) -> Vec<&str> {
        s.candidates
            .iter()
            .take(5)
            .map(|c| c.text.as_str())
            .collect()
    }
    #[test]
    fn a_full_reading_beats_an_accidental_initial_between_words() {
        for (raw, text, preedit) in [
            ("woxiangqu", "我想去", "wo xiang qu"),
            ("yaoshengji", "要升级", "yao sheng ji"),
            ("wo'xian'gqu", "我先过去", "wo'xian'g qu"),
        ] {
            let mut session = Session::new(&fixture());
            type_in(&mut session, raw);
            assert_eq!(first(&session)[0], text, "{raw}");
            assert_eq!(session.display_preedit().text, preedit, "{raw}");
        }
    }

    #[test]
    fn default_cases() {
        for (input, expected, top) in [
            ("nihao", "你好", true),
            ("nh", "你好", false),
            ("zhang'yijc", "樟宜机场", true),
            ("tian", "天", true),
            ("tian", "田", false),
            ("tian", "提案", false),
            ("ti'an", "提案", true),
            ("xinjiapo", "新加坡", true),
            ("xinjiapoguolidaxue", "新加坡国立大学", true),
            ("wujielu", "乌节路", true),
            ("basha", "巴刹", true),
            ("zuwu", "组屋", false),
            ("lv", "绿", false),
            ("nv", "女", false),
            ("nihhao", "你好", true),
            ("shengjiDockerbanben", "升级Docker版本", true),
            ("docker", "Docker", true),
            ("rust", "Rust", true),
            ("k8s", "Kubernetes", true),
            ("jintiantianqihenhao", "今天天气很好", true),
            ("woxihuanxuexizhongwen", "我喜欢学习中文", true),
        ] {
            let mut s = Session::new(&fixture());
            type_in(&mut s, input);
            let got = first(&s);
            assert!(
                if top {
                    got.first() == Some(&expected)
                } else {
                    got.contains(&expected)
                },
                "{input} {got:?}"
            );
            if input == "ti'an" {
                assert!(!got.contains(&"天"));
            }
        }
    }
    #[test]
    fn compose_full_abbreviated_and_corrected_tokens() {
        let snap = fixture();
        assert!(!snap.config.rerank);
        assert!(snap.resources.as_ref().unwrap().reranker.is_none());
        for (raw, phrase, kind) in [
            ("fadianyou", "发电邮", Kind::Exact),
            ("womendaditie", "我们搭地铁", Kind::Exact),
            ("woxiangchichaoguotiao", "我想吃炒粿条", Kind::Exact),
            ("woqudonghaian", "我去东海岸", Kind::Exact),
            ("wozaijiaban", "我在加班", Kind::Exact),
            (
                "xianbeifenshujukuzaishengji",
                "先备份数据库再升级",
                Kind::Exact,
            ),
            (
                "xianbaqianfangzaizhuozishang",
                "先把钱放在桌子上",
                Kind::Exact,
            ),
            ("woshichengxuyuan", "我是程序员", Kind::Exact),
            ("zheshiwomaide", "这是我买的", Kind::Exact),
            ("woxiangqxjp", "我想去新加坡", Kind::Abbreviated),
            ("woxqxinjiapo", "我想去新加坡", Kind::Abbreviated),
            ("woxqgy", "我想去公园", Kind::Abbreviated),
            ("woxiangqubsz", "我想去巴士站", Kind::Abbreviated),
            ("womenjtkh", "我们今天开会", Kind::Abbreviated),
            ("kaf", "咖啡", Kind::Abbreviated),
            ("diann", "电脑", Kind::Abbreviated),
            ("wozailouxiadenni", "我在楼下等你", Kind::Correction),
            ("womenmingtainjian", "我们明天见", Kind::Correction),
            (
                "jintianwomenquzhangyijichng",
                "今天我们去樟宜机场",
                Kind::Correction,
            ),
            ("woxiangchfian", "我想吃饭", Kind::Correction),
            ("woyaoanzhaungshurufa", "我要安装输入法", Kind::Correction),
        ] {
            let mut s = Session::new(&snap);
            type_in(&mut s, raw);
            let first = &s.candidates[0];
            assert_eq!(
                (first.text.as_str(), first.end, first.kind),
                (phrase, raw.len(), kind),
                "{raw}"
            );
            let result = key(&mut s, Key::Space);
            assert_eq!(result.commit.as_deref(), Some(phrase));
            assert!(!s.composing());
        }
    }

    #[test]
    fn context_disambiguates_places_brands_and_everyday_words() {
        let snap = fixture();
        for (raw, expected) in [
            ("zhangyijichang", "樟宜机场"),
            ("zhangyizhiyan", "仗义执言"),
            ("dahuayinhang", "大华银行"),
            ("shuodahua", "说大话"),
            ("tixian", "体现"),
            ("yinhangtixian", "银行提现"),
        ] {
            let mut s = Session::new(&snap);
            type_in(&mut s, raw);
            assert_eq!(s.candidates[0].text, expected, "{raw}");
            assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some(expected));
        }
    }

    #[test]
    fn everyday_readings_follow_the_surrounding_words() {
        let mut s = Session::new(&fixture());
        for (raw, expected) in [
            ("weixin", "微信"),
            ("weixinbianfa", "维新变法"),
            ("shoudao", "收到"),
            ("shoudaoyingxiang", "受到影响"),
            ("dengluzhanghao", "登录账号"),
            ("taifengdenglu", "台风登陆"),
            ("wohaolei", "我好累"),
            ("nijiaqunlema", "你加群了吗"),
            ("wozaipaidui", "我在排队"),
            ("canjiapaidui", "参加派对"),
            ("kefukunnan", "克服困难"),
            ("kefuyijinghuifule", "客服已经回复了"),
            ("xitongyijinghuifule", "系统已经恢复了"),
            ("huifuyoujian", "回复邮件"),
            ("huifuedu", "恢复额度"),
            ("jiaruweixinqun", "加入微信群"),
            ("sanxingdeshouji", "三星的手机"),
            ("woyaoqukuaidi", "我要取快递"),
            ("mingtianqukuaidizhan", "明天去快递站"),
            ("woyaodianwaimai", "我要点外卖"),
        ] {
            type_in(&mut s, raw);
            assert_eq!(
                key(&mut s, Key::Space).commit.as_deref(),
                Some(expected),
                "{raw}"
            );
        }
    }

    #[test]
    fn name_boundaries_and_original_case() {
        for (raw, first) in [
            ("zaiGitHubxiazai", "在GitHub下载"),
            ("anzhuangdebian", "安装Debian"),
            ("xitongdebianhua", "系统的变化"),
            ("diaoyongapijiekou", "调用API接口"),
            ("zheduanPythondaima", "这段Python代码"),
            ("qingxiezaiWordli", "请写在Word里"),
            ("qingxiezaiDocker", "请卸载Docker"),
            ("yongJavaxieyigeshili", "用Java写一个示例"),
            ("qingyongRustkaifa", "请用Rust开发"),
            ("shengjiSQLbanben", "升级SQL版本"),
            ("xianqidongDockerzaipaoceshi", "先启动Docker再跑测试"),
            ("shiyongmacOSxitong", "使用macOS系统"),
            ("MyVariable", "MyVariable"),
            ("Dockerfile", "Dockerfile"),
            ("HTTPServer", "HTTPServer"),
            ("Rustlang", "Rustlang"),
        ] {
            let mut s = Session::new(&fixture());
            type_in(&mut s, raw);
            assert_eq!(s.candidates[0].text, first, "{raw}");
            assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some(raw));
            type_in(&mut s, raw);
            assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some(first));
        }
    }

    #[test]
    fn a_missing_h_needs_context_and_the_correction_switch() {
        for enabled in [true, false] {
            let mut snap = fixture();
            Arc::make_mut(&mut snap.config).correction = enabled;
            let mut s = Session::new(&snap);
            type_in(&mut s, "zuyishuoming");
            assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("足以说明"));
            type_in(&mut s, "lushangzuyianquan");
            assert_eq!(s.candidates[0].text == "路上注意安全", enabled);
        }
    }

    #[test]
    fn internal_typo_respects_disabled_correction_and_original_input() {
        let raw = "womenmingtainjian";
        for enabled in [true, false] {
            let mut snap = fixture();
            Arc::make_mut(&mut snap.config).correction = enabled;
            let mut s = Session::new(&snap);
            type_in(&mut s, raw);
            assert_eq!(
                s.candidates.iter().any(|c| c.kind == Kind::Correction),
                enabled
            );
            assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some(raw));
        }
        let mut s = Session::new(&fixture());
        type_in(&mut s, "womenming'tainjian");
        assert!(
            !s.candidates
                .iter()
                .any(|c| c.kind == Kind::Correction && c.text == "我们明天见")
        );
    }

    #[test]
    fn lock_undo_edit_once() {
        let mut s = Session::new(&fixture());
        type_in(&mut s, "woqubasha");
        let i = first(&s).iter().position(|&v| v == "我去").unwrap();
        assert!(key(&mut s, Key::Click(i)).commit.is_none());
        assert_eq!(s.preedit(), ("我去basha".into(), 7));
        key(&mut s, Key::Home);
        key(&mut s, Key::Backspace);
        assert_eq!(s.preedit(), ("woqubasha".into(), 4));
        key(&mut s, Key::Click(i));
        key(&mut s, Key::Home);
        key(&mut s, Key::Right);
        key(&mut s, Key::Right);
        type_in(&mut s, "'");
        assert_eq!(s.preedit(), ("我去ba'sha".into(), 5));
        let a = key(&mut s, Key::Space);
        assert_eq!(a.commit.as_deref(), Some("我去巴刹"));
        assert_eq!(a.learned.len(), 2);
        assert!(!key(&mut s, Key::Space).handled);
    }

    #[test]
    fn undo_selection_keeps_the_suffix_and_restores_an_explicit_boundary() {
        let mut s = Session::new(&fixture());
        type_in(&mut s, "woqu'basha");
        let pick = first(&s).iter().position(|&v| v == "我去").unwrap();
        key(&mut s, Key::Click(pick));
        assert_eq!(s.preedit().0, "我去basha");
        let action = shifted(&mut s, Key::Escape);
        assert!(action.handled && action.commit.is_none() && action.edit.is_none());
        assert_eq!(s.preedit(), ("woqu'basha".into(), 5));
        assert!(!shifted(&mut s, Key::Escape).handled);
        key(&mut s, Key::Click(pick));
        s.read_only = true;
        key(&mut s, Key::Menu(None));
        key(&mut s, Key::End);
        key(&mut s, Key::Enter);
        assert_eq!(s.preedit().0, "woqu'basha");
        assert_eq!(
            key(&mut s, Key::Enter).commit.as_deref(),
            Some("woqu'basha")
        );
        assert!(!shifted(&mut s, Key::Escape).handled);
    }

    #[test]
    fn caps_lock_finishes_pending_spelling_only_once_and_does_not_toggle_mode() {
        let mut s = Session::new(&fixture());
        type_in(&mut s, "woqubasha");
        let pick = first(&s).iter().position(|&v| v == "我去").unwrap();
        key(&mut s, Key::Click(pick));
        key(&mut s, Key::ShiftDown);
        let action = key(&mut s, Key::CapsLock);
        assert_eq!(action.commit.as_deref(), Some("我去basha"));
        assert!(!action.handled && !action.mode_changed && action.learned.is_empty());
        assert!(!s.composing());
        assert!(key(&mut s, Key::CapsLock).commit.is_none());
        assert!(!key(&mut s, Key::ShiftUp).handled);
        assert_eq!(s.mode, Mode::Chinese);
        type_in(&mut s, "nihao");
        assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("你好"));
    }

    #[test]
    fn display_breaks_never_change_the_original_spelling_or_candidate_page() {
        let mut s = Session::new(&fixture());
        for (raw, grouped) in [
            (
                "womenmingtianjidianchufa",
                "wo men ming tian ji dian chu fa",
            ),
            ("womenmingtianjdchufa", "wo men ming tian j d chu fa"),
            ("ni'hao", "ni'hao"),
            ("ti'an", "ti'an"),
            ("GitHub", "GitHub"),
            ("Ubuntu26.04", "Ubuntu26.04"),
            ("shengjiDockerbanben", "shengjiDockerbanben"),
        ] {
            type_in(&mut s, raw);
            let display = s.display_preedit();
            assert_eq!(display.text, grouped);
            assert_eq!(display.cursor, grouped.len());
            assert_eq!(display.underline, 0..grouped.len());
            key(&mut s, Key::PageDown);
            assert_eq!(s.display_preedit(), display);
            assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some(raw));
        }
    }

    #[test]
    fn a_new_syllable_does_not_collapse_the_spelled_prefix() {
        let mut s = Session::new(&fixture());
        type_in(&mut s, "womenmingtian");
        for c in "jidianchufa".chars() {
            key(&mut s, Key::Char(c));
            let preedit = s.display_preedit();
            assert!(preedit.text.starts_with("wo men ming tian "), "{preedit:?}");
            assert_eq!(preedit.text.replace(' ', ""), s.input);
        }
    }

    #[test]
    fn syllable_edits_use_raw_offsets_after_selected_characters() {
        let mut s = Session::new(&fixture());
        type_in(&mut s, "woqubasha");
        let i = first(&s).iter().position(|&v| v == "我去").unwrap();
        key(&mut s, Key::Click(i));
        assert_eq!(s.display_preedit().text, "我去ba sha");
        shifted(&mut s, Key::Up);
        assert_eq!(s.preedit().1, 4);
        let shown = s.display_preedit();
        assert_eq!(shown.cursor, 5);
        assert_eq!(shown.underline, 5..8);
        key(&mut s, Key::Left);
        assert_eq!(s.display_preedit().underline, 2..4);
        shifted(&mut s, Key::Down);
        assert_eq!(s.preedit().1, 4);
        shifted(&mut s, Key::Delete);
        assert_eq!(s.preedit(), ("我去ba".into(), 4));
        type_in(&mut s, "'sha");
        shifted(&mut s, Key::Backspace);
        assert_eq!(s.preedit(), ("我去ba".into(), 4));
        type_in(&mut s, "sha");
        assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("我去巴刹"));
        type_in(&mut s, "ni'hao");
        key(&mut s, Key::Home);
        shifted(&mut s, Key::Delete);
        assert_eq!(s.preedit(), ("hao".into(), 0));
        key(&mut s, Key::Escape);
        type_in(&mut s, "nihao");
        shifted(&mut s, Key::Enter);
        assert_eq!(s.display_preedit().text, "nihao");
        shifted(&mut s, Key::Backspace);
        assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some("niha"));
    }

    #[test]
    fn deleting_a_syllable_on_either_side_of_an_apostrophe_removes_one_separator() {
        for (key_code, expected, cursor) in [(Key::Backspace, "hao", 0), (Key::Delete, "ni", 2)] {
            for offset in [2, 3] {
                let mut s = Session::new(&fixture());
                type_in(&mut s, "ni'hao");
                s.cursor = offset;
                shifted(&mut s, key_code);
                assert_eq!(s.preedit(), (expected.into(), cursor));
            }
        }
    }

    #[test]
    fn syllable_break_only_changes_the_unlocked_suffix() {
        let mut s = Session::new(&fixture());
        type_in(&mut s, "woyaotian");
        let i = first(&s).iter().position(|&v| v == "我要").unwrap();
        assert!(key(&mut s, Key::Click(i)).commit.is_none());
        assert!(first(&s).contains(&"天"));
        key(&mut s, Key::Home);
        key(&mut s, Key::Right);
        key(&mut s, Key::Right);
        type_in(&mut s, "'");
        assert_eq!(s.preedit(), ("我要ti'an".into(), 5));
        assert!(!first(&s).contains(&"天"));
        assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("我要提案"));
    }

    #[test]
    fn pausing_learning_keeps_the_composition_but_excludes_its_entire_history() {
        let mut s = Session::new(&fixture());
        for before in [true, false] {
            s.pause_learning(before);
            type_in(&mut s, "niha");
            s.pause_learning(!before);
            type_in(&mut s, "o");
            s.pause_learning(false);
            let submitted = key(&mut s, Key::Space);
            assert_eq!(submitted.commit.as_deref(), Some("你好"));
            assert!(submitted.learned.is_empty());
            type_in(&mut s, "nihao");
            assert!(!key(&mut s, Key::Space).learned.is_empty());
        }
    }

    #[test]
    fn numeric_paging_still_works_after_initials_and_custom_bindings() {
        let mut snap = fixture();
        for custom in [false, true] {
            if custom {
                Arc::make_mut(&mut snap.config)
                    .shortcuts
                    .insert("page_down".into(), "=".into());
            }
            let mut s = Session::new(&snap);
            type_in(&mut s, "nh=");
            let expected = s.candidates[s.page_size()].text.clone();
            assert_eq!(key(&mut s, Key::Char('1')).commit, Some(expected));
            type_in(&mut s, "flag=false");
            assert_eq!(
                key(&mut s, Key::Enter).commit.as_deref(),
                Some("flag=false")
            );
        }
    }

    #[test]
    fn quick_selection_keeps_separators_and_uses_the_visible_page() {
        let mut snap = fixture();
        let mut s = Session::new(&snap);
        type_in(&mut s, "ni");
        assert_eq!(key(&mut s, Key::Char(';')).commit.as_deref(), Some("你；"));
        Arc::make_mut(&mut snap.config).quick_select = true;
        let mut s = Session::new(&snap);
        for next in [false, true] {
            for (c, offset) in [(';', 1), ('\'', 2)] {
                type_in(&mut s, "ni");
                if next {
                    key(&mut s, Key::PageDown);
                }
                let choice = s.candidates[s.page() * s.page_size() + offset].text.clone();
                if c == '\'' {
                    type_in(&mut s, "'");
                }
                assert_eq!(key(&mut s, Key::Char(c)).commit, Some(choice));
            }
        }
        type_in(&mut s, "ti'an");
        assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("提案"));
        type_in(&mut s, "https://example.org/a;b''");
        assert_eq!(
            key(&mut s, Key::Enter).commit.as_deref(),
            Some("https://example.org/a;b''")
        );
        for scheme in [Scheme::Microsoft, Scheme::Custom] {
            Arc::make_mut(&mut snap.config).scheme = scheme;
            let mut s = Session::new(&snap);
            type_in(&mut s, "j;");
            assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some("j;"));
        }
    }

    #[test]
    fn a_corrected_reading_is_visible_once_without_changing_the_spelling() {
        for annotations in [false, true] {
            let mut snap = fixture();
            Arc::make_mut(&mut snap.config).annotations = annotations;
            let mut s = Session::new(&snap);
            type_in(&mut s, "womenmingtainjian");
            let py = "wo men ming tian jian";
            assert_eq!(s.candidates[0].label(annotations).contains(py), annotations);
            assert_eq!(
                s.candidate_hint().is_some_and(|h| h.contains(py)),
                !annotations
            );
            key(&mut s, Key::Menu(None));
            assert!(s.menu.as_ref().unwrap().title(&s).contains(py));
            key(&mut s, Key::Escape);
            assert_eq!(
                key(&mut s, Key::Enter).commit.as_deref(),
                Some("womenmingtainjian")
            );
        }
    }

    #[test]
    fn save_an_assembled_word_without_committing_or_storing_the_keystrokes() {
        for protected in [false, true] {
            let snap = fixture();
            let mut s = Session::new(&snap);
            s.set_content(false, protected);
            type_in(&mut s, "xing'ya");
            s.highlight = s
                .candidates
                .iter()
                .position(|c| c.text == "星" && c.end == 4)
                .unwrap();
            key(&mut s, Key::Space);
            s.highlight = s.candidates.iter().position(|c| c.text == "芽").unwrap();
            let target = s.highlight;
            key(&mut s, Key::Menu(None));
            let save = s
                .menu
                .as_ref()
                .unwrap()
                .labels()
                .position(|label| label.contains("星芽") && label.contains("xing ya"));
            if protected {
                assert!(save.is_none());
                continue;
            }
            let result = key(&mut s, Key::Click(save.unwrap()));
            assert!(result.commit.is_none() && result.learned.is_empty());
            let edit = result.edit.unwrap();
            assert!(
                matches!(&edit.change, CandidateEdit::AddWord { text, py } if text == "星芽" && py == "xing ya")
            );
            assert!(s.edit_finished(&edit, EditResult::Saved, &snap, 0));
            assert_eq!(s.highlight, target);
            assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("星芽"));
        }
    }

    #[test]
    fn every_action_for_a_learned_suffix_has_a_number_key() {
        let mut snap = fixture();
        Arc::make_mut(&mut snap.personal).learn(&["你好\tni hao".into()], 1, &snap.config);
        let mut s = Session::new(&snap);
        type_in(&mut s, "xing'nihao");
        s.highlight = s.candidates.iter().position(|c| c.text == "星").unwrap();
        key(&mut s, Key::Space);
        assert_eq!(s.candidates[0].text, "你好");
        key(&mut s, Key::Menu(None));
        let labels = s.menu.as_ref().unwrap().labels().collect::<Vec<_>>();
        assert!(labels.iter().any(|item| item.contains("星你好")));
        assert!(labels.len() <= 9, "{labels:?}");
        let last = char::from_digit(labels.len() as u32, 10).unwrap();
        key(&mut s, Key::Char(last));
        assert_eq!(s.preedit().0, "xing'nihao");
    }

    #[test]
    fn dates_times_and_percentages_end_in_chinese_punctuation() {
        for raw in ["2027/01/02", "09:45", "3.1415", "1,200.01", "25%", "99.95%"] {
            let mut s = Session::new(&fixture());
            for c in raw.chars() {
                assert!(!key(&mut s, Key::Char(c)).handled, "{raw} at {c}");
            }
            assert_eq!(
                key(&mut s, Key::Char(',')).commit.as_deref(),
                Some("，"),
                "{raw}"
            );
            type_in(&mut s, "nihao");
            assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("你好"));
        }
    }

    #[test]
    fn literal_digits_and_assignments_survive_without_stealing_page_selection() {
        let mut s = Session::new(&fixture());
        for input in [
            "id123",
            "id001@example.org",
            "zxcvb99",
            "flag=true",
            "flag=1",
            "key=42",
            "size=10",
            "percent=50%",
            "flag=-1",
            "key=value",
            "PATH=/usr/bin",
            "a==b",
            "C:\\work\\src\\main.rs",
        ] {
            type_in(&mut s, input);
            assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some(input));
            type_in(&mut s, input);
            let submitted = key(&mut s, Key::Space);
            assert_eq!(submitted.commit, Some(format!("{input} ")));
            assert!(submitted.learned.is_empty());
        }
        type_in(&mut s, "nihao=");
        assert_eq!(s.page(), 1);
        let expected = s.candidates[s.page_size() + 1].text.clone();
        key(&mut s, Key::Char('2'));
        assert_eq!(s.selected(), expected);
        key(&mut s, Key::Escape);
        type_in(&mut s, "nihao");
        assert_eq!(key(&mut s, Key::Char('1')).commit.as_deref(), Some("你好"));
    }

    #[test]
    fn punctuation_resumes_conversion_after_a_version() {
        let mut s = Session::new(&fixture());
        for (mark, expected) in [(',', "，"), ('!', "！"), ('?', "？"), (';', "；")] {
            type_in(&mut s, "gengxinUbuntu26.04");
            let result = key(&mut s, Key::Char(mark));
            assert_eq!(result.commit, Some(format!("更新Ubuntu26.04{expected}")));
            assert!(result.learned.is_empty());
            type_in(&mut s, "ranhouzhongqi");
            assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("然后重启"));
        }
        for raw in [
            "https://example.org:443/api?x=1,2",
            "Ubuntu26.04,26.10",
            "v1.0+build.3",
            "./foo,bar",
        ] {
            type_in(&mut s, raw);
            assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some(raw));
        }
        for (raw, text) in [
            ("Ubuntu26.04,nihao", "Ubuntu26.04，你好"),
            ("Ubuntu26.04,ranhouzhongqi", "Ubuntu26.04，然后重启"),
            ("v1.2,nihao", "v1.2，你好"),
        ] {
            type_in(&mut s, raw);
            assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some(text));
            type_in(&mut s, raw);
            assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some(raw));
        }
        type_in(&mut s, "gengxinv1.2");
        assert_eq!(
            key(&mut s, Key::Char(',')).commit.as_deref(),
            Some("更新v1.2，")
        );
        for raw in ["Ubuntu26.04,foo", "v1.2,26.10", "v1.2+build"] {
            type_in(&mut s, raw);
            assert_eq!(key(&mut s, Key::Space).commit, Some(format!("{raw} ")));
        }
    }

    #[test]
    fn lists_offer_a_reading_and_keep_the_original_path() {
        let mut s = Session::new(&fixture());
        type_in(&mut s, "pingguo\\xiangjiao");
        assert_eq!(
            key(&mut s, Key::Char(',')).commit.as_deref(),
            Some("苹果、香蕉，")
        );
        for (raw, list) in [
            ("pingguo\\xiangjiao", "苹果、香蕉"),
            ("pingguo\\xiangjiao\\putao", "苹果、香蕉、葡萄"),
        ] {
            type_in(&mut s, raw);
            assert_eq!(first(&s)[..2], [list, raw]);
            assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some(list));
            type_in(&mut s, raw);
            assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some(raw));
        }
        for raw in [
            "src\\main.rs",
            "data\\input.csv",
            "foo\\bar",
            "pingguo\\xiangjiao.txt",
        ] {
            type_in(&mut s, raw);
            assert_eq!(key(&mut s, Key::Space).commit, Some(format!("{raw} ")));
        }
    }

    #[test]
    fn immediate_backspace_restores_quote_direction_only_in_the_same_field() {
        let mut s = Session::new(&fixture());
        for (c, open, close) in [('"', "“", "”"), ('\'', "‘", "’")] {
            for expected in [open, close] {
                assert_eq!(key(&mut s, Key::Char(c)).commit.as_deref(), Some(expected));
                assert!(!key(&mut s, Key::Backspace).handled);
                assert_eq!(key(&mut s, Key::Char(c)).commit.as_deref(), Some(expected));
            }
            key(&mut s, Key::Char(c));
            key(&mut s, Key::Left);
            key(&mut s, Key::Backspace);
            assert_eq!(key(&mut s, Key::Char(c)).commit.as_deref(), Some(close));
        }
    }

    #[test]
    fn retype_and_move_to_another_word_before_committing_once() {
        let mut s = Session::new(&fixture());
        for end in [Key::Space, Key::Enter, Key::Escape] {
            type_in(&mut s, "wojiaotaguolai");
            shifted(&mut s, Key::Left);
            key(&mut s, Key::Left);
            shifted(&mut s, Key::Backspace);
            type_in(&mut s, "ni");
            let moved = shifted(&mut s, Key::Right);
            assert!(moved.commit.is_none() && moved.learned.is_empty());
            assert_eq!(s.preedit().0, "我叫你过来");
            assert_eq!(s.pending_range(), 3..5);
            shifted(&mut s, Key::Backspace);
            type_in(&mut s, "huilai");
            shifted(&mut s, Key::Left);
            assert_eq!(s.preedit().0, "我叫你回来");
            let result = key(&mut s, end);
            match end {
                Key::Space => assert_eq!(result.commit.as_deref(), Some("我叫你回来")),
                Key::Enter => assert_eq!(result.commit.as_deref(), Some("wojiaotaguolai")),
                _ => {
                    assert!(result.commit.is_none() && result.learned.is_empty());
                    assert_eq!(s.preedit().0, "wojiaotaguolai");
                    key(&mut s, Key::Escape);
                }
            }
        }
    }

    #[test]
    fn technical_strings() {
        for input in [
            "user1@example.org",
            "username12@example.org",
            "john1@example.org",
            "dev1@example.org",
            "hello123@example.org",
            "admin42@example.org",
            "../foo.txt",
            "Dev.Team12@example.org",
            "devTeam+build42@example.org",
            "git-branch",
            "ni-hao@example.org",
            "example.com",
            "foo/bar",
            "bin/tool",
            "data/input.csv",
            "a/b",
            "https://a.b/c?x=1&y=2#z",
            "HTTP://localhost:8080",
            "gpt4o",
            "GPT4omini",
            "x86_64",
            "iPhone15ProMax",
            "ubuntu26.04",
            "quills0.1.15",
            "http2",
            "macOS15",
            "iphone15pro",
            "OpenAI2beta",
            "https://example.com/a?x=1",
            "https://example.com/a-b?key=value",
            "dev@example.com",
            "v1.33.4+k3s1",
            "V2",
            "/etc/hosts",
            "./src/main.rs",
        ] {
            let mut s = Session::new(&fixture());
            type_in(&mut s, input);
            let a = key(&mut s, Key::Space);
            assert_eq!(a.commit, Some(format!("{input} ")), "{input}");
            assert!(a.learned.is_empty());
            type_in(&mut s, input);
            assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some(input));
        }
        let mut s = Session::new(&fixture());
        for raw in [
            "203.0.113.100:8080",
            "1,299.50",
            "09:30",
            "2027-01-01",
            "2027/01/01",
            "1/2",
        ] {
            for c in raw.chars() {
                assert!(!key(&mut s, Key::Char(c)).handled, "{raw} at {c}");
            }
            s.reset();
        }
    }

    #[test]
    fn convert_around_protected_text_without_learning_or_losing_the_original() {
        let mut s = Session::new(&fixture());
        for (raw, expected) in [
            ("shengjiUbuntu26.04", "升级Ubuntu26.04"),
            ("shengjiubuntu26.04", "升级ubuntu26.04"),
            ("yongRust1.101.0bianyi", "用Rust1.101.0编译"),
            ("zaiWindows11shang", "在Windows11上"),
            ("gengxinPython3banben", "更新Python3版本"),
            ("yongGPT4oshengcheng", "用GPT4o生成"),
            ("yonggpt4o", "用gpt4o"),
            ("shengjiIPv6", "升级IPv6"),
            ("gengxindaov1.0", "更新到v1.0"),
            ("zaigithub.com", "在github.com"),
            ("yongk8sbushu", "用k8s部署"),
            ("zheduanPython3daima", "这段Python3代码"),
            ("congPython3.10shengjidao3.12", "从Python3.10升级到3.12"),
            ("Python3.12heRust1.101.0", "Python3.12和Rust1.101.0"),
            (
                "zaiUbuntu24.04shangyongRust1.101.0",
                "在Ubuntu24.04上用Rust1.101.0",
            ),
            ("xiazaiUbuntu26.04jingxiang", "下载Ubuntu26.04镜像"),
            (
                "zaiGitHubshangxiazaiUbuntu26.04",
                "在GitHub上下载Ubuntu26.04",
            ),
            ("qingchakanREADME.md", "请查看README.md"),
            ("wenjianzai/etc/hosts", "文件在/etc/hosts"),
            (
                "qingchakanhttps://example.org/a?x=2",
                "请查看https://example.org/a?x=2",
            ),
        ] {
            type_in(&mut s, raw);
            assert_eq!(s.preedit(), (raw.into(), raw.len()));
            assert_eq!(first(&s).first(), Some(&expected), "{raw}");
            let a = key(&mut s, Key::Space);
            assert_eq!(a.commit.as_deref(), Some(expected), "{raw}");
            assert!(a.learned.is_empty());
            type_in(&mut s, raw);
            let a = key(&mut s, Key::Enter);
            assert_eq!(a.commit.as_deref(), Some(raw));
            assert!(a.learned.is_empty());
        }
    }

    #[test]
    fn digits_select_real_readings_even_in_an_ambiguous_account() {
        let mut s = Session::new(&fixture());
        for raw in [
            "abc", "nh", "nhao", "zgr", "meinv", "alice", "nihao", "niha",
        ] {
            type_in(&mut s, raw);
            let chosen = s.candidates[0].clone();
            let selection = key(&mut s, Key::Char('1'));
            if chosen.end == raw.len() {
                assert_eq!(selection.commit, Some(chosen.text), "{raw}");
            } else {
                assert_eq!(s.selected(), chosen.text);
                key(&mut s, Key::Escape);
            }
        }
        type_in(&mut s, "hello");
        key(&mut s, Key::Down);
        let expected = s.candidates[1].text.clone();
        assert_eq!(key(&mut s, Key::Char('2')).commit, Some(expected));
    }

    #[test]
    fn technical_boundaries_follow_edits_and_respect_the_switch() {
        let mut snap = fixture();
        let mut s = Session::new(&snap);
        type_in(&mut s, "shengjiUbuntu26.10");
        key(&mut s, Key::Left);
        key(&mut s, Key::Backspace);
        key(&mut s, Key::Delete);
        type_in(&mut s, "04");
        assert_eq!(
            key(&mut s, Key::Space).commit.as_deref(),
            Some("升级Ubuntu26.04")
        );
        type_in(&mut s, "ubuntu2");
        key(&mut s, Key::Backspace);
        assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("Ubuntu"));
        type_in(&mut s, "ubuntu26");
        key(&mut s, Key::Escape);
        for (raw, expected) in [("nv", "女"), ("lv", "绿"), ("meinv", "美女")] {
            type_in(&mut s, raw);
            assert_eq!(
                key(&mut s, Key::Char('1')).commit.as_deref(),
                Some(expected)
            );
        }
        type_in(&mut s, "nihao");
        assert_eq!(key(&mut s, Key::Char('1')).commit.as_deref(), Some("你好"));
        type_in(&mut s, "nihao");
        assert_eq!(
            key(&mut s, Key::Char(',')).commit.as_deref(),
            Some("你好，")
        );
        Arc::make_mut(&mut snap.config).technical = false;
        let mut s = Session::new(&snap);
        type_in(&mut s, "ubuntu");
        assert_eq!(
            key(&mut s, Key::Char('1')).commit.as_deref(),
            Some("Ubuntu")
        );
        assert!(!key(&mut s, Key::Char('2')).handled);
        assert_eq!(key(&mut s, Key::Char(',')).commit.as_deref(), Some("，"));
    }

    #[test]
    fn port_separator_with_a_shift_chord() {
        let snap = fixture();
        let mut s = Session::new(&snap);
        for c in "203.0.113.100".chars() {
            assert!(!key(&mut s, Key::Char(c)).handled);
        }
        assert!(!s.handle(Key::ShiftDown, 0, 2000, &snap).handled);
        assert!(!s.handle(Key::Char(':'), 1, 2040, &snap).handled);
        assert!(!s.handle(Key::ShiftUp, 1, 2070, &snap).handled);
        for c in "8080".chars() {
            assert!(!key(&mut s, Key::Char(c)).handled);
        }
        assert_eq!(s.mode, Mode::Chinese);
        assert!(!key(&mut s, Key::Space).handled);
        key(&mut s, Key::ShiftDown);
        assert_eq!(
            s.handle(Key::Char(':'), 1, 2100, &snap).commit.as_deref(),
            Some("：")
        );
        key(&mut s, Key::ShiftUp);
        assert_eq!(s.mode, Mode::Chinese);
    }
    #[test]
    fn tapping_shift_commits_pending_spelling_once_and_switches_to_english() {
        let snap = fixture();
        let mut s = Session::new(&snap);
        for raw in ["nihao", "nihhao", "ti'an", "rUsT", "v1.33.4+k3s1"] {
            type_in(&mut s, raw);
            key(&mut s, Key::Down);
            key(&mut s, Key::Left);
            let before = s.preedit();
            let press = s.handle(Key::ShiftDown, 0, 1000, &snap);
            assert!(press.commit.is_none() && !press.mode_changed);
            assert_eq!(s.preedit(), before);
            let release = s.handle(Key::ShiftUp, 1, 1070, &snap);
            assert_eq!(release.commit.as_deref(), Some(raw));
            assert!(release.handled && release.mode_changed && release.learned.is_empty());
            assert_eq!(s.mode, Mode::English);
            assert!(!s.composing() && s.candidates.is_empty());
            assert!(!key(&mut s, Key::ShiftUp).handled);
            assert!(!key(&mut s, Key::Char('z')).handled);
            assert!(!key(&mut s, Key::Space).handled);
            key(&mut s, Key::ShiftDown);
            let back = key(&mut s, Key::ShiftUp);
            assert!(back.mode_changed && back.commit.is_none());
            assert_eq!(s.mode, Mode::Chinese);
        }
    }

    #[test]
    fn replayed_shift_events_keep_the_original_duration_and_commit_once() {
        let snap = fixture();
        let mut s = Session::new(&snap);
        type_in(&mut s, "nihao");
        s.handle(Key::ShiftDown, 0, 100, &snap);
        s.handle(Key::ShiftDown, 0, 500, &snap);
        assert!(!s.handle(Key::ShiftUp, 1, 550, &snap).handled);
        assert_eq!(s.preedit().0, "nihao");
        for (commit, mode) in [(Some("nihao"), Mode::English), (None, Mode::Chinese)] {
            s.handle(Key::ShiftDown, 0, 600, &snap);
            s.handle(Key::ShiftDown, 0, 601, &snap);
            let tap = s.handle(Key::ShiftUp, 1, 650, &snap);
            assert!(tap.mode_changed);
            assert_eq!(tap.commit.as_deref(), commit);
            let replay = s.handle(Key::ShiftUp, 1, 651, &snap);
            assert!(!replay.handled && replay.commit.is_none());
            assert_eq!(s.mode, mode);
        }
    }

    #[test]
    fn shift_keeps_the_confirmed_prefix_and_the_unconverted_suffix() {
        let mut s = Session::new(&fixture());
        type_in(&mut s, "woqubasha");
        let i = first(&s).iter().position(|&v| v == "我去").unwrap();
        assert!(key(&mut s, Key::Click(i)).commit.is_none());
        key(&mut s, Key::ShiftDown);
        let action = key(&mut s, Key::ShiftUp);
        assert_eq!(action.commit.as_deref(), Some("我去basha"));
        assert!(action.learned.is_empty());
        assert_eq!(s.mode, Mode::English);
        assert!(!s.composing());
    }

    #[test]
    fn property_changes_keep_pending_keys_in_the_same_field() {
        let snap = fixture();
        let mut s = Session::new(&snap);
        type_in(&mut s, "woqubasha");
        let i = first(&s).iter().position(|&v| v == "我去").unwrap();
        key(&mut s, Key::Click(i));
        key(&mut s, Key::Left);
        let before = s.preedit();
        for property in ["punctuation", "full_width", "traditional"] {
            let toggle = s.toggle(property, 2);
            assert!(toggle.handled && toggle.mode_changed && toggle.commit.is_none());
            assert_eq!(s.preedit(), before);
        }
        let switch = s.toggle("mode", 2);
        assert_eq!(switch.commit.as_deref(), Some("我去basha"));
        assert!(switch.learned.is_empty() && !s.composing());
        assert_eq!(s.mode, Mode::English);
        assert!(s.toggle("mode", 2).commit.is_none());
        type_in(&mut s, "toufa");
        assert_eq!(first(&s)[0], "頭髮");
        s.toggle("traditional", 2);
        assert_eq!(first(&s)[0], "头发");
        assert!(!s.toggle("unknown", 2).handled);
        s.blur();
        assert!(!s.toggle("mode", 2).handled);
        s.focus(None, None, &snap);
        type_in(&mut s, "ni");
        s.set_content(true, false);
        assert!(!s.toggle("mode", 2).handled);
        assert!(!s.composing());
    }

    #[test]
    fn privacy_switch_protects_the_whole_composition() {
        let mut snap = fixture();
        Arc::make_mut(&mut snap.config).surrounding = true;
        Arc::make_mut(&mut Arc::make_mut(&mut snap.personal).phrases)
            .insert("nihao".into(), vec!["签名".into()]);
        let mut s = Session::new(&snap);
        s.set_context("测试");
        type_in(&mut s, "nihao");
        assert_eq!(first(&s)[0], "签名");
        for enabled in [true, false] {
            assert!(s.toggle("privacy", 2).commit.is_none());
            assert_eq!(s.privacy_enabled(), enabled);
            assert!(s.context.is_empty() && !s.accepts_context());
            assert_eq!(first(&s)[0], "你好");
            assert!(!s.personal_writable());
        }
        let action = key(&mut s, Key::Space);
        assert_eq!(action.commit.as_deref(), Some("你好"));
        assert!(action.learned.is_empty() && s.accepts_context());
        type_in(&mut s, "nihao");
        assert_eq!(first(&s)[0], "签名");
    }

    #[test]
    fn temporary_literal_preserves_a_lock_and_yields_to_application_shortcuts() {
        let snap = fixture();
        let mut s = Session::new(&snap);
        assert!(!shifted(&mut s, Key::Enter).handled);
        type_in(&mut s, "user");
        assert!(!s.handle(Key::Enter, 3, 2000, &snap).handled);
        let start = shifted(&mut s, Key::Enter);
        assert!(start.handled && start.commit.is_none() && !start.mode_changed);
        assert!(s.candidates.is_empty() && s.hint.is_some());
        type_in(&mut s, "1+dev_2@example.org");
        key(&mut s, Key::Left);
        assert!(s.hint.is_some());
        let inserted = key(&mut s, Key::Enter);
        assert_eq!(inserted.commit.as_deref(), Some("user1+dev_2@example.org"));
        assert!(inserted.learned.is_empty() && s.mode == Mode::Chinese);
        type_in(&mut s, "woqubasha");
        let i = first(&s).iter().position(|&v| v == "我去").unwrap();
        key(&mut s, Key::Click(i));
        shifted(&mut s, Key::Enter);
        type_in(&mut s, "3");
        let inserted = key(&mut s, Key::Enter);
        assert_eq!(inserted.commit.as_deref(), Some("我去basha3"));
        assert!(inserted.learned.is_empty());
        type_in(&mut s, "nihao");
        for _ in 0..2 {
            assert!(shifted(&mut s, Key::Enter).commit.is_none());
        }
        assert_eq!(key(&mut s, Key::Char('1')).commit.as_deref(), Some("你好"));
    }

    #[test]
    fn shift_tap_does_not_apply_a_menu_action_or_word_preview() {
        let snap = fixture();
        for opener in [Key::Menu(None), Key::Left] {
            let mut s = Session::new(&snap);
            type_in(&mut s, "wojiaotaguolai");
            key(&mut s, Key::ShiftDown);
            assert!(s.handle(opener, 1, 2020, &snap).handled);
            assert!(!s.handle(Key::ShiftUp, 1, 2050, &snap).handled);
            assert!(s.menu.is_some() || s.revision.is_some());
            key(&mut s, Key::Down);
            key(&mut s, Key::ShiftDown);
            let action = key(&mut s, Key::ShiftUp);
            assert_eq!(action.commit.as_deref(), Some("wojiaotaguolai"));
            assert!(action.edit.is_none() && action.learned.is_empty());
            assert!(s.menu.is_none() && s.revision.is_none());
            assert_eq!(s.mode, Mode::English);
        }
    }

    #[test]
    fn shift_chords_holds_and_focus_changes_cannot_submit_pending_input() {
        let snap = fixture();
        let mut s = Session::new(&snap);
        type_in(&mut s, "ni");
        for (key, mods) in [(Key::Char('H'), 1), (Key::Char('V'), 3), (Key::Other, 1)] {
            s.handle(Key::ShiftDown, 0, 100, &snap);
            s.handle(key, mods, 120, &snap);
            assert!(!s.handle(Key::ShiftUp, 1, 140, &snap).handled);
        }
        s.handle(Key::ShiftDown, 0, 200, &snap);
        assert!(!s.handle(Key::ShiftUp, 0, 700, &snap).handled);
        assert_eq!(s.preedit().0, "niH");
        assert_eq!(s.mode, Mode::Chinese);

        key(&mut s, Key::ShiftDown);
        s.blur();
        s.focus(None, None, &snap);
        assert!(!key(&mut s, Key::ShiftUp).handled);
        assert_eq!(s.mode, Mode::Chinese);
        assert!(!s.composing());
    }

    #[test]
    fn pending_input_respects_the_configured_mode_shortcut() {
        let mut snap = fixture();
        let shortcuts = &mut Arc::make_mut(&mut snap.config).shortcuts;
        shortcuts.insert("mode".into(), "Ctrl+Space".into());
        shortcuts.insert("traditional".into(), "Shift".into());
        let mut s = Session::new(&snap);
        type_in(&mut s, "nihao");
        key(&mut s, Key::ShiftDown);
        assert!(!key(&mut s, Key::ShiftUp).handled);
        assert!(!s.traditional && s.composing());
        let action = s.handle(Key::Space, 2, 2050, &snap);
        assert_eq!(action.commit.as_deref(), Some("nihao"));
        assert!(action.mode_changed && action.learned.is_empty());
        assert_eq!(s.mode, Mode::English);
    }

    #[test]
    fn privacy_focus_shift() {
        let mut s = Session::new(&fixture());
        type_in(&mut s, "NiHao");
        assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some("NiHao"));
        type_in(&mut s, "nihao");
        s.blur();
        assert!(!key(&mut s, Key::Space).handled);
        s.focus(None, None, &fixture());
        assert!(!s.composing());
        s.set_content(true, false);
        assert!(!key(&mut s, Key::Char('a')).handled);
        s.set_content(false, true);
        type_in(&mut s, "nihao");
        assert!(key(&mut s, Key::Space).learned.is_empty());
        key(&mut s, Key::ShiftDown);
        key(&mut s, Key::Char('A'));
        key(&mut s, Key::ShiftUp);
        assert_eq!(s.mode, Mode::Chinese);
        key(&mut s, Key::Escape);
        key(&mut s, Key::ShiftDown);
        key(&mut s, Key::ShiftUp);
        for c in "git status".chars() {
            assert!(!key(&mut s, Key::Char(c)).handled);
        }
        assert!(!key(&mut s, Key::Enter).handled);
    }
    #[test]
    fn candidate_actions_preserve_the_page_and_address_the_clicked_word() {
        use crate::engine::learning::Preference;
        let mut s = Session::new(&fixture());
        assert!(!key(&mut s, Key::Menu(None)).handled);
        type_in(&mut s, "ni");
        key(&mut s, Key::PageDown);
        let offset = s.page_size();
        assert_eq!(s.highlight, offset);
        assert!(!key(&mut s, Key::Menu(Some(offset))).handled);
        assert!(key(&mut s, Key::Menu(Some(1))).handled);
        key(&mut s, Key::Down);
        assert_eq!(s.menu.as_ref().unwrap().cursor, 1);
        key(&mut s, Key::Escape);
        assert_eq!(s.highlight, offset);
        assert!(s.menu.is_none());
        key(&mut s, Key::Menu(Some(1)));
        let a = key(&mut s, Key::Click(1));
        assert!(a.handled && a.commit.is_none() && a.learned.is_empty());
        let CandidateEdit::Rank(change) = &a.edit.unwrap().change else {
            panic!()
        };
        assert_eq!(change.input, "ni");
        assert_eq!(
            change.key,
            s.candidates[offset + 1].preference_key().unwrap()
        );
        assert_eq!(change.after, Preference::Demote);
        assert_eq!(s.highlight, offset);
    }

    #[test]
    fn candidate_actions_are_local_to_the_current_input() {
        use crate::engine::learning::{Preference, preference_key};
        let mut snap = fixture();
        let mut s = Session::new(&snap);
        type_in(&mut s, "nihao");
        key(&mut s, Key::Menu(None));
        let hide = key(&mut s, Key::Char('3')).edit.unwrap();
        let CandidateEdit::Rank(change) = &hide.change else {
            panic!()
        };
        assert_eq!(change.after, Preference::Hide);
        assert_eq!(change.key, "你好\tni hao");
        assert_eq!(first(&s)[0], "你好");
        let id = preference_key("full", "nihao", &change.key);
        Arc::make_mut(&mut Arc::make_mut(&mut snap.personal).prefs)
            .insert(id.clone(), change.after);
        snap.revision += 1;
        assert!(s.edit_finished(&hide, EditResult::Saved, &snap, 3));
        assert!(!first(&s).contains(&"你好"));
        key(&mut s, Key::Menu(None));
        key(&mut s, Key::End);
        let undo = key(&mut s, Key::Enter).edit.unwrap();
        let CandidateEdit::Rank(change) = &undo.change else {
            panic!()
        };
        assert_eq!(
            (change.before, change.after),
            (Preference::Hide, Preference::Normal)
        );
        Arc::make_mut(&mut Arc::make_mut(&mut snap.personal).prefs).remove(&id);
        snap.revision += 1;
        assert!(s.edit_finished(&undo, EditResult::Saved, &snap, 3));
        assert_eq!(first(&s)[0], "你好");
        assert!(s.undo.is_none());
        key(&mut s, Key::Menu(None));
        let edit = key(&mut s, Key::Space).edit.unwrap();
        type_in(&mut s, "ma");
        assert!(!s.edit_finished(&edit, EditResult::Saved, &snap, 4));
        assert_eq!(s.preedit().0, "nihaoma");
        key(&mut s, Key::Menu(None));
        let edit = key(&mut s, Key::Space).edit.unwrap();
        s.blur();
        s.focus(None, None, &snap);
        type_in(&mut s, "ni");
        assert!(!s.edit_finished(&edit, EditResult::Failed, &snap, 5));
        assert!(s.hint.is_none() && s.menu.is_none() && s.undo.is_none());
    }

    #[test]
    fn quick_undo_applies_only_to_a_saved_edit_in_this_composition() {
        let mut s = Session::new(&fixture());
        for command in ['1', '2', '3'] {
            type_in(&mut s, "ni");
            key(&mut s, Key::Menu(None));
            let edit = key(&mut s, Key::Char(command)).edit.unwrap();
            let snap = s.snapshot.clone();
            assert!(s.edit_finished(&edit, EditResult::Saved, &snap, 2));
            key(&mut s, Key::Menu(None));
            let menu = s.menu.as_ref().unwrap();
            assert_eq!(menu.cursor + 1, menu.labels().count());
            key(&mut s, Key::Escape);
            assert!(!s.handle(Key::Char('z'), 2, 2000, &snap).handled);
            let action = shifted(&mut s, Key::Escape);
            assert!(action.commit.is_none() && action.learned.is_empty() && s.composing());
            let CandidateEdit::Rank(before) = &edit.change else {
                panic!()
            };
            let undo = action.edit.unwrap();
            let CandidateEdit::Rank(after) = &undo.change else {
                panic!()
            };
            assert_eq!(after.before, before.after);
            assert_eq!(after.after, before.before);
            assert!(s.edit_finished(&undo, EditResult::Saved, &snap, 3));
            assert!(s.undo.is_none());
            key(&mut s, Key::Escape);
        }
        assert!(!shifted(&mut s, Key::Escape).handled);
    }

    #[test]
    fn a_failed_queued_undo_can_be_retried_without_reapplying_the_change() {
        let snap = fixture();
        let mut s = Session::new(&snap);
        type_in(&mut s, "ni");
        key(&mut s, Key::Menu(None));
        let edit = key(&mut s, Key::Char('3')).edit.unwrap();
        assert!(edit.requested_undo().is_none());
        for _ in 0..2 {
            let undo = shifted(&mut s, Key::Escape);
            assert!(undo.handled && undo.edit.is_none());
        }
        let inverse = edit.requested_undo().unwrap();
        assert!(s.edit_finished(&edit, EditResult::UndoFailed, &snap, 2));
        assert_eq!(s.hint, Some(tr!("Could not save the change")));
        let retry = shifted(&mut s, Key::Escape).edit.unwrap();
        assert_eq!(&retry.change, inverse);
        assert!(s.edit_finished(&retry, EditResult::Saved, &snap, 3));
        assert!(s.undo.is_none() && s.hint.is_none());
        assert_eq!(s.preedit().0, "ni");
    }

    #[test]
    fn forgetting_usage_waits_for_the_writer_and_keeps_the_word() {
        let mut snap = fixture();
        let word = "你\tni";
        Arc::make_mut(&mut snap.personal).learn(&[word.into()], 1, &snap.config);
        let mut s = Session::new(&snap);
        type_in(&mut s, "ni");
        let forget = |s: &mut Session| {
            key(s, Key::Menu(None));
            key(s, Key::Char('4')).edit.unwrap()
        };
        let edit = forget(&mut s);
        assert_eq!(edit.change, CandidateEdit::Forget(word.into()));
        assert!(s.edit_finished(&edit, EditResult::Failed, &snap, 3));
        assert!(s.hint.is_some());
        assert_eq!(s.preedit().0, "ni");

        let retry = forget(&mut s);
        Arc::make_mut(&mut snap.personal).stats.forget(word, 1);
        snap.revision += 1;
        assert!(s.edit_finished(&retry, EditResult::Saved, &snap, 4));
        assert!(s.undo.is_none());
        key(&mut s, Key::Menu(None));
        assert_eq!(s.menu.as_ref().unwrap().labels().count(), 4);
        key(&mut s, Key::Escape);
        assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("你"));
    }

    #[test]
    fn full_spellings_initials_and_slips_compete_in_context() {
        let snap = fixture();
        for (raw, phrase, kind) in [
            (
                "womenmingtianjdchufa",
                "我们明天几点出发",
                Kind::Abbreviated,
            ),
            ("womenmingtianjidianchufa", "我们明天几点出发", Kind::Exact),
            (
                "womenmintianjidianchufa",
                "我们明天几点出发",
                Kind::Correction,
            ),
            ("qingbangwobaochunyixia", "请帮我保存一下", Kind::Correction),
            ("baowenjianfageiwo", "把文件发给我", Kind::Correction),
            ("hekf", "喝咖啡", Kind::Abbreviated),
            ("kfapiao", "开发票", Kind::Abbreviated),
            ("woyaokfapiao", "我要开发票", Kind::Abbreviated),
            ("meitou", "眉头", Kind::Exact),
            ("owgentaqudiaoyu", "我跟他去钓鱼", Kind::Correction),
            ("hechashibuyaojatang", "喝茶时不要加糖", Kind::Correction),
            (
                "nibuxuyaoshuodezhemedasheng",
                "你不需要说得这么大声",
                Kind::Exact,
            ),
        ] {
            let mut s = Session::new(&snap);
            type_in(&mut s, raw);
            assert_eq!(
                (s.candidates[0].text.as_str(), s.candidates[0].kind),
                (phrase, kind),
                "{raw}"
            );
            if raw == "kfapiao" {
                assert!(first(&s).contains(&"发票"));
            }
            assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some(raw));
        }
        let mut snap = snap;
        Arc::make_mut(&mut snap.config).correction = false;
        let mut s = Session::new(&snap);
        for raw in ["baowenjianfageiwo", "womenmintianjidianchufa"] {
            type_in(&mut s, raw);
            assert!(!s.candidates.iter().any(|c| c.kind == Kind::Correction));
            key(&mut s, Key::Escape);
        }
    }

    #[test]
    fn a_modifier_depends_on_the_rest_of_the_clause() {
        let mut s = Session::new(&fixture());
        for (raw, phrase) in [
            ("xianzaiyidianzhong", "现在一点钟"),
            ("zhegeheziyouyidianzhong", "这个盒子有一点重"),
            ("zhegecaiyouyidianxian", "这个菜有一点咸"),
            ("woshidianqianhuidao", "我十点前会到"),
            ("wojiudianqianhuidaojia", "我九点前回到家"),
            ("tamenrenzhendewanchengle", "他们认真地完成了"),
            ("tarenzhendetaidu", "他认真的态度"),
            ("qingzixidejianchawenjian", "请仔细地检查文件"),
            ("zheshiyifenrenzhendegongzuo", "这是一份认真的工作"),
            ("biezaiwangle", "别再忘了"),
            ("biezaizhelidengle", "别在这里等了"),
        ] {
            type_in(&mut s, raw);
            assert_eq!(
                key(&mut s, Key::Space).commit.as_deref(),
                Some(phrase),
                "{raw}"
            );
        }
    }

    #[test]
    fn contextual_choices_are_local_and_do_not_defeat_pins() {
        use crate::engine::learning::{Preference, preference_key};
        let mut snap = fixture();
        Arc::make_mut(&mut snap.config).surrounding = true;
        let mut s = Session::new(&snap);
        let check = |s: &mut Session, prefix, expected| {
            s.set_context(prefix);
            type_in(s, "kf");
            assert_eq!(s.candidates[0].text, expected, "{prefix}");
            key(s, Key::Escape);
        };
        for (prefix, expected) in [
            ("帮我联系", "客服"),
            ("想喝", "咖啡"),
            ("软件", "开发"),
            ("对外", "开放"),
        ] {
            check(&mut s, prefix, expected);
        }
        s.set_context("软件");
        type_in(&mut s, "kf");
        s.highlight = s.candidates.iter().position(|c| c.text == "客服").unwrap();
        s.set_context("对外");
        let action = key(&mut s, Key::Space);
        assert_eq!(action.learned, ["客服\tke fu"]);
        let personal = Arc::make_mut(&mut snap.personal);
        for _ in 0..8 {
            personal.learn(&action.learned, 2, &snap.config);
        }
        s.update(&snap);
        check(&mut s, "软件", "客服");
        check(&mut s, "对外", "开放");
        check(&mut s, "喝", "咖啡");
        let mut other = Session::new(&snap);
        check(&mut other, "软件", "开发");

        let id = preference_key("full", "kf", "开放\tkai fang");
        Arc::make_mut(&mut Arc::make_mut(&mut snap.personal).prefs)
            .insert(id.clone(), Preference::Pin(0));
        snap.revision += 1;
        s.update(&snap);
        check(&mut s, "软件", "开放");
        Arc::make_mut(&mut Arc::make_mut(&mut snap.personal).prefs).remove(&id);
        s.blur();
        s.focus(None, None, &snap);
        check(&mut s, "软件", "开发");
        s.set_content(false, true);
        check(&mut s, "想喝", "开发");
    }

    #[test]
    fn short_assemblies_require_repeated_final_confirmation() {
        let mut snap = fixture();
        let mut s = Session::new(&snap);
        let assemble = |s: &mut Session, exit| {
            type_in(s, "xing'ya");
            s.highlight = s
                .candidates
                .iter()
                .position(|c| c.text == "星" && c.end == 4)
                .unwrap();
            let partial = key(s, Key::Space);
            assert!(partial.commit.is_none() && partial.learned.is_empty());
            assert_eq!(s.preedit().0, "星ya");
            s.highlight = s.candidates.iter().position(|c| c.text == "芽").unwrap();
            key(s, exit)
        };
        for exit in [Key::Escape, Key::Enter] {
            assert!(assemble(&mut s, exit).learned.is_empty());
        }
        for guard in 0..3 {
            s.read_only = guard == 0;
            s.no_learning = guard == 1;
            s.set_content(false, guard == 2);
            assert!(assemble(&mut s, Key::Space).learned.is_empty());
        }
        s.set_content(false, false);
        for round in 1..=2 {
            let action = assemble(&mut s, Key::Space);
            assert_eq!(action.commit.as_deref(), Some("星芽"));
            assert_eq!(&action.learned[..2], ["星\txing", "芽\tya"]);
            if round == 1 {
                assert_eq!(action.learned.len(), 2);
            } else {
                assert_eq!(action.learned[2], "joined\t星芽\txing ya");
            }
            Arc::make_mut(&mut snap.personal).learn(&action.learned, 2, &snap.config);
            s.update(&snap);
        }
        for code in ["xingya", "xing'ya", "xingy", "xya", "xy"] {
            type_in(&mut s, code);
            assert_eq!(s.candidates[0].text, "星芽", "{code}");
            let action = key(&mut s, Key::Space);
            assert_eq!(action.learned, ["joined\t星芽\txing ya"]);
        }
        type_in(&mut s, "xin'gya");
        assert!(!s.candidates.iter().any(|c| c.text == "星芽"));
        key(&mut s, Key::Escape);
        s.set_content(false, true);
        type_in(&mut s, "xingya");
        assert_ne!(s.candidates[0].text, "星芽");
    }

    #[test]
    fn changing_script_preserves_the_learned_reading_and_usage_key() {
        let mut snap = fixture();
        let word = "joined\t星语\txing yu";
        Arc::make_mut(&mut snap.personal).learn(&[word.into()], 1, &snap.config);
        let mut s = Session::new(&snap);
        for expected in ["星语", "星語", "星语"] {
            type_in(&mut s, "xingyu");
            let action = key(&mut s, Key::Space);
            assert_eq!(action.commit.as_deref(), Some(expected));
            assert_eq!(action.learned, [word]);
            s.toggle("traditional", 2);
        }
    }

    #[test]
    fn revise_a_word_without_committing_the_neighbours() {
        let snap = fixture();
        let mut s = Session::new(&snap);
        let raw = "wojiaotaguolai";
        type_in(&mut s, raw);
        let original = s.candidates[0].text.clone();
        assert_eq!(original, "我叫他过来");
        assert!(s.handle(Key::Left, 1, 0, &snap).handled);
        assert_eq!(s.preedit(), (original.clone(), 5));
        assert_eq!(s.pending_range(), 3..5);
        key(&mut s, Key::Left);
        assert_eq!(s.pending_range(), 2..3);
        let other = first(&s).iter().position(|&v| v == "她").unwrap();
        for _ in 0..other {
            let preview = key(&mut s, Key::Down);
            assert!(preview.learned.is_empty() && preview.commit.is_none());
        }
        assert_eq!(s.preedit(), ("我叫她过来".into(), 3));
        key(&mut s, Key::Right);
        assert_eq!(s.preedit(), ("我叫她过来".into(), 5));
        key(&mut s, Key::Escape);
        assert_eq!(s.preedit(), (raw.into(), raw.len()));
        assert_eq!(s.candidates[0].text, original);
        assert_eq!(s.pending_range(), 0..raw.len());
        for _ in 0.."guolai".len() {
            key(&mut s, Key::Left);
        }
        s.handle(Key::Left, 1, 0, &snap);
        assert_eq!(s.pending_range(), 2..3);
        let action = key(&mut s, Key::Click(other));
        assert_eq!(action.commit.as_deref(), Some("我叫她过来"));
        assert_eq!(
            action.learned,
            ["我\two", "叫\tjiao", "她\tta", "过来\tguo lai"]
        );
        assert!(!s.composing() && !key(&mut s, Key::Space).handled);
    }

    #[test]
    fn repeated_sentence_marks_do_not_open_a_path() {
        let mut s = Session::new(&fixture());
        type_in(&mut s, "nihao");
        for text in ["你好。", "。", "。"] {
            assert_eq!(key(&mut s, Key::Char('.')).commit.as_deref(), Some(text));
            assert!(!s.composing());
        }
        assert!(!key(&mut s, Key::Space).handled);
        type_in(&mut s, "../file.txt");
        assert_eq!(
            key(&mut s, Key::Enter).commit.as_deref(),
            Some("../file.txt")
        );
    }

    #[test]
    fn undo_recovers_the_chosen_page_and_manual_caret() {
        for undo in [Key::Escape, Key::Backspace] {
            let mut s = Session::new(&fixture());
            type_in(&mut s, "nihao");
            key(&mut s, Key::Left);
            key(&mut s, Key::Char('='));
            let index = s.page_size() + 1;
            let text = s.candidates[index].text.clone();
            assert_eq!(s.candidates[index].end, 2);
            assert!(key(&mut s, Key::Char('2')).commit.is_none());
            if undo == Key::Escape {
                shifted(&mut s, undo);
            } else {
                key(&mut s, Key::Home);
                key(&mut s, undo);
            }
            assert_eq!(s.preedit(), ("nihao".into(), 4));
            assert_eq!((s.page(), s.highlight), (1, index));
            key(&mut s, Key::Space);
            assert_eq!(s.preedit().0, format!("{text}hao"));
        }
        let mut s = Session::new(&fixture());
        type_in(&mut s, "nihao");
        key(&mut s, Key::Char('='));
        key(&mut s, Key::Char('2'));
        shifted(&mut s, Key::Escape);
        assert_eq!(s.preedit(), ("nihao".into(), 5));
        assert_eq!(s.highlight, s.page_size() + 1);
        shifted(&mut s, Key::Up);
        shifted(&mut s, Key::Delete);
        assert_eq!(s.preedit(), ("ni".into(), 2));
    }

    #[test]
    fn keep_a_revision_while_typing_until_explicit_commit() {
        let raw = "wojiaotaguolai";
        for finish in [Key::Space, Key::Enter, Key::Escape] {
            let mut s = Session::new(&fixture());
            type_in(&mut s, raw);
            shifted(&mut s, Key::Left);
            key(&mut s, Key::Left);
            key(&mut s, Key::Down);
            if finish == Key::Space {
                key(&mut s, Key::Right);
            }
            type_in(&mut s, "ba");
            assert_eq!(s.preedit().0, "我叫她过来ba");
            let action = key(&mut s, finish);
            if finish == Key::Space {
                assert_eq!(action.commit.as_deref(), Some("我叫她过来吧"));
                assert!(action.learned.iter().any(|k| k == "她\tta"));
                assert!(!action.learned.iter().any(|k| k == "他\tta"));
            } else {
                assert_eq!(
                    action.commit,
                    (finish == Key::Enter).then(|| format!("{raw}ba"))
                );
                assert!(action.learned.is_empty());
            }
            assert!(!s.composing());
        }
    }

    #[test]
    fn split_or_retype_one_word_without_losing_its_neighbours() {
        let mut s = Session::new(&fixture());
        type_in(&mut s, "wojiaotaguolai");
        shifted(&mut s, Key::Left);
        shifted(&mut s, Key::Left);
        assert_eq!(s.pending_range(), 4..5);
        key(&mut s, Key::Down);
        let preview = s.preedit().0;
        assert!(preview.starts_with("我叫他过") && preview != "我叫他过来");
        key(&mut s, Key::Escape);
        shifted(&mut s, Key::Left);
        key(&mut s, Key::Left);
        shifted(&mut s, Key::Backspace);
        assert!(s.candidates.is_empty());
        assert!(key(&mut s, Key::Space).commit.is_none());
        type_in(&mut s, "ni");
        assert_eq!(s.preedit().0, "我叫ni过来");
        key(&mut s, Key::Escape);
        assert_eq!(s.preedit().0, "我叫他过来");
        shifted(&mut s, Key::Backspace);
        type_in(&mut s, "nixhao");
        for _ in 0..4 {
            key(&mut s, Key::Left);
        }
        assert_eq!(s.preedit(), ("我叫nixhao过来".into(), 4));
        key(&mut s, Key::Delete);
        type_in(&mut s, "'");
        assert_eq!(s.pending_range(), 2..8);
        let result = key(&mut s, Key::Space);
        assert_eq!(result.commit.as_deref(), Some("我叫你好过来"));
        assert!(result.learned.iter().any(|k| k == "你好\tni hao"));
        assert!(!result.learned.iter().any(|k| k == "他\tta"));
    }

    #[test]
    fn revision_uses_the_same_paging_and_submission_keys() {
        let snap = fixture();
        let mut s = Session::new(&snap);
        let raw = "wojiaotaguolai";
        let start = |s: &mut Session| {
            type_in(s, raw);
            s.handle(Key::Right, 1, 0, &snap);
            key(s, Key::Left);
            assert_eq!(s.pending_range(), 2..3);
        };
        start(&mut s);
        key(&mut s, Key::Char('='));
        assert_eq!(s.page(), 1);
        assert!(key(&mut s, Key::Char('9')).commit.is_none());
        let expected = s.preedit().0;
        let submitted = key(&mut s, Key::Char('1'));
        assert_eq!(submitted.commit, Some(expected));
        assert!(!s.composing());
        start(&mut s);
        key(&mut s, Key::Down);
        assert_eq!(
            key(&mut s, Key::Char(',')).commit.as_deref(),
            Some("我叫她过来，")
        );
        start(&mut s);
        key(&mut s, Key::Down);
        assert!(key(&mut s, Key::Backspace).commit.is_none());
        assert_eq!(s.preedit(), (raw.into(), raw.len()));
        key(&mut s, Key::Escape);
        start(&mut s);
        key(&mut s, Key::Char('b'));
        assert!(s.revision.is_none());
        assert_eq!(s.preedit().0, format!("{raw}b"));
    }

    #[test]
    fn revision_keeps_locks_and_cannot_reach_a_different_field() {
        let snap = fixture();
        let mut s = Session::new(&snap);
        let raw = "nihao'tawanshanghuilai";
        for exit in [Key::Enter, Key::Space, Key::Escape] {
            type_in(&mut s, raw);
            s.highlight = s
                .candidates
                .iter()
                .position(|c| c.text == "你好" && c.end == 5)
                .unwrap();
            assert!(key(&mut s, Key::Space).commit.is_none());
            key(&mut s, Key::Menu(None));
            let i = s
                .menu
                .as_ref()
                .unwrap()
                .labels()
                .position(|l| l == tr!("Edit word · Shift+←"))
                .unwrap();
            key(&mut s, Key::Click(i));
            key(&mut s, Key::Home);
            assert_eq!(s.pending_range(), 2..3);
            s.highlight = first(&s).iter().position(|&v| v == "她").unwrap();
            if exit == Key::Escape {
                s.set_content(true, false);
                assert!(!s.composing() && s.revision.is_none());
                assert!(!key(&mut s, Key::Space).handled);
                break;
            }
            let action = key(&mut s, exit);
            assert_eq!(
                action.commit.as_deref(),
                Some(if exit == Key::Enter {
                    raw
                } else {
                    "你好她晚上回来"
                })
            );
            assert_eq!(action.learned.is_empty(), exit == Key::Enter);
        }
    }

    #[test]
    fn plain_text_is_limited_to_one_composition() {
        let mut s = Session::new(&fixture());
        for (start, end) in [("user", "1@example.org"), ("a", ".py"), ("abc", "123-45")] {
            type_in(&mut s, start);
            key(&mut s, Key::Menu(None));
            key(&mut s, Key::End);
            key(&mut s, Key::Enter);
            assert!(s.candidates.is_empty());
            type_in(&mut s, end);
            let result = key(&mut s, Key::Enter);
            assert_eq!(result.commit, Some(format!("{start}{end}")));
            assert!(result.learned.is_empty() && result.edit.is_none());
            type_in(&mut s, "nihao");
            assert_eq!(key(&mut s, Key::Char('1')).commit.as_deref(), Some("你好"));
        }
        type_in(&mut s, "nihao");
        for _ in 0..2 {
            key(&mut s, Key::Menu(None));
            key(&mut s, Key::End);
            key(&mut s, Key::Enter);
        }
        assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("你好"));
    }

    #[test]
    fn extracting_characters_does_not_learn_a_word_or_require_personal_data() {
        for (mode, expected) in [(0, "你"), (1, "好"), (2, "好")] {
            let mut s = Session::new(&fixture());
            s.read_only = mode == 0;
            s.manual_privacy = mode == 1;
            s.no_learning = mode == 2;
            type_in(&mut s, "ni");
            assert!(key(&mut s, Key::Menu(None)).handled);
            assert_eq!(s.menu.as_ref().unwrap().labels().count(), 1);
            type_in(&mut s, "hao");
            assert!(key(&mut s, Key::Menu(None)).handled);
            let labels: Vec<_> = s.menu.as_ref().unwrap().labels().collect();
            assert_eq!(labels.len(), 4);
            assert_eq!(labels[2], tr!("Edit word · Shift+←"));
            assert_eq!(labels[3], tr!("Plain text · Shift+Enter"));
            let a = key(&mut s, Key::Char(if mode == 0 { '1' } else { '2' }));
            assert_eq!(a.commit.as_deref(), Some(expected));
            assert!(a.edit.is_none() && a.learned.is_empty());
        }
        let mut s = Session::new(&fixture());
        type_in(&mut s, "ni");
        key(&mut s, Key::Menu(None));
        type_in(&mut s, "hao");
        assert!(s.menu.is_none());
        assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("你好"));
    }

    #[test]
    fn preferences_do_not_propagate_from_prefix_or_suffix_to_sentence() {
        use crate::engine::learning::{Preference, preference_key, word_key};
        let mut snap = fixture();
        let personal = Arc::make_mut(&mut snap.personal);
        let prefs = Arc::make_mut(&mut personal.prefs);
        for (raw, text) in [("ni", "泥"), ("hao", "号")] {
            prefs.insert(
                preference_key("full", raw, &word_key(text, raw)),
                Preference::Pin(0),
            );
        }
        let mut s = Session::new(&snap);
        type_in(&mut s, "ni");
        assert_eq!(first(&s)[0], "泥");
        type_in(&mut s, "hao");
        assert_eq!(first(&s)[0], "你好");
        for _ in 0..3 {
            key(&mut s, Key::Backspace);
        }
        assert_eq!(first(&s)[0], "泥");
        key(&mut s, Key::Escape);
        type_in(&mut s, "hao");
        assert_eq!(first(&s)[0], "号");
    }

    #[test]
    fn shortcut_phrases_preferences_and_privacy() {
        use crate::engine::learning::{Preference, preference_key, word_key};
        let mut snap = fixture();
        let personal = Arc::make_mut(&mut snap.personal);
        Arc::make_mut(&mut personal.prefs).insert(
            preference_key("full", "nihao", &word_key("你好", "ni hao")),
            Preference::Hide,
        );
        Arc::make_mut(&mut personal.prefs).insert(
            preference_key("full", "ni", &word_key("泥", "ni")),
            Preference::Pin(0),
        );
        Arc::make_mut(&mut personal.phrases)
            .insert("qm".into(), vec!["签名一".into(), "签名二".into()]);
        let mut s = Session::new(&snap);
        type_in(&mut s, "ni");
        assert_eq!(first(&s)[0], "泥");
        type_in(&mut s, "hao");
        assert!(s.candidates.iter().all(|x| x.text != "你好"));
        s.set_content(false, true);
        type_in(&mut s, "nihao");
        assert_eq!(first(&s)[0], "你好");
        assert!(key(&mut s, Key::Space).learned.is_empty());
        type_in(&mut s, "qm");
        assert!(!first(&s).contains(&"签名一"));
        s.set_content(false, false);
        type_in(&mut s, "qm");
        assert_eq!(&first(&s)[..2], ["签名一", "签名二"]);
        let result = key(&mut s, Key::Char('2'));
        assert_eq!(result.commit.as_deref(), Some("签名二"));
        assert!(result.learned.is_empty());
    }

    #[test]
    fn held_shortcuts_app_rules_and_snapshot_updates() {
        let mut snap = fixture();
        let mut s = Session::new(&snap);
        s.handle(Key::ShiftDown, 0, 1, &snap);
        s.handle(Key::ShiftUp, 0, 550, &snap);
        assert_eq!(s.mode, Mode::Chinese);
        for (key, mods) in [('c', 2), ('r', 2), ('V', 3), ('x', 4), ('h', 8)] {
            assert!(!s.handle(Key::Char(key), mods, 1000, &snap).handled);
        }
        type_in(&mut s, "nihao");
        let previous = first(&s).into_iter().map(str::to_owned).collect::<Vec<_>>();
        snap.revision += 1;
        Arc::make_mut(&mut snap.config).page_size = 9;
        s.update(&snap);
        assert_eq!(s.page_size(), 5);
        assert_eq!(first(&s), previous);
        assert_eq!(
            s.handle(Key::Space, 0, 5, &snap).commit.as_deref(),
            Some("你好")
        );
        s.update(&snap);
        assert_eq!(s.page_size(), 9);
        type_in(&mut s, "nihao");
        snap.revision += 1;
        Arc::make_mut(&mut snap.config).privacy = true;
        s.update(&snap);
        assert!(!s.composing());
        let cfg = Arc::make_mut(&mut snap.config);
        cfg.privacy = false;
        cfg.remember = true;
        cfg.developer_preset = true;
        cfg.surrounding = true;
        cfg.apps.insert(
            "editor".into(),
            config::AppRule {
                mode: Some(Mode::Bypass),
                disable_learning: true,
            },
        );
        s.focus(Some("editor".into()), Some(Mode::Chinese), &snap);
        assert!(!key(&mut s, Key::Char('n')).handled);
        assert!(s.can_switch_mode());
        s.toggle("mode", 2);
        assert_eq!(s.mode, Mode::Chinese);
        type_in(&mut s, "nihao");
        snap.revision += 1;
        s.update(&snap);
        assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("你好"));
        s.set_content(true, false);
        assert!(!s.can_switch_mode());
        s.set_content(false, false);
        s.focus(Some("code".into()), None, &snap);
        assert_eq!(s.mode, Mode::English);
        s.focus(Some("code".into()), Some(Mode::Chinese), &snap);
        assert_eq!(s.mode, Mode::Chinese);
        snap.revision += 1;
        Arc::make_mut(&mut snap.config).apps.insert(
            "code".into(),
            config::AppRule {
                mode: None,
                disable_learning: true,
            },
        );
        s.update(&snap);
        assert!(s.no_learning);
        assert_eq!(s.mode, Mode::Chinese);
        s.focus(None, Some(Mode::English), &snap);
        assert_eq!(s.mode, Mode::Chinese);
        s.set_context(&"甲".repeat(100));
        assert_eq!(s.context.chars().count(), 64);
        s.set_content(false, true);
        assert!(s.context.is_empty());
        s.set_context("meant to be ignored");
        assert!(s.context.is_empty());
    }

    #[test]
    fn passthrough_never_accepts_surrounding_text() {
        let mut snap = fixture();
        let mut s = Session::new(&snap);
        assert!(!s.accepts_context());
        Arc::make_mut(&mut snap.config).surrounding = true;
        s.focus(None, None, &snap);
        assert!(s.accepts_context());
        s.set_context("surrounding text");
        Arc::make_mut(&mut snap.config).enabled = false;
        snap.revision += 1;
        s.update(&snap);
        assert!(s.context.is_empty());
        assert!(!s.accepts_context());
        Arc::make_mut(&mut snap.config).enabled = true;
        snap.resources = None;
        snap.revision += 1;
        s.update(&snap);
        assert!(!s.accepts_context());
        s.set_context("no dictionary available");
        assert!(s.context.is_empty());
    }

    #[test]
    fn compact_paging_uses_the_same_pages_and_selection_as_page_keys() {
        let snap = fixture();
        let mut s = Session::new(&snap);
        for c in ['-', '='] {
            assert!(!key(&mut s, Key::Char(c)).handled);
        }
        type_in(&mut s, "ni");
        let expected = s.candidates[s.page_size()].text.clone();
        for (k, page) in [
            (Key::Char('='), 1),
            (Key::PageUp, 0),
            (Key::PageDown, 1),
            (Key::Char('-'), 0),
            (Key::Char('='), 1),
        ] {
            let result = key(&mut s, k);
            assert!(result.handled && result.commit.is_none());
            assert_eq!(s.page(), page);
            assert_eq!(s.preedit(), ("ni".into(), 2));
        }
        assert!(!s.handle(Key::Char('-'), 2, 2000, &snap).handled);
        assert_eq!(s.page(), 1);
        assert_eq!(key(&mut s, Key::Char('1')).commit, Some(expected));

        type_in(&mut s, "ni");
        s.highlight = s.candidates.len() - 1;
        let last = s.highlight;
        assert!(key(&mut s, Key::Char('=')).commit.is_none());
        assert_eq!(s.highlight, last);
    }

    #[test]
    fn extra_keys_switch_as_a_pair_without_replacing_primary_shortcuts() {
        use config::PageKeys;
        for pair in [PageKeys::Brackets, PageKeys::CommaPeriod, PageKeys::Off] {
            let mut snap = fixture();
            Arc::make_mut(&mut snap.config).page_keys = Some(pair);
            let mut s = Session::new(&snap);
            type_in(&mut s, "ni");
            if let Some((prev, next)) = pair.pair() {
                assert!(key(&mut s, Key::Char(next)).commit.is_none());
                assert_eq!(s.page(), 1);
                assert!(key(&mut s, Key::Char(prev)).commit.is_none());
                assert_eq!(s.page(), 0);
            }
            assert!(key(&mut s, Key::PageDown).handled);
            assert_eq!(s.page(), 1);
            assert!(key(&mut s, Key::PageUp).handled);
            assert_eq!(s.page(), 0);
            assert_eq!(key(&mut s, Key::Char('=')).commit.as_deref(), Some("你="));
        }
    }

    #[test]
    fn punctuation_paging_preserves_first_page_commas_and_addresses() {
        let mut snap = fixture();
        let cfg = Arc::make_mut(&mut snap.config);
        cfg.page_keys = Some(config::PageKeys::CommaPeriod);
        cfg.page_size = 3;
        let mut s = Session::new(&snap);
        type_in(&mut s, "nh");
        let expected = s.candidates[s.page_size()].text.clone();
        assert!(key(&mut s, Key::Char('.')).commit.is_none());
        assert_eq!(s.page(), 1);
        assert_eq!(key(&mut s, Key::Char('1')).commit, Some(expected));
        key(&mut s, Key::Escape);
        type_in(&mut s, "ni");
        assert_eq!(key(&mut s, Key::Char(',')).commit.as_deref(), Some("你，"));
        for raw in [
            "example.com",
            "foo.dev",
            "Dev.Team12@example.org",
            "dev@example.com",
            "https://example.com/a-b?x=y",
        ] {
            type_in(&mut s, raw);
            assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some(raw));
        }
    }

    #[test]
    fn explicit_paging_replaces_compact_defaults() {
        let mut snap = fixture();
        let map = &mut Arc::make_mut(&mut snap.config).shortcuts;
        map.insert("page_up".into(), "Off".into());
        map.insert("page_down".into(), "]".into());
        let mut s = Session::new(&snap);
        type_in(&mut s, "ni");
        assert!(key(&mut s, Key::Char(']')).handled);
        assert_eq!(s.page(), 1);
        type_in(&mut s, "-test");
        assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some("ni-test"));
        type_in(&mut s, "ni");
        assert_eq!(key(&mut s, Key::Char('=')).commit.as_deref(), Some("你="));
    }

    #[test]
    fn configured_paging_does_not_consume_idle_keys_or_panel_actions() {
        let mut snap = fixture();
        let c = Arc::make_mut(&mut snap.config);
        c.shortcuts.insert("page_up".into(), "Off".into());
        c.shortcuts.insert("page_down".into(), "=".into());
        let mut s = Session::new(&snap);
        assert!(!key(&mut s, Key::Char('=')).handled);
        type_in(&mut s, "ni");
        assert!(!key(&mut s, Key::PageDown).handled);
        assert_eq!(s.page(), 0);
        assert!(key(&mut s, Key::Char('=')).handled);
        assert_eq!(s.page(), 1);
        assert!(!key(&mut s, Key::PageUp).handled);
        assert!(key(&mut s, Key::PanelPageUp).handled);
        assert_eq!(s.page(), 0);
        key(&mut s, Key::PanelPageDown);
        assert_eq!(s.page(), 1);
        key(&mut s, Key::Escape);
        type_in(&mut s, "https://example.com/?x=y");
        assert_eq!(
            key(&mut s, Key::Enter).commit.as_deref(),
            Some("https://example.com/?x=y")
        );
    }

    #[test]
    fn width_shortcut_does_not_trigger_shift_or_change_defaults() {
        let mut snap = fixture();
        Arc::make_mut(&mut snap.config)
            .shortcuts
            .insert("full_width".into(), "Shift+Space".into());
        let mut s = Session::new(&snap);
        s.handle(Key::ShiftDown, 0, 20, &snap);
        assert!(s.handle(Key::Space, 1, 40, &snap).mode_changed);
        s.handle(Key::ShiftUp, 1, 80, &snap);
        assert_eq!(s.mode, Mode::Chinese);
        assert!(s.full_width && !s.config().full_width);
        assert_eq!(key(&mut s, Key::Char('1')).commit.as_deref(), Some("１"));
        assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("　"));
        type_in(&mut s, "ni");
        assert!(key(&mut s, Key::Space).commit.is_some());
        s.focus(None, None, &snap);
        assert!(!s.full_width);
    }

    #[test]
    fn punctuation_navigation_and_completion() {
        let mut snap = fixture();
        let mut s = Session::new(&snap);
        type_in(&mut s, "nihao");
        assert_eq!(
            key(&mut s, Key::Char(',')).commit.as_deref(),
            Some("你好，")
        );
        type_in(&mut s, "ni");
        let n = s.candidates.len();
        assert!(n > s.page_size());
        key(&mut s, Key::Char('9'));
        assert_eq!(s.highlight, 0);
        key(&mut s, Key::PageUp);
        assert_eq!(s.highlight, 0);
        key(&mut s, Key::PageDown);
        let expected = s.candidates[5].text.clone();
        assert_eq!(key(&mut s, Key::Char('1')).commit, Some(expected));
        type_in(&mut s, "nihao");
        key(&mut s, Key::Home);
        key(&mut s, Key::Delete);
        assert_eq!(s.preedit(), ("ihao".to_string(), 0));
        key(&mut s, Key::End);
        assert_eq!(s.preedit().1, 4);
        key(&mut s, Key::Escape);
        Arc::make_mut(&mut snap.config).completion = true;
        snap.resources = Some(Arc::new(
            crate::engine::Resources::load(
                &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
                &snap.config,
            )
            .unwrap(),
        ));
        s.update(&snap);
        type_in(&mut s, "nih");
        let i = s
            .candidates
            .iter()
            .position(|c| c.kind == Kind::Completion)
            .unwrap();
        let expected = s.candidates[i].text.clone();
        let before = s.preedit();
        assert_eq!(s.confirm(i, "", 0, false).commit, None);
        assert_eq!(s.preedit(), before);
        s.highlight = i;
        let choice = i % s.page_size();
        assert_eq!(key(&mut s, Key::Click(choice)).commit, Some(expected));
    }

    #[test]
    fn smart_punctuation_is_local_to_the_field_and_respects_spelling() {
        let snap = fixture();
        let mut s = Session::new(&snap);
        for (c, expected) in [('"', "“"), ('\'', "‘")] {
            assert_eq!(key(&mut s, Key::Char(c)).commit.as_deref(), Some(expected));
        }
        type_in(&mut s, "ti'an");
        assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("提案"));
        assert_eq!(key(&mut s, Key::Char('\'')).commit.as_deref(), Some("’"));
        type_in(&mut s, "nihao");
        assert_eq!(
            shifted(&mut s, Key::Char('"')).commit.as_deref(),
            Some("你好”")
        );
        for (c, expected) in [('^', "……"), ('_', "——"), ('"', "“")] {
            assert_eq!(
                shifted(&mut s, Key::Char(c)).commit.as_deref(),
                Some(expected)
            );
        }
        s.blur();
        s.focus(None, None, &snap);
        type_in(&mut s, "nihao");
        s.highlight = s.candidates.iter().position(|c| c.end == 2).unwrap();
        assert!(key(&mut s, Key::Char('"')).commit.is_none());
        assert!(s.composing());
        key(&mut s, Key::Escape);
        assert_eq!(key(&mut s, Key::Char('"')).commit.as_deref(), Some("“"));
        for raw in [
            "user_name",
            "/doc/a^b",
            "https://example.org/a'b",
            "git-branch_\"1\"",
        ] {
            type_in(&mut s, raw);
            assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some(raw));
        }
        assert_eq!(key(&mut s, Key::Char('"')).commit.as_deref(), Some("”"));
        s.toggle("punctuation", 2);
        for c in ['"', '\'', '^', '_'] {
            assert!(!key(&mut s, Key::Char(c)).handled);
        }
    }

    #[test]
    fn quotes_span_mode_switches_in_the_same_paragraph() {
        let mut s = Session::new(&fixture());
        for newline in [false, true] {
            s.reset();
            assert_eq!(shifted(&mut s, Key::Char('"')).commit.as_deref(), Some("“"));
            s.toggle("mode", 2);
            assert!(!key(&mut s, Key::Char('Q')).handled);
            if newline {
                assert!(!key(&mut s, Key::Enter).handled);
            }
            s.toggle("mode", 3);
            assert_eq!(
                shifted(&mut s, Key::Char('"')).commit.as_deref(),
                Some(if newline { "“" } else { "”" })
            );
        }
    }

    #[test]
    fn punctuation_after_commit_and_explicit_separator_unlock() {
        let mut s = Session::new(&fixture());
        type_in(&mut s, "nihao");
        assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("你好"));
        assert_eq!(key(&mut s, Key::Char('.')).commit.as_deref(), Some("。"));
        type_in(&mut s, "ni'hao");
        let index = s
            .candidates
            .iter()
            .position(|c| c.text == "你" && c.end == 2)
            .unwrap();
        s.highlight = index;
        assert!(key(&mut s, Key::Space).commit.is_none());
        assert_eq!(s.preedit().0, "你hao");
        assert_eq!(key(&mut s, Key::Enter).commit.as_deref(), Some("ni'hao"));
        type_in(&mut s, "ni'hao");
        s.highlight = index;
        key(&mut s, Key::Space);
        key(&mut s, Key::Home);
        key(&mut s, Key::Backspace);
        assert_eq!(s.preedit().0, "ni'hao");
    }

    #[test]
    fn spelling_and_word_specific_traditional_output() {
        let mut snap = fixture();
        let cfg = Arc::make_mut(&mut snap.config);
        cfg.traditional = true;
        cfg.spellings.insert("q7".into(), "Quills7".into());
        let mut s = Session::new(&snap);
        for (input, expected) in [
            ("q7", "Quills7"),
            ("toufa", "頭髮"),
            ("fazhan", "發展"),
            ("huanghou", "皇后"),
            ("yihou", "以後"),
        ] {
            type_in(&mut s, input);
            assert_eq!(first(&s)[0], expected);
            if input == "q7" {
                assert!(first(&s).contains(&input));
            }
            assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some(expected));
        }
    }

    #[test]
    fn double_pinyin_and_literal_triggers() {
        use crate::engine::{
            Resources,
            dictionary::{Entry, Lexicon},
            pinyin,
        };
        let entries = [
            Entry {
                text: "你好",
                py: "ni hao",
                traditional: "",
                weight: 100,
            },
            Entry {
                text: "巴士",
                py: "ba shi",
                traditional: "",
                weight: 100,
            },
        ];
        for scheme in [
            Scheme::Xiaohe,
            Scheme::Ziranma,
            Scheme::Microsoft,
            Scheme::Custom,
        ] {
            let mut cfg = config::Config {
                scheme,
                ..Default::default()
            };
            if scheme == Scheme::Custom {
                cfg.keymap.insert("hao".into(), "oz".into());
                cfg.validate().unwrap();
            }
            let res = Resources {
                base: Lexicon::personal(&entries, &cfg).unwrap(),
                developer: None,
                domains: vec![],
                model: Arc::default(),
                reranker: None,
            };
            let mut snap = Snapshot::new(cfg, Some(res));
            Arc::make_mut(&mut Arc::make_mut(&mut snap.personal).phrases)
                .insert("qmd".into(), vec!["签名档".into()]);
            let mut s = Session::new(&snap);
            for entry in entries {
                let code: String = entry
                    .py
                    .split(' ')
                    .map(|py| pinyin::double(py, &snap.config))
                    .collect();
                type_in(&mut s, &code);
                assert_eq!(
                    s.display_preedit().text,
                    format!("{} {}", &code[..2], &code[2..])
                );
                assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some(entry.text));
            }
            type_in(&mut s, "qmd");
            assert_eq!(key(&mut s, Key::Space).commit.as_deref(), Some("签名档"));
        }
    }

    #[test]
    fn learned_rank_after_five_commits() {
        let mut snap = fixture();
        let mut s = Session::new(&snap);
        type_in(&mut s, "ni");
        let target = s.candidates[3].text.clone();
        for _ in 0..5 {
            let index = s.candidates.iter().position(|v| v.text == target).unwrap();
            let result = key(&mut s, Key::Click(index));
            Arc::make_mut(&mut snap.personal).learn(&result.learned, 2, &snap.config);
            s.update(&snap);
            type_in(&mut s, "ni");
        }
        assert!(first(&s)[..3].contains(&target.as_str()));
    }
}
