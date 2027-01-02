//! Short-lived evidence belongs to the focused field. Neither the text
//! preceding the cursor nor the sequence of keystrokes is sent to the writer.
use super::{Conversion, Kind, Session};
use crate::engine::{
    decoder::last_two,
    learning::{Preference, joined_key, preference_key, word_key},
    pinyin::{double, is_han},
};
use std::{
    collections::VecDeque,
    hash::{BuildHasher, RandomState},
    sync::Arc,
};

#[derive(Default)]
pub(super) struct Recent {
    hash: RandomState,
    assemblies: VecDeque<u64>,
    choices: VecDeque<(u64, Arc<str>)>,
    active: Option<u64>,
}

impl Session {
    pub(super) fn adapt(&mut self, prefix: &str) {
        self.recent.active = None;
        if !self.config().learning
            || !self.personal_writable()
            || self.conversion != Conversion::Pinyin
            || self.input.is_empty()
            || !prefix.ends_with(is_han)
            || self.input.len() > 24
        {
            return;
        }
        // Capture the same context used to display these choices. A late
        // surrounding-text update must not relabel an earlier selection.
        let id =
            self.recent
                .hash
                .hash_one((last_two(prefix), self.config().scheme.name(), &self.input));
        self.recent.active = Some(id);
        let Some((_, key)) = self.recent.choices.iter().find(|(k, _)| *k == id) else {
            return;
        };
        let Some(index) = self.candidates.iter().position(|c| {
            c.end == self.input.len() && matches!(c.keys.as_slice(), [only] if only == key)
        }) else {
            return;
        };
        if index == 0 || self.candidates[0].keys.is_empty() {
            return;
        }
        let prefs = &self.snapshot.personal.prefs;
        let pref = |key: &str| {
            prefs.get(&preference_key(
                self.config().scheme.name(),
                &self.input,
                key,
            ))
        };
        if matches!(pref(key), Some(Preference::Demote | Preference::Hide)) {
            return;
        }
        // Explicit pins, phrases and developer spellings take precedence.
        if self.candidates[..index].iter().any(|c| {
            c.preference_key()
                .is_none_or(|k| matches!(pref(&k), Some(Preference::Pin(_))))
        }) {
            return;
        }
        self.candidates[..=index].rotate_right(1);
    }

    pub(super) fn confirmed_words(&mut self) -> Vec<String> {
        let stats = &self.snapshot.personal.stats;
        let mut keys = self
            .locked
            .iter()
            .flat_map(|l| &l.choice.keys)
            .map(|k| stats.usage_key(k))
            .collect::<Vec<_>>();
        if let Some(id) = self.recent.active.take()
            && let Some(last) = self.locked.last()
            && let [key] = last.choice.keys.as_slice()
            && matches!(last.choice.kind, Kind::Exact | Kind::Abbreviated)
            && last.choice.text.chars().all(is_han)
            && last.choice.text.chars().count() <= 4
            && self
                .candidates
                .first()
                .is_some_and(|first| first.text != last.choice.text)
        {
            self.recent.choices.retain(|(k, _)| *k != id);
            self.recent.choices.push_front((id, key.clone()));
            self.recent.choices.truncate(32);
        }
        if let Some(word) = self.assembled_word() {
            let id = self.recent.hash.hash_one(&word);
            if stats.get(&word).is_some() || self.recent.assemblies.contains(&id) {
                keys.push(word);
                self.recent.assemblies.retain(|&key| key != id);
            } else {
                self.recent.assemblies.push_front(id);
                self.recent.assemblies.truncate(32);
            }
        }
        keys
    }

    fn assembled_word(&self) -> Option<String> {
        if !(2..=4).contains(&self.locked.len()) {
            return None;
        }
        let mut text = String::new();
        let mut reading = String::new();
        for part in &self.locked {
            let c = &part.choice;
            let [key] = c.keys.as_slice() else {
                return None;
            };
            let (word, py) = key.split_once('\t')?;
            if !matches!(c.kind, Kind::Exact | Kind::Abbreviated)
                || !word.chars().all(is_han)
                || word.chars().count() != py.split(' ').count()
                || matches!(
                    word,
                    "的" | "地"
                        | "得"
                        | "了"
                        | "吗"
                        | "吧"
                        | "呢"
                        | "我"
                        | "你"
                        | "他"
                        | "她"
                        | "是"
                        | "在"
                )
            {
                return None;
            }
            text.push_str(word);
            if !reading.is_empty() {
                reading.push(' ');
            }
            reading.push_str(py);
        }
        if text.chars().count() > 4 {
            return None;
        }
        self.new_word(&text, &reading)
            .then(|| joined_key(&word_key(&text, &reading)))
    }

    // A deliberate save can include a longer name or a function word.
    // Use the dictionary readings of the selected parts, never the raw
    // keystrokes (which may be initials, a typo or double Pinyin).
    pub(super) fn combined_word(&self, target: usize) -> Option<(String, String)> {
        let last = self.candidates.get(target)?;
        if self.locked.is_empty()
            || last.end != self.input.len()
            || self.revision.is_some()
            || self.conversion != Conversion::Pinyin
        {
            return None;
        }
        let mut text = String::new();
        let mut reading = String::new();
        for part in self.locked.iter().map(|p| &p.choice).chain([last]) {
            let key = part.preference_key()?;
            let (word, py) = key.split_once('\t')?;
            if !part.text.chars().all(is_han) || !part.has_character_readings() {
                return None;
            }
            text.push_str(word);
            if !reading.is_empty() {
                reading.push(' ');
            }
            reading.push_str(py);
        }
        (text.chars().count() <= 16 && reading.len() <= 128 && self.new_word(&text, &reading))
            .then_some((text, reading))
    }

    fn new_word(&self, text: &str, reading: &str) -> bool {
        let Some(res) = &self.snapshot.resources else {
            return false;
        };
        let code = reading
            .split(' ')
            .map(|s| double(s, self.config()))
            .collect::<String>();
        ![&res.base, &self.snapshot.personal.words]
            .into_iter()
            .chain(res.domains.iter().map(|(_, dict)| dict))
            .any(|dict| {
                dict.codes.get(&code).is_some_and(|ids| {
                    ids.iter().any(|&id| {
                        let e = dict.entry(id);
                        e.text == text && e.py == reading
                    })
                })
            })
    }
}
