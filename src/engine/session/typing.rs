//! Resolve symbols that can be input, punctuation or candidate commands.
use super::{Action, Conversion, Kind, Session, technical};
use crate::{
    config::{self, Scheme, ShortcutKey},
    engine::pinyin::is_han,
};

// A compact paging key may turn out to be part of a domain or assignment.
// Page immediately, and only restore the symbol if typing continues.
pub(super) enum PageMark {
    Period,
    Separator(usize),
    Equals(usize),
}

#[derive(Default)]
pub(super) struct NumberRun {
    digit: bool,
    fraction: bool,
}

#[derive(Default)]
pub(super) struct Quotes {
    double: bool,
    single: bool,
    pub(super) last: Option<char>,
}

impl Quotes {
    pub(super) fn flip(&mut self, quote: char) {
        if quote == '"' {
            self.double = !self.double;
        } else {
            self.single = !self.single;
        }
    }

    fn punctuation(&self, c: char) -> Option<&'static str> {
        Some(match c {
            '.' => "。",
            ':' => "：",
            '(' => "（",
            ')' => "）",
            '[' => "【",
            ']' => "】",
            '<' => "《",
            '>' => "》",
            '\\' => "、",
            '"' if self.double => "”",
            '"' => "“",
            '\'' if self.single => "’",
            '\'' => "‘",
            '^' => "……",
            '_' => "——",
            _ => return technical::clause_mark(c),
        })
    }
}

fn full_width(c: char) -> Option<char> {
    c.is_ascii_graphic()
        .then(|| char::from_u32(c as u32 + 0xfee0))
        .flatten()
}

impl Session {
    pub(super) fn paging_direction(
        &self,
        binding: (u8, ShortcutKey),
        previous: Option<&PageMark>,
    ) -> Option<bool> {
        if binding == (0, ShortcutKey::Char('-'))
            && matches!(previous, Some(PageMark::Equals(_)))
            && self.assignment_value('-')
        {
            return None;
        }
        for (name, next) in [("page_up", false), ("page_down", true)] {
            if config::binding(&self.config().shortcuts, name).and_then(config::shortcut)
                == Some(binding)
            {
                return Some(next);
            }
        }
        let (0, ShortcutKey::Char(c)) = binding else {
            return None;
        };
        let (prev, next) = self.config().effective_page_keys().pair()?;
        // Keep hyphens in identifiers and punctuation on the first page.
        (self.candidates.len() > self.page_size() && (c == next || (c == prev && self.page() > 0)))
            .then_some(c == next)
    }

    pub(super) fn remember_page_key(&mut self, c: char, previous: Option<PageMark>) {
        if self.revision.is_none()
            && self.config().technical
            && self.cursor == self.input.len()
            && self.locked.is_empty()
        {
            self.page_mark = match (c, previous) {
                ('.', _) if self.highlight == 0 => Some(PageMark::Period),
                ('=', Some(PageMark::Equals(n))) if n < 3 => Some(PageMark::Equals(n + 1)),
                ('=', _) if self.highlight == 0 => Some(PageMark::Equals(1)),
                _ => None,
            };
        }
    }

    // A digit following '=' is still a page selection after an exact
    // reading, initials or an explicit separator. A longer identifier
    // decoded only through corrections or isolated vowels is much weaker.
    fn assignment_value(&self, c: char) -> bool {
        if c.is_ascii_digit() {
            let index = usize::from(c as u8 - b'0');
            if index == 0
                || index > self.page_size()
                || self.page() * self.page_size() + index > self.candidates.len()
            {
                return true;
            }
        } else if c != '-' {
            return c.is_ascii_alphabetic() || "_/\\~+\"'".contains(c);
        }
        self.input.bytes().any(|b| b.is_ascii_uppercase())
            || (self.config().scheme == Scheme::Full
                && self.input.len() >= 3
                && !self.input.contains('\'')
                && self.input.contains(['a', 'e', 'i', 'o', 'u'])
                && self
                    .candidates
                    .first()
                    .is_none_or(|c| c.kind != Kind::Exact || c.end != self.input.len()))
    }

    pub(super) fn restore_equals(&mut self, count: usize) {
        self.input.extend(std::iter::repeat_n('=', count));
        self.cursor = self.input.len();
        self.conversion = Conversion::Technical;
    }

    fn follows_name(&self, c: char) -> bool {
        technical::follows_name(
            &self.input,
            c,
            &self.snapshot,
            self.private(),
            self.candidates.first(),
        )
    }

