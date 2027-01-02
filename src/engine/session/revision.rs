//! Edit one word of a complete conversion inside the native lookup table.
//! The original input, incremental decoder and locked prefix stay intact.
use super::{Action, Candidate, Conversion, Key, Kind, Session};
use crate::engine::{
    decoder::{Decoder, last_two},
    learning::word_key,
    pinyin::{double, is_han},
    ranking::Ranker,
};
use std::{mem, ops::Range};

pub(super) struct Revision {
    original: Vec<Candidate>,
    highlight: usize,
    words: Vec<Candidate>,
    index: usize,
    spelling: Option<Spelling>,
}

#[derive(Default)]
struct Spelling {
    code: String,
    cursor: usize,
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

    pub(super) fn preview(&self, text: &mut String, current: Option<&Candidate>) {
        for (i, word) in self.words.iter().enumerate() {
            text.push_str(if i == self.index {
                self.spelling
                    .as_ref()
                    .map_or_else(|| current.map_or(&word.text, |c| &c.text), |s| &s.code)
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
        let active = self
            .spelling
            .as_ref()
            .map_or(&self.words[self.index].text, |s| &s.code);
        start..start + active.chars().count()
    }

    pub(super) fn caret(&self, range: Range<usize>) -> usize {
        self.spelling
            .as_ref()
            .map_or(range.end, |s| range.start + s.cursor)
    }

    // Keep both the displayed and dictionary forms when splitting traditional text.
    fn split(&mut self, from_end: bool) {
        let word = &self.words[self.index];
        let key = word.preference_key().unwrap();
        let (text, reading) = key.split_once('\t').unwrap();
        let characters = word
            .text
            .chars()
            .zip(text.chars().zip(reading.split(' ')))
            .map(|(shown, (han, py))| Candidate {
                text: shown.to_string(),
                keys: vec![word_key(&han.to_string(), py).into()],
                ..word.clone()
            })
            .collect::<Vec<_>>();
        let count = characters.len();
        self.words.splice(self.index..=self.index, characters);
        if from_end {
            self.index += count - 1;
        }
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
            || c.text.chars().nth(1).is_none()
            || !c.text.chars().all(is_han)
        {
            return false;
        }
        c.has_character_readings()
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
            spelling: None,
        });
        self.revision_choices(now);
    }

    fn revision_decode(&self, code: &str, now: u64) -> Vec<Candidate> {
        let edit = self.revision.as_ref().unwrap();
        let mut prefix = if self.locked.is_empty() {
            self.context.clone()
        } else {
            self.selected()
        };
        for word in &edit.words[..edit.index] {
            prefix.push_str(&word.text);
        }
        Decoder::default().decode(
            code,
            &prefix,
            &self.conversion_snapshot(),
            self.private(),
            now,
        )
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
        let mut choices = self.revision_decode(&code, now);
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
            let snap = &self.snapshot;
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
        self.hint = Some(if word.text.chars().nth(1).is_some() {
            tr!("Shift+← / → split · Shift+Backspace retype · Esc back")
        } else {
            tr!("← → word · ↑ ↓ preview · Space to insert · Esc to go back")
        });
    }

    fn respell(&mut self, now: u64) {
        let edit = self.revision.as_ref().unwrap();
        let code = &edit.spelling.as_ref().unwrap().code;
        let mut choices = if code.is_empty() {
            Vec::new()
        } else {
            self.revision_decode(code, now)
        };
        choices.retain(|c| {
            c.end == code.len()
                && c.text.chars().all(is_han)
                && c.has_character_readings()
                && !matches!(c.kind, Kind::Completion | Kind::Literal)
        });
        self.candidates = choices;
        self.highlight = 0;
        self.hint = Some(if self.candidates.is_empty() {
            tr!("Retype this word · ' separates syllables · Esc back")
        } else {
            tr!("Shift+← / → keep and move · Space to insert · Esc back")
        });
    }

    fn spelling_key(&mut self, key: Key, now: u64) -> Option<Action> {
        let edit = self.revision.as_mut().unwrap();
        let Spelling { code, cursor } = edit.spelling.as_mut().unwrap();
        match key {
            Key::Char(c)
                if c.is_ascii_alphabetic()
                    || c == '\''
                    || (c == ';' && self.snapshot.config.scheme.uses_semicolon()) =>
            {
                if code.len() >= 128 {
                    self.hint = Some(tr!("Confirm the current input first"));
                    return Some(Action::consumed());
                }
                code.insert(*cursor, c.to_ascii_lowercase());
                *cursor += 1;
            }
            Key::Backspace if *cursor > 0 => {
                *cursor -= 1;
                code.remove(*cursor);
            }
            Key::Delete if *cursor < code.len() => {
                code.remove(*cursor);
            }
            Key::Home | Key::End | Key::Left | Key::Right | Key::Delete => {
                *cursor = match key {
                    Key::Home => 0,
                    Key::End => code.len(),
                    Key::Left => cursor.saturating_sub(1),
                    Key::Right => (*cursor + 1).min(code.len()),
                    _ => *cursor,
                };
                return Some(Action::consumed());
            }
            Key::Backspace if !code.is_empty() => return Some(Action::consumed()),
            Key::Escape | Key::Backspace | Key::Menu(_) => {
                edit.spelling = None;
                self.revision_choices(now);
                return Some(Action::consumed());
            }
            Key::Char('1'..='9') | Key::Space if self.candidates.is_empty() => {
                return Some(Action::consumed());
            }
            _ => return None,
        }
        self.respell(now);
        Some(Action::consumed())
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
        let edit = self.revision.as_mut().unwrap();
        if edit.spelling.is_some() {
            if mods == 1 && matches!(key, Key::Left | Key::Right) {
                if let Some(choice) = self.candidates.get(self.highlight) {
                    edit.words[edit.index] = choice.clone();
                    edit.spelling = None;
                    edit.index = if key == Key::Left {
                        edit.index.saturating_sub(1)
                    } else {
                        (edit.index + 1).min(edit.words.len() - 1)
                    };
                    self.revision_choices(now);
                }
                return Some(Action::consumed());
            }
            return self.spelling_key(key, now);
        }
        if mods == 1 && key == Key::Backspace {
            edit.words[edit.index] = self.candidates[self.highlight].clone();
            edit.spelling = Some(Spelling::default());
            self.respell(now);
            return Some(Action::consumed());
        }
        if mods == 1
            && matches!(key, Key::Left | Key::Right)
            && self.candidates[self.highlight]
                .text
                .chars()
                .nth(1)
                .is_some()
        {
            edit.words[edit.index] = self.candidates[self.highlight].clone();
            edit.split(key == Key::Left);
            self.revision_choices(now);
            return Some(Action::consumed());
        }
        // Continuing accepts only deliberate edits. Opening the
        // editor and typing without a change still resumes the raw spelling.
        if matches!(key, Key::Char(c) if c.is_ascii_alphabetic()) {
            let mut preview = String::new();
            edit.preview(&mut preview, self.candidates.get(self.highlight));
            if preview != edit.original[edit.highlight].text || edit.highlight != 0 {
                let edit = self.revision.take().unwrap();
                let choice = edit.finish(self.candidates[self.highlight].clone(), self.input.len());
                self.lock_choice(choice);
                return None;
            }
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
