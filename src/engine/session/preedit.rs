//! The decoder and committed text always use the original ASCII buffer.
//! Insert visual separators only where a dictionary reading matches the keys.
use super::{Action, Conversion, Key, Kind, Session};
use crate::{
    config::Scheme,
    engine::pinyin::{double, is_han},
};
use std::ops::Range;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Preedit {
    pub text: String,
    pub cursor: usize,
    pub underline: Range<usize>,
}

impl Session {
    // Follow the first reading even while paging through alternatives. A
    // candidate selection should never move the caret or reflow the spelling.
    fn syllables(&self) -> Option<Vec<usize>> {
        if self.conversion != Conversion::Pinyin || self.revision.is_some() {
            return None;
        }
        let reading = self.candidates.first()?;
        if !matches!(reading.kind, Kind::Exact | Kind::Abbreviated)
            || reading.end != self.input.len()
            || !reading.text.chars().all(is_han)
        {
            return None;
        }
        let mut edges = vec![0];
        let mut rest = self.input.as_str();
        for key in &reading.keys {
            let (_, py) = key.split_once('\t')?;
            for syllable in py.split(' ') {
                let encoded;
                let code = if self.config().scheme == Scheme::Full {
                    syllable
                } else {
                    encoded = double(syllable, self.config());
                    &encoded
                };
                rest = match rest.strip_prefix(code) {
                    Some(tail) => tail,
                    None if reading.kind == Kind::Abbreviated => {
                        rest.strip_prefix(code.get(..1)?)?
                    }
                    None => return None,
                };
                rest = rest.strip_prefix('\'').unwrap_or(rest);
                edges.push(self.input.len() - rest.len());
            }
        }
        (rest.is_empty() && edges.len() > 1).then_some(edges)
    }

    pub fn display_preedit(&self) -> Preedit {
        let Some(edges) = self.syllables().filter(|e| e.len() > 2) else {
            let (text, cursor) = self.preedit();
            return Preedit {
                text,
                cursor,
                underline: self.pending_range(),
            };
        };
        let mut text = self.selected();
        let prefix = text.chars().count();
        let mut cursor = prefix + self.cursor;
        let mut pos = prefix;
        let mut underline = prefix..prefix;
        for span in edges.windows(2) {
            let (start, end) = (span[0], span[1]);
            if start > 0 && !self.input[..start].ends_with('\'') {
                text.push(' ');
                pos += 1;
                cursor += usize::from(start <= self.cursor);
            }
            let part = &self.input[start..end];
            if (start..end).contains(&self.cursor) {
                underline = pos..pos + part.trim_end_matches('\'').len();
            }
            text.push_str(part);
            pos += part.len();
        }
        if self.cursor == self.input.len() {
            underline = prefix..pos;
        }
        Preedit {
            text,
            cursor,
            underline,
        }
    }

    pub(super) fn edit_syllable(&mut self, key: Key, now: u64) -> Option<Action> {
        if !matches!(key, Key::Up | Key::Down | Key::Backspace | Key::Delete) {
            return None;
        }
        let edges = self.syllables()?;
        // Both sides of an explicit separator refer to the same break
        // when deleting. Don't leave an orphan or delete only the apostrophe.
        let deleting = matches!(key, Key::Backspace | Key::Delete);
        let cursor =
            self.cursor + usize::from(deleting && self.input[self.cursor..].starts_with('\''));
        let next = if matches!(key, Key::Up | Key::Backspace) {
            edges.into_iter().rev().find(|&end| end < cursor)
        } else {
            edges.into_iter().find(|&end| end > cursor)
        };
        if let Some(next) = next {
            if deleting {
                let mut start = next.min(cursor);
                let end = next.max(cursor);
                // Removing the final syllable also removes its separator.
                if end == self.input.len() && self.input[..start].ends_with('\'') {
                    start -= 1;
                }
                self.input.drain(start..end);
                self.cursor = start;
                self.refresh(now);
            } else {
                self.cursor = next;
            }
        }
        Some(Action::consumed())
    }
}
