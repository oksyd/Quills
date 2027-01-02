//! Edit one word of a complete conversion inside the native lookup table.
//! The original input, incremental decoder and locked prefix stay intact.
use super::{Action, Candidate, Conversion, Key, Kind, Session};
use crate::engine::{
    decoder::{Decoder, last_two},
    pinyin::{double, is_han},
    ranking::Ranker,
};
use std::{mem, ops::Range};

pub(super) struct Revision {
    original: Vec<Candidate>,
    highlight: usize,
    words: Vec<Candidate>,
    index: usize,
}

impl Revision {
    pub(super) fn finish(mut self, choice: Candidate, end: usize) -> Candidate {
        self.words[self.index] = choice;
        let mut words = self.words.into_iter();
        let mut phrase = words.next().unwrap();
        for word in words {
            phrase.text.push_str(&word.text);
            phrase.keys.extend(word.keys);
        }
        phrase.end = end;
        phrase
    }

    pub(super) fn preview(&self, text: &mut String, current: &Candidate) {
        for (i, word) in self.words.iter().enumerate() {
            text.push_str(if i == self.index {
                &current.text
            } else {
                &word.text
            });
        }
    }

    pub(super) fn range(&self, prefix: usize) -> Range<usize> {
        let start = prefix
            + self.words[..self.index]
                .iter()
                .map(|w| w.text.chars().count())
                .sum::<usize>();
        start..start + self.words[self.index].text.chars().count()
    }
}

impl Session {
    pub(super) fn can_revise(&self, target: usize) -> bool {
        let Some(c) = self.candidates.get(target) else {
            return false;
        };
        if self.conversion != Conversion::Pinyin
            || self.saving.is_some()
            || c.end != self.input.len()
            || c.keys.len() < 2
            || !c.text.chars().all(is_han)
        {
            return false;
        }
        // The displayed traditional spelling can differ from dictionary
        // keys. Only split at known, one-syllable-per-character boundaries.
        let size = c.keys.iter().try_fold(0, |len, key| {
            let (text, py) = key.split_once('\t')?;
            let n = text.chars().count();
            (text.chars().all(is_han) && n == py.split(' ').count()).then_some(len + n)
        });
        size == Some(c.text.chars().count())
    }

    pub(super) fn start_revision(&mut self, target: usize, now: u64) {
        let phrase = &self.candidates[target];
        let mut chars = phrase.text.chars();
        let mut words = Vec::with_capacity(phrase.keys.len());
        let mut end = 0;
        let mut index = 0;
        for key in &phrase.keys {
            let (text, py) = key.split_once('\t').unwrap();
            if self.cursor > end {
                index = words.len();
            }
            for syllable in py.split(' ') {
                let code = double(syllable, self.config());
                end += if phrase.kind == Kind::Abbreviated
                    && !self
                        .input
                        .get(end..)
                        .is_some_and(|tail| tail.starts_with(&code))
                {
                    1
                } else {
                    code.len()
                };
                end += usize::from(self.input.as_bytes().get(end) == Some(&b'\''));
            }
            let shown = chars.by_ref().take(text.chars().count()).collect();
            words.push(Candidate {
                text: shown,
                keys: vec![key.clone()],
                kind: Kind::Exact,
                score: 0.,
                end: 0,
                topics: 0,
                composition_cost: 0.,
                fluency: None,
            });
        }
        if self.cursor == self.input.len() {
            index = words.len() - 1;
        }
        self.revision = Some(Revision {
            original: mem::take(&mut self.candidates),
            highlight: self.highlight,
            words,
            index,
        });
        self.revision_choices(now);
    }

    fn revision_choices(&mut self, now: u64) {
        let edit = self.revision.as_ref().unwrap();
        let word = &edit.words[edit.index];
        let key = word.preference_key().unwrap();
        let py = key.split_once('\t').unwrap().1;
        let code = py
            .split(' ')
            .map(|s| double(s, self.config()))
            .collect::<String>();
        let mut left = if self.locked.is_empty() {
            self.context.clone()
        } else {
            self.selected()
        };
        for w in &edit.words[..edit.index] {
            left.push_str(&w.text);
        }
        let snap = self.conversion_snapshot();
        let mut choices = Decoder::default().decode(&code, &left, &snap, self.private(), now);
        choices.retain(|c| {
            c.kind == Kind::Exact
                && c.end == code.len()
                && c.text != word.text
                && c.text.chars().all(is_han)
                && c.text.chars().count() == word.text.chars().count()
                && c.preference_key()
                    .is_some_and(|key| key.split_once('\t').is_some_and(|(_, p)| p == py))
        });
        if let Some(next) = edit.words.get(edit.index + 1) {
            let rank = Ranker {
                config: &snap.config,
                model: &snap.resources.as_ref().unwrap().model,
                personal: (!self.private()).then_some(&snap.personal),
                now,
            };
            for c in &mut choices {
                c.score += rank.context(last_two(&c.text), &next.text);
            }
            choices.sort_by(|a, b| b.score.total_cmp(&a.score));
        }
        // Keep the current word at position one when navigating without edits.
        choices.insert(0, word.clone());
        self.candidates = choices;
        self.highlight = 0;
        self.hint = Some(tr!(
            "← → word · ↑ ↓ preview · Space to insert · Esc to go back"
        ));
    }

    pub(super) fn revision_key(&mut self, key: Key, mods: u8, now: u64) -> Option<Action> {
        if self.revision.is_none() {
            if mods == 1 && matches!(key, Key::Left | Key::Right) && self.can_revise(self.highlight)
            {
                self.start_revision(self.highlight, now);
                return Some(Action::consumed());
            }
            return None;
        }
        match key {
            Key::Left | Key::Right | Key::Home | Key::End => {
                let edit = self.revision.as_mut().unwrap();
                let last = edit.words.len() - 1;
                let next = match key {
                    Key::Left => edit.index.saturating_sub(1),
                    Key::Right => (edit.index + 1).min(last),
                    Key::Home => 0,
                    _ => last,
                };
                if next != edit.index {
                    edit.words[edit.index] = self.candidates[self.highlight].clone();
                    edit.index = next;
                    self.revision_choices(now);
                }
            }
            // Selection, paging and punctuation use the normal handlers.
            Key::Char(c) if !c.is_ascii_alphabetic() && c != '\'' => return None,
            Key::Escape | Key::Backspace | Key::Menu(_) | Key::Char(_) | Key::Delete => {
                let edit = self.revision.take().unwrap();
                self.candidates = edit.original;
                self.highlight = edit.highlight;
                self.hint = None;
                if matches!(key, Key::Char(_) | Key::Delete) {
                    return None;
                }
            }
            _ => return None,
        }
        Some(Action::consumed())
    }
}