    pub(super) fn type_character(
        &mut self,
        c: char,
        now: u64,
        page_mark: Option<PageMark>,
        number: NumberRun,
        after_han: bool,
    ) -> Action {
        let active = self.composing();
        let technical = self.config().technical && self.revision.is_none();
        if self.conversion == Conversion::Technical
            && self.punctuation
            && self.cursor == self.input.len()
            && technical::clause_mark(c).is_some()
            && !self.input.contains(['/', '@', '=', '?', '#', ':'])
            && let Some(choice) = self.candidates.get(self.highlight)
            && choice.text.contains(is_han)
            && (!self.input.contains('\\') || choice.text.contains('、'))
        {
            let version = self.input.ends_with(|ch: char| ch.is_ascii_digit());
            let action = self.punctuate(c, now);
            self.after_version = version && action.commit.is_some() && !self.private();
            return action;
        }
        if self.conversion != Conversion::Pinyin {
            return self.insert(c, now);
        }
        if let Some(PageMark::Equals(count)) = page_mark
            && self.assignment_value(c)
        {
            self.restore_equals(count);
            return self.insert(c, now);
        }
        if c.is_ascii_alphabetic() {
            if matches!(page_mark, Some(PageMark::Period)) {
                self.insert('.', now);
            }
            return self.insert(c, now);
        }
        if c.is_ascii_digit() {
            if !active {
                self.number = NumberRun {
                    digit: true,
                    ..number
                };
                if self.full_width {
                    return Action::submit(full_width(c).unwrap().to_string());
                }
                return Action::default();
            }
            if self.revision.is_none() && self.candidates.is_empty() && !self.input.is_empty()
                || technical && (self.follows_name(c) || self.account_prefix())
            {
                return self.insert(c, now);
            }
            if c != '0' {
                return self.choose_page((c as u8 - b'1') as usize, now);
            }
            return Action::consumed();
        }
        if technical && number.digit {
            if c == '%' {
                self.after_han = true;
            } else if matches!(c, '.' | ':' | '/' | '-') || (c == ',' && !number.fraction) {
                self.number.fraction = number.fraction || c != ',';
                return Action::default();
            }
        }

        if technical && self.starts_technical(c, after_han) {
            return self.insert(c, now);
        }
        if active && self.revision.is_none() {
            if c == ';' && self.config().scheme.uses_semicolon() {
                return self.insert(c, now);
            }
            if self.config().quick_select && self.cursor == self.input.len() {
                let start = self.page() * self.page_size();
                if c == ';' && self.candidates.len() > start + 1 {
                    return self.choose_page(1, now);
                }
                if c == '\'' {
                    // The first apostrophe is always an editable separator.
                    // A second consecutive press selects from the original page.
                    if let Some(PageMark::Separator(index)) = page_mark {
                        self.input.pop();
                        self.cursor -= 1;
                        self.refresh(now);
                        return self.confirm(index, "", now, true);
                    }
                    if self.candidates.len() > start + 2 && self.input.len() < 128 {
                        self.page_mark = Some(PageMark::Separator(start + 2));
                    }
                }
            }
            if c == '\'' {
                return self.insert(c, now);
            }
        }
        self.punctuate(c, now)
    }

    fn starts_technical(&self, c: char, after_han: bool) -> bool {
        if !self.composing() {
            return matches!(c, '/' | '~') || (!after_han && matches!(c, '.' | '\\'));
        }
        let no_reading = || {
            self.candidates.first().is_none_or(|x| {
                x.kind != Kind::Exact || x.end != self.input.len() || !x.text.contains(is_han)
            })
        };
        match c {
            '@' | '_' | '/' | '\\' | '-' | '+' => true,
            '=' => self.highlight == 0 && no_reading(),
            ':' => {
                technical::protocol_start(&self.input).is_some()
                    || (self.input.len() == 1 && self.input.as_bytes()[0].is_ascii_uppercase())
            }
            '.' => self.follows_name(c) || no_reading(),
            _ => false,
        }
    }

    fn punctuate(&mut self, c: char, now: u64) -> Action {
        let mut buf = [0; 4];
        let mark = if self.punctuation
            && let Some(mark) = self.quotes.punctuation(c)
        {
            mark
        } else if self.full_width {
            full_width(c).unwrap().encode_utf8(&mut buf)
        } else if self.composing() {
            c.encode_utf8(&mut buf)
        } else {
            return Action::default();
        };
        let action = if self.composing() {
            self.confirm(self.highlight, mark, now, false)
        } else {
            Action::submit(mark.into())
        };
        // A partial match can reject punctuation. Advance only on insertion.
        if self.punctuation && action.commit.is_some() {
            // Keep a run of Chinese punctuation together. A period after a
            // space or at the start of a field can still begin a path.
            self.after_han = !mark.is_ascii();
            if matches!(c, '"' | '\'') {
                self.quotes.flip(c);
                self.quotes.last = Some(c);
            }
        }
        action
    }

    fn account_prefix(&self) -> bool {
        // Never take a digit away from a user who has started navigating.
        self.config().scheme == Scheme::Full
            && self.highlight == 0
            && self.cursor == self.input.len()
            && self.locked.is_empty()
            && technical::account_stem(&self.input, self.candidates.first())
    }
}
