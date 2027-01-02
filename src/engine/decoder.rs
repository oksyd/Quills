//! Incremental beam Viterbi. Column i holds paths ending at input byte i.
//! The edit buffer contains only ASCII. Apostrophes consume a byte but never
//! permit a syllable to cross them. A selected segment lives outside the beam.
mod repairs;

use super::{
    Resources, Snapshot,
    dictionary::{Entry, Lexicon, MAX_COMPLETION},
    learning::word_key,
    pinyin,
    ranking::Ranker,
};
use crate::config::{Config, Scheme};
use std::{borrow::Cow, collections::HashSet, sync::Arc};

// Keep more alternatives alive between keystrokes than the panel can show.
const BEAM: usize = 104;
const TOKEN_LIMIT: usize = 52;
const LIMIT: usize = 90;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Exact,
    Abbreviated,
    Fuzzy,
    Correction,
    Completion,
    Literal,
}

#[derive(Clone, Debug)]
pub struct Candidate {
    pub text: String,
    pub end: usize,
    pub kind: Kind,
    pub keys: Vec<Arc<str>>,
    pub score: f32,
    pub(super) topics: u16,
    pub(super) composition_cost: f32,
    // Statistical residual for this exact path including the end marker.
    // Joining another token always produces an uncached path.
    pub(super) fluency: Option<f32>,
}

impl Candidate {
    // The displayed traditional spelling can differ from dictionary
    // keys. Only split at known, one-syllable-per-character boundaries.
    pub(super) fn has_character_readings(&self) -> bool {
        let size = self.keys.iter().try_fold(0, |len, key| {
            let (text, py) = key.split_once('\t')?;
            let n = text.chars().count();
            (text.chars().all(pinyin::is_han) && n == py.split_whitespace().count())
                .then_some(len + n)
        });
        !self.keys.is_empty() && size == Some(self.text.chars().count())
    }

    pub(super) fn technical_terms(&self, lex: &Lexicon) -> usize {
        self.keys
            .iter()
            .filter_map(|k| k.split_once('\t'))
            .filter(|(text, _)| lex.cues.contains(*text))
            .take(2)
            .count()
    }

    // Use dictionary spellings even for traditional output. A different
    // segmentation of the same word must resolve to the same preference.
    pub(super) fn preference_key(&self) -> Option<Cow<'_, str>> {
        match self.keys.as_slice() {
            [] => None,
            [single] => Some(Cow::Borrowed(single)),
            keys => {
                let mut text = String::new();
                let mut py = String::new();
                for key in keys {
                    let (word, reading) = key.split_once('\t')?;
                    text.push_str(word);
                    if !py.is_empty() {
                        py.push(' ');
                    }
                    py.push_str(reading);
                }
                Some(Cow::Owned(word_key(&text, &py)))
            }
        }
    }

    pub(super) fn mixed(before: &str, literal: &str, after: &str, end: usize) -> Self {
        Self {
            text: format!("{before}{literal}{after}"),
            kind: Kind::Exact,
            ..Self::literal("", end)
        }
    }

    pub(super) fn literal(s: &str, end: usize) -> Self {
        Self {
            text: s.to_owned(),
            end,
            keys: vec![],
            kind: Kind::Literal,
            score: -2.,
            topics: 0,
            composition_cost: 0.,
            fluency: None,
        }
    }
    pub fn needs_preview(&self) -> bool {
        self.text.contains(['\r', '\n', '\u{2028}', '\u{2029}'])
            || (self.text.len() > 40
                && self
                    .text
                    .chars()
                    .take(41)
                    .map(|c| if c.is_ascii() { 1 } else { 2 })
                    .sum::<usize>()
                    > 40)
    }

    pub fn corrected_reading(&self) -> Option<String> {
        if self.kind != Kind::Correction {
            return None;
        }
        let key = self.preference_key()?;
        let (_, py) = key.split_once('\t')?;
        Some(crate::i18n::excerpt(py, 40))
    }

    pub fn label(&self, annotations: bool) -> String {
        let text = crate::i18n::inline_text(&self.text);
        let hint = match self.kind {
            _ if !annotations => return text,
            Kind::Exact => return text,
            Kind::Abbreviated => tr!("Abbreviated"),
            Kind::Fuzzy => tr!("Fuzzy"),
            Kind::Correction => tr!("Correction"),
            Kind::Completion => tr!("Completion"),
            Kind::Literal => tr!("Original"),
        };
        if let Some(py) = self.corrected_reading() {
            return format!("{text}  · {hint} · {py}");
        }
        format!("{text}  · {hint}")
    }
}

struct Query<'a> {
    res: &'a Resources,
    rank: Ranker<'a>,
    context: [char; 2],
}

impl Query<'_> {
    // A known, explicitly cased name creates a possible boundary even if
    // its last letter is uppercase (SQL, API). Only compare whole spellings.
    fn tech_span(&self, input: &str) -> usize {
        if !self.rank.config.developer || !input.bytes().any(|c| c.is_ascii_uppercase()) {
            return 0;
        }
        let Some(lex) = &self.res.developer else {
            return 0;
        };
        let lower = input.to_ascii_lowercase();
        for end in (1..=lower.len().min(lex.max_code)).rev() {
            if let Some(ids) = lex.codes.get(&lower[..end])
                && ids.iter().any(|&id| lex.entry(id).text == &input[..end])
            {
                return end;
            }
        }
        0
    }

    fn name_context<'a>(&self, text: &'a str) -> Option<([char; 2], &'a str)> {
        let start = text.find(|c: char| c.is_ascii_alphabetic())?;
        let (before, tail) = text.split_at(start);
        let len = tail.bytes().take_while(u8::is_ascii).count();
        let span = self.tech_span(&tail[..len]);
        (span != 0 && span == len).then(|| (last_two(before), &tail[len..]))
    }

    /// Short prefixes such as "sh" can match thousands of codes. Materialize
    /// only the best five and discard repeated display forms as we go.
    fn completions(&self, raw: &str) -> Vec<Candidate> {
        let mut best: Vec<Candidate> = Vec::with_capacity(6);
        for (entry, remaining) in self.res.base.completions(raw) {
            let key = word_key(entry.text, entry.py);
            let Some(adjustment) = self.rank.preference(raw, &key) else {
                continue;
            };
            let score =
                self.rank.lexical(entry.weight, &key, false) + adjustment - remaining as f32;
            let text = entry.shown(self.rank.config.traditional);
            let pos = best.partition_point(|c| {
                c.score > score || (c.score == score && c.text.as_str() <= text)
            });
            if pos == 5 {
                continue;
            }
            if let Some(old) = best.iter().position(|c| c.text == text) {
                if old < pos {
                    continue;
                }
                best.remove(old);
            }
            best.insert(
                pos,
                Candidate {
                    text: text.to_owned(),
                    end: raw.len(),
                    kind: Kind::Completion,
                    keys: vec![key.into()],
                    score,
                    topics: 0,
                    composition_cost: 0.,
                    fluency: None,
                },
            );
            best.truncate(5);
        }
        best
    }

    fn push(
        &self,
        e: Entry<'_>,
        input: &str,
        user: bool,
        kind: Kind,
        cost: f32,
        out: &mut Vec<Candidate>,
    ) {
        let key = word_key(e.text, e.py);
        let score = self.rank.lexical(e.weight, &key, user);
        let text = e.shown(self.rank.config.traditional).to_owned();
        let metadata = super::dictionary::topic_key(e.text).map_or(0, |k| self.res.model.count(k));
        // Domain-specific priors should help inside a sentence without
        // pushing aside common homophones in a direct dictionary lookup.
        let weight = if user {
            e.weight
        } else {
            e.weight.max(metadata >> 16)
        };
        let mut composition_cost = if user {
            0.
        } else {
            self.rank.composition_cost(e.text, weight)
                - super::ranking::lexical_gain(weight, e.weight)
        };
        if !user && kind == Kind::Abbreviated && input.len() <= 2 {
            composition_cost -= self.rank.initial_prior(e.text);
        }
        out.push(Candidate {
            text,
            end: input.len(),
            kind,
            keys: vec![key.into()],
            score: score - cost,
            topics: metadata as u16,
            composition_cost,
            fluency: None,
        });
    }

    fn exact(
        &self,
        lex: &Lexicon,
        input: &str,
        code: &str,
        kind: Kind,
        cost: f32,
        out: &mut Vec<Candidate>,
    ) {
        if let Some(ids) = lex.codes.get(code) {
            for &id in ids.iter().take(128) {
                let e = lex.entry(id);
                if input.contains('\'') && !boundary_matches(e.py, input, self.rank.config) {
                    continue;
                }
                let user = self
                    .rank
                    .personal
                    .is_some_and(|p| std::ptr::eq(lex, p.words.as_ref()));
                self.push(e, input, user, kind, cost, out);
            }
        }
    }

    fn tokens(&self, input: &str, at_start: bool) -> Vec<Candidate> {
        let cfg = self.rank.config;
        let mut out = vec![];
        if input.is_empty() || input.starts_with('\'') || input.contains("''") {
            return out;
        }
        let explicit_case = input.bytes().any(|b| b.is_ascii_uppercase());
        let code = input.replace('\'', "");
        if explicit_case {
            let span = self.tech_span(input);
            if (input.as_bytes()[0].is_ascii_uppercase() || span == input.len())
                && !input.contains('\'')
            {
                let mut raw = Candidate::literal(input, input.len());
                raw.score = if span == input.len()
                    || cfg.developer
                        && self
                            .res
                            .developer
                            .as_ref()
                            .is_some_and(|d| d.codes.contains_key(&code.to_ascii_lowercase()))
                {
                    0.0
                } else if span != 0 && at_start && self.res.base.syllables.contains(&input[span..])
                {
                    // A single ambiguous suffix on a bare identifier is weak
                    // evidence for switching languages (for example Rustlang).
                    -1.
                } else if span != 0 && input[span..].bytes().all(|b| b.is_ascii_lowercase()) {
                    // The cost of continuing the literal must grow with the
                    // suffix. A constant cost swallows a long Chinese clause.
                    -13. - 4. * (input.len() - span) as f32
                } else {
                    -13.0
                };
                out.push(raw);
            }
            return out;
        }
        let base = &self.res.base;
        if cfg.developer && !input.contains('\'') {
            let spelling = cfg
                .spellings
                .get(input)
                .filter(|_| self.rank.personal.is_some());
            if let Some(text) = spelling {
                out.push(Candidate {
                    text: text.clone(),
                    end: input.len(),
                    kind: Kind::Exact,
                    keys: vec![],
                    score: 0.,
                    topics: 0,
                    composition_cost: 0.,
                    fluency: None,
                });
            } else if let Some(lex) = &self.res.developer {
                // A short lower-case acronym in the middle of pinyin is
                // often a syllable boundary (e.g. mai + de contains ide).
                // Keep standalone names and explicit case unpenalized.
                let cost = if !at_start && code.len() <= 4 {
                    22.
                } else {
                    -4.
                };
                self.exact(lex, input, &code, Kind::Exact, cost, &mut out);
                // A name can also be two syllables across a word boundary
                // (de bian in de bian hua). Apply only one ambiguity cost
                // and keep standalone and explicitly cased names intact.
                if cost < 0.
                    && !out.is_empty()
                    && (1..code.len()).any(|i| {
                        base.syllables.contains(&code[..i]) && base.syllables.contains(&code[i..])
                    })
                {
                    for name in &mut out {
                        name.composition_cost += 18.;
                    }
                }
            }
        }
        if let Some(p) = self.rank.personal {
            self.exact(&p.words, input, &code, Kind::Exact, 0., &mut out);
            for (key, stat) in p.stats.words(&code) {
                let Some((text, py)) = key.split_once('\t') else {
                    continue;
                };
                let omitted = if cfg.scheme == Scheme::Full {
                    let Some(n) = matches_mixed(py, input) else {
                        continue;
                    };
                    n
                } else if boundary_matches(py, input, cfg) {
                    0
                } else {
                    continue;
                };
                // Recent choices can lead a full spelling. Keep the start of
                // a longer sentence and heavily abbreviated codes competitive.
                let cost = if omitted == 0 {
                    0.
                } else {
                    6. + 3. * omitted as f32
                };
                out.push(Candidate {
                    text: base.show_compound(text, py, cfg),
                    keys: vec![key.clone()],
                    kind: if omitted == 0 {
                        Kind::Exact
                    } else {
                        Kind::Abbreviated
                    },
                    end: input.len(),
                    score: stat.bonus(self.rank.now) - cost,
                    topics: 0,
                    composition_cost: 5.,
                    fluency: None,
                });
            }
        }
        if self.rank.personal.is_some() {
            for (name, lex) in &self.res.domains {
                if !cfg.inactive_domains.contains(name) {
                    self.exact(lex, input, &code, Kind::Exact, 0., &mut out);
                }
            }
        }
        if code.len() <= base.max_code {
            self.exact(base, input, &code, Kind::Exact, 0., &mut out);
        }
        if cfg.scheme != Scheme::Full {
            return out;
        }
        if code.len() <= 16 {
            for variant in pinyin::fuzzy_variants(&code, &cfg.fuzzy) {
                self.exact(base, input, &variant, Kind::Fuzzy, 5., &mut out);
            }
        }
        // Keep a single abbreviated syllable available between words,
        // even if it is not part of a multi-character headword.
        if input.len() == 1
            && !matches!(input, "a" | "e" | "o")
            && let Some(ids) = base.initials.get(input)
        {
            for &id in ids.iter().take(24) {
                self.push(
                    base.entry(id),
                    input,
                    false,
                    Kind::Abbreviated,
                    11.,
                    &mut out,
                );
            }
        }
        // Initial-only paths inside a long phrase are limited to prevent an
        // exponential number of accidental expansions of plain full pinyin.
        if (2..=18).contains(&code.len()) {
            let paths = if at_start || code.len() <= 4 {
                initial_paths(&code, base)
            } else {
                // One longer syllable and up to three initials, on either
                // side. Bound the work for each internal start position.
                let mut suffixes = vec![];
                for n in 1..=3 {
                    if base.syllables.contains(&code[n..]) {
                        suffixes.push(code[..=n].to_owned());
                    }
                    let (head, tail) = code.split_at(code.len() - n);
                    if base.syllables.contains(head) {
                        let initials = format!("{}{tail}", &code[..1]);
                        if !suffixes.contains(&initials) {
                            suffixes.push(initials);
                        }
                    }
                }
                suffixes
            };
            for initials in paths {
                for lex in std::iter::once(base).chain(self.rank.personal.map(|p| p.words.as_ref()))
                {
                    let Some(ids) = lex.initials.get(&initials) else {
                        continue;
                    };
                    for &id in ids.iter().take(200) {
                        let e = lex.entry(id);
                        if let Some(n) = matches_mixed(e.py, input)
                            && n > 0
                        {
                            self.push(
                                e,
                                input,
                                !std::ptr::eq(lex, base),
                                Kind::Abbreviated,
                                6. + 3. * n as f32,
                                &mut out,
                            );
                        }
                    }
                }
            }
        }
        if cfg.correction && at_start {
            self.correct(input, &mut out, false);
        } else if cfg.correction
            && (4..=12).contains(&input.len())
            && matches!(
                input.as_bytes(),
                [b'z' | b'c' | b's', b'a' | b'e' | b'i' | b'o' | b'u', ..]
            )
            && input.bytes().all(|b| b.is_ascii_lowercase())
            && !base.syllables.contains(input)
            && base.codes.contains_key(input)
        {
            // A missing h can still leave a valid word. Keep this single
            // repair in the beam so the following word can disambiguate it.
            let mut variant = input.to_owned();
            variant.insert(1, 'h');
            self.exact(base, input, &variant, Kind::Correction, 15., &mut out);
        }
        out
    }

    // Preferences are scoped to a displayed input, not the internal beam.
    // Pinning 泥 for ni must not add the same bonus to 泥好 for nihao.
    fn preferences(&self, raw: &str, items: &mut Vec<Candidate>) {
        if self.rank.personal.is_none_or(|p| p.prefs.is_empty()) {
            return;
        }
        items.retain_mut(|item| {
            let Some(key) = item.preference_key() else {
                return true;
            };
            let Some(adjustment) = self.rank.preference(raw, &key) else {
                return false;
            };
            item.score += adjustment;
            true
        });
    }

    fn join(&self, column: &Column, tokens: &[Candidate], end: usize, paths: &mut Vec<Candidate>) {
        if tokens.is_empty() {
            return;
        }
        let prefixes = &column.paths;
        // Only copy strings and learning keys for links that can survive
        // pruning. A wider search should not require BEAM² allocations.
        let mut links = Vec::with_capacity(prefixes.len() * tokens.len());
        let right: Vec<_> = tokens.iter().map(|c| self.rank.right(&c.text)).collect();
        // Once paths share the last two characters the trigram model has
        // identical evidence for every possible continuation.
        let mut contexts = Vec::with_capacity(prefixes.len());
        let mut transitions = Vec::with_capacity(prefixes.len() * tokens.len());
        let only_edits = tokens.iter().all(|t| t.kind == Kind::Correction);
        let has_exact = tokens.iter().any(|t| t.kind == Kind::Exact);
        for (i, prefix) in prefixes.iter().enumerate() {
            if (only_edits && prefix.kind != Kind::Exact)
                || (!has_exact && prefix.kind == Kind::Correction)
            {
                continue;
            }
            let context = last_two(&prefix.text);
            let row = contexts
                .iter()
                .position(|&seen| seen == context)
                .unwrap_or_else(|| {
                    let row = contexts.len();
                    contexts.push(context);
                    let left = self.rank.left(context);
                    transitions.extend(right.iter().map(|&edge| self.rank.transition(left, edge)));
                    row
                });
            for (j, token) in tokens.iter().enumerate() {
                if (token.kind == Kind::Literal
                    && prefix.text.ends_with(|c: char| c.is_ascii_alphabetic()))
                    || (prefix.kind == Kind::Literal && token.kind == Kind::Abbreviated)
                    || (prefix.kind == Kind::Correction && token.kind != Kind::Exact)
                    || (token.kind == Kind::Correction && prefix.kind != Kind::Exact)
                {
                    continue;
                }
                // Charge the abbreviation activation cost once per phrase.
                // Otherwise one rare compound wins over several common words
                // just because the latter paid for abbreviating each token.
                let shared = if prefix.kind == Kind::Abbreviated && token.kind == Kind::Abbreviated
                {
                    5.
                } else {
                    0.
                };
                // A second related word disambiguates a short spelling.
                // Account for it only once, when its token is appended.
                let related = if prefix.topics & token.topics & 0x7fff != 0 {
                    9.
                } else {
                    0.
                };
                let transition = transitions[row * tokens.len() + j];
                let extra = if end >= 7
                    && (prefix.kind == Kind::Abbreviated || token.kind == Kind::Abbreviated)
                {
                    0.35 * transition.clamp(-4., 10.)
                } else {
                    0.
                };
                let score = prefix.score + token.score + transition + extra + shared + related;
                // The previous column's estimate only chooses links. A
                // path's raw score must not accumulate overlapping prefixes.
                let priority = if token.kind == Kind::Exact {
                    column.priority.get(i).copied().unwrap_or_default()
                } else {
                    0.
                };
                links.push((score + priority, i, j, score));
            }
        }
        if links.len() > BEAM {
            links.select_nth_unstable_by(BEAM, |a, b| {
                b.0.total_cmp(&a.0)
                    .then_with(|| (a.1, a.2).cmp(&(b.1, b.2)))
            });
            links.truncate(BEAM);
        }
        for (_, i, j, score) in links {
            let prefix = &prefixes[i];
            let token = &tokens[j];
            let mut text = String::with_capacity(prefix.text.len() + token.text.len());
            text.push_str(&prefix.text);
            text.push_str(&token.text);
            let keys = prefix.keys.iter().chain(&token.keys).cloned().collect();
            let kind = if matches!(prefix.kind, Kind::Exact | Kind::Literal) {
                token.kind
            } else {
                prefix.kind
            };
            paths.push(Candidate {
                text,
                keys,
                score,
                kind,
                end,
                topics: prefix.topics | token.topics,
                composition_cost: 0.,
                fluency: None,
            });
        }
    }

    fn prune_tokens(&self, tokens: &mut Vec<Candidate>) {
        for t in tokens.iter_mut() {
            t.score -= t.composition_cost;
            if self.rank.config.developer
                && t.kind == Kind::Exact
                && self
                    .res
                    .developer
                    .as_ref()
                    .is_some_and(|d| d.cues.contains(&t.text))
            {
                t.score += 1.4;
            }
        }
        sort_unique(tokens, TOKEN_LIMIT);
        for t in tokens {
            // Longer domain names can share both a code prefix and a topic
            // with the shorter headword. Keep the specific reading alive
            // in compositions without changing standalone lookup scores.
            if t.topics & 0x7fff != 0 && t.text.chars().count() >= 3 {
                t.score += 3.;
                t.composition_cost -= 3.;
            }
            if t.topics & (1 << 15) != 0 {
                t.score += 4.;
                t.composition_cost -= 4.;
            }
        }
    }

    fn column(&self, raw: &str, cols: &[Column], guide: bool) -> Column {
        let mut direct = vec![];
        let mut paths = vec![];
        let repair = self.rank.config.correction
            && self.rank.config.scheme == Scheme::Full
            && raw.bytes().all(|b| b.is_ascii_lowercase());
        for start in 0..raw.len() {
            if start > 0 && cols[start - 1].paths.is_empty() {
                continue;
            }
            let text = &raw[start..];
            if text.starts_with('\'') {
                continue;
            }
            let mut tokens = self.tokens(text, start == 0);
            if tokens.is_empty() {
                continue;
            }
            if start == 0 {
                for t in &mut tokens {
                    t.score += self.rank.context(self.context, &t.text);
                    if pinyin::is_han(self.context[1])
                        && let Some(p) = self.rank.personal
                        && let [key] = t.keys.as_slice()
                        && let Some(stat) = p.stats.get(key)
                    {
                        // Habitual use in an unrelated phrase should not bury
                        // the word licensed by the immediate left context.
                        t.score -= (stat.bonus(self.rank.now) - 2.).max(0.);
                    }
                }
                direct = tokens.clone();
                self.preferences(raw, &mut direct);
                sort_unique(&mut direct, LIMIT);
            }
            if start > 0
                && text.len() > 1
                && raw.as_bytes()[start - 1].is_ascii_uppercase()
                && text.as_bytes()[0].is_ascii_lowercase()
                && !self.ends_with_name(&raw[..start])
            {
                continue;
            }
            if start != 0
                && text.len() == 2
                && tokens.len() > TOKEN_LIMIT
                && let Some(lead) = cols[start - 1].paths.first()
            {
                let left = self.rank.left(last_two(&lead.text));
                for t in tokens.iter_mut().filter(|c| c.kind == Kind::Abbreviated) {
                    let bonus = self
                        .rank
                        .transition(left, self.rank.right(&t.text))
                        .clamp(0., 10.);
                    t.score += bonus * 0.6;
                }
            }
            self.prune_tokens(&mut tokens);
            if start == 0 {
                paths.extend(tokens);
            } else {
                self.join(&cols[start - 1], &tokens, raw.len(), &mut paths);
                if repair && (2..=3).contains(&start) && text.len() >= 2 {
                    self.leading_repairs(&raw[..start], &tokens, raw.len(), &mut paths);
                }
            }
        }
        if repair && raw.len() >= 6 {
            self.repair_suffix(raw, cols, &mut paths);
        }
        sort_unique(&mut paths, BEAM * 2);
        let mut priority = if guide
            && raw.len() >= 9
            && self.context[1] == '\0'
            && raw.bytes().all(|c| c.is_ascii_lowercase())
            && self.rank.model.available()
            && paths
                .iter()
                .filter(|p| p.kind == Kind::Exact)
                .nth(1)
                .is_some()
        {
            prefix_priorities(self.rank.model, &mut paths)
        } else {
            Vec::new()
        };
        if paths.len() > BEAM {
            // Once two prefixes end in the same characters their transition
            // scores coincide. Protect different continuations while keeping
            // close alternatives for the final whole-sentence comparison.
            let mut seen = HashSet::new();
            let mut order: Vec<_> = (0..paths.len()).collect();
            if !priority.is_empty() {
                // Protect the leading lexical hypotheses, then use the
                // same language evidence that will compare full sentences.
                let score = |i: usize| {
                    paths[i].score
                        + priority[i]
                        + if paths[i].kind == Kind::Exact { 9. } else { 0. }
                };
                order[12..].sort_by(|&a, &b| score(b).total_cmp(&score(a)));
            }
            let mut keep = [false; BEAM * 2];
            let mut remaining = BEAM;
            for (pos, &i) in order.iter().enumerate() {
                let path = &paths[i];
                let fresh = seen.insert((last_two(&path.text), path.kind as u8));
                if pos < BEAM / 2 || (fresh && path.kind == Kind::Exact) {
                    keep[i] = true;
                    remaining -= 1;
                }
                if remaining == 0 {
                    break;
                }
            }
            for i in order {
                if remaining == 0 {
                    break;
                }
                if !keep[i] {
                    keep[i] = true;
                    remaining -= 1;
                }
            }
            // Preserve lexical order for the final comparison and keep
            // the guide parallel to the surviving paths.
            let mut mask = keep.iter();
            paths.retain(|_| *mask.next().unwrap());
            let mut mask = keep.iter();
            priority.retain(|_| *mask.next().unwrap());
        }
        Column {
            direct,
            paths,
            priority,
        }
    }

    fn ends_with_name(&self, prefix: &str) -> bool {
        let max = self.res.developer.as_ref().map_or(0, |lex| lex.max_code);
        (prefix.len().saturating_sub(max)..prefix.len())
            .any(|i| self.tech_span(&prefix[i..]) == prefix.len() - i)
    }
}

pub(super) fn last_two(text: &str) -> [char; 2] {
    let mut rev = text.chars().rev();
    let b = rev.next().unwrap_or_default();
    [rev.next().unwrap_or_default(), b]
}

fn sort_unique(items: &mut Vec<Candidate>, n: usize) {
    items.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.text.cmp(&b.text))
    });
    unique(items, n);
}

fn unique(items: &mut Vec<Candidate>, n: usize) {
    // Select by borrowed text. The retained indices are increasing, so a
    // forward compaction never overwrites an entry that is still needed.
    let mut seen = HashSet::with_capacity(n.min(items.len()));
    let keep: Vec<_> = items
        .iter()
        .enumerate()
        .filter_map(|(i, p)| seen.insert((p.text.as_str(), p.end)).then_some(i))
        .take(n)
        .collect();
    for (to, &from) in keep.iter().enumerate() {
        items.swap(to, from);
    }
    items.truncate(keep.len());
}

fn boundary_matches(py: &str, mut raw: &str, cfg: &Config) -> bool {
    for syl in py.split(' ') {
        let code = pinyin::double(syl, cfg);
        let Some(rest) = raw.strip_prefix(&code) else {
            return false;
        };
        raw = rest.strip_prefix('\'').unwrap_or(rest);
    }
    raw.is_empty()
}

pub(super) fn matches_mixed(py: &str, raw: &str) -> Option<usize> {
    fn parse<'a>(mut syllables: std::str::Split<'a, char>, raw: &str) -> Option<usize> {
        let Some(syl) = syllables.next() else {
            return raw.is_empty().then_some(0);
        };
        for n in [syl.len(), 1] {
            if let Some(rest) = raw.strip_prefix(&syl[..n])
                && let Some(cost) =
                    parse(syllables.clone(), rest.strip_prefix('\'').unwrap_or(rest))
            {
                return Some(cost + usize::from(n != syl.len()));
            }
        }
        None
    }
    parse(py.split(' '), raw)
}

fn initial_paths(code: &str, lex: &Lexicon) -> Vec<String> {
    let mut stack = vec![(0, String::new())];
    let mut results = vec![];
    let mut budget = 96;
    while let Some((pos, mut initials)) = stack.pop() {
        if budget == 0 {
            break;
        }
        budget -= 1;
        if pos == code.len() {
            if initials.len() > 1 && !results.contains(&initials) {
                results.push(initials);
            }
            continue;
        }
        if initials.len() >= 8 {
            continue;
        }
        initials.push(code.as_bytes()[pos] as char);
        for end in pos + 1..=code.len().min(pos + 6) {
            if end == pos + 1 || lex.syllables.contains(&code[pos..end]) {
                stack.push((end, initials.clone()));
            }
        }
    }
    results
}

// Among near ties, prefer a useful single-word change at a new position.
// Keep the winner, reading type and explicit ranking choices intact.
fn diversify(items: &mut [Candidate], page: usize) {
    let Some((first, rest)) = items.split_first_mut() else {
        return;
    };
    let length = first.text.chars().count();
    if page < 3 || length < 4 || !first.text.chars().all(pinyin::is_han) {
        return;
    }
    let change = |c: &Candidate| {
        let mut different = first
            .text
            .chars()
            .zip(c.text.chars())
            .enumerate()
            .filter(|(_, (x, y))| x != y);
        let (i, _) = different.next()?;
        (different.next().is_none() && length == c.text.chars().count()).then_some(i)
    };
    let mut seen = 0u128;
    for i in 0..rest.len().min(page - 1) {
        if rest[i].kind != first.kind {
            break;
        }
        let Some((j, bit)) = rest[i..]
            .iter()
            .take(if i == 0 { 1 } else { page })
            .enumerate()
            .take_while(|(_, c)| c.kind == first.kind && rest[i].score - c.score <= 1.)
            .find_map(|(j, c)| {
                let bit = 1u128.checked_shl(change(c)? as u32)?;
                (bit & seen == 0).then_some((j, bit))
            })
        else {
            continue;
        };
        seen |= bit;
        rest[i..=i + j].rotate_right(1);
    }
}

#[derive(Default)]
struct Column {
    direct: Vec<Candidate>,
    paths: Vec<Candidate>,
    priority: Vec<f32>,
}

fn prefix_priorities(
    model: &super::dictionary::LanguageModel,
    paths: &mut [Candidate],
) -> Vec<f32> {
    use super::fluency::{Evidence, WEIGHTS, dot, features};
    let cache = Evidence::new(model);
    let mut reference = None;
    paths
        .iter_mut()
        .map(|path| {
            if path.kind != Kind::Exact || !path.text.chars().all(pinyin::is_han) {
                return 0.;
            }
            // Prefix and final comparisons share every observation up
            // to the end marker. Only the prefix may guide later joins.
            let mut adjustment = 0.;
            let all = features(&cache, path, Some(&mut adjustment));
            path.fluency = Some(dot(&all, &WEIGHTS) / WEIGHTS[0] - path.score);
            let baseline = *reference.get_or_insert(adjustment);
            0.75 * (adjustment - baseline).clamp(-24., 24.)
        })
        .collect()
}

#[cfg(feature = "tools")]
type SearchColumn = (Vec<String>, Vec<(usize, String)>);

#[derive(Default)]
pub struct Decoder {
    raw: String,
    columns: Vec<Column>,
}

impl Decoder {
    // Only for offline analysis, after decode() with a fresh dictionary
    // and no user context. Check even those starts the search never reached.
    #[cfg(feature = "tools")]
    pub fn search_trace(&self, raw: &str, snapshot: &Snapshot) -> Vec<SearchColumn> {
        let Some(res) = snapshot.resources.as_deref() else {
            return vec![];
        };
        let query = Query {
            res,
            rank: Ranker {
                config: &snapshot.config,
                model: &res.model,
                personal: Some(&snapshot.personal),
                now: 0,
            },
            context: ['\0'; 2],
        };
        self.columns
            .iter()
            .enumerate()
            .map(|(i, col)| {
                let paths = col
                    .paths
                    .iter()
                    .chain(col.direct.iter().filter(|_| i + 1 == raw.len()))
                    .filter(|c| c.kind == Kind::Exact)
                    .map(|c| c.text.clone())
                    .collect();
                let mut tokens = Vec::new();
                for start in 0..=i {
                    let slice = &raw[start..=i];
                    if !res.base.codes.contains_key(slice) {
                        continue;
                    }
                    let mut candidates = query.tokens(slice, start == 0);
                    query.prune_tokens(&mut candidates);
                    tokens.extend(
                        candidates
                            .into_iter()
                            .filter(|c| c.kind == Kind::Exact)
                            .map(|c| (start, c.text)),
                    );
                }
                (paths, tokens)
            })
            .collect()
    }
    #[cfg(feature = "tools")]
    pub fn training_paths(raw: &str, snapshot: &Snapshot) -> Vec<Candidate> {
        // Fit from a fixed lexical beam, independent of the very weights
        // being estimated. Do not use the reference to extend the beam.
        let Some(res) = snapshot.resources.as_deref() else {
            return vec![];
        };
        let query = Query {
            res,
            rank: Ranker {
                config: &snapshot.config,
                model: &res.model,
                personal: Some(&snapshot.personal),
                now: 0,
            },
            context: ['\0'; 2],
        };
        let mut columns = Vec::with_capacity(raw.len());
        for end in 1..=raw.len() {
            columns.push(query.column(&raw[..end], &columns, false));
        }
        columns.pop().map_or_else(Vec::new, |c| c.paths)
    }
    pub fn reset(&mut self) {
        self.raw.clear();
        self.columns.clear();
    }

    pub fn decode(
        &mut self,
        raw: &str,
        context: &str,
        snapshot: &Snapshot,
        private: bool,
        now: u64,
    ) -> Vec<Candidate> {
        let Some(res) = &snapshot.resources else {
            return vec![];
        };
        if raw.is_empty() || raw.len() > 128 || !raw.is_ascii() {
            self.reset();
            return vec![];
        }
        let rank = Ranker {
            config: &snapshot.config,
            personal: (!private).then_some(&snapshot.personal),
            model: &res.model,
            now,
        };
        let q = Query {
            res,
            rank,
            context: last_two(context),
        };
        let common = raw
            .bytes()
            .zip(self.raw.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        self.columns.truncate(common);
        for end in common + 1..=raw.len() {
            self.columns
                .push(q.column(&raw[..end], &self.columns, true));
        }
        self.raw = raw.to_owned();
        let last = self.columns.last().unwrap();
        let mut result = last.paths.clone();
        // A token ending at this column is both a complete lookup and
        // a possible prefix for the next keystroke. Only the latter may
        // use a composition prior. Joined paths already have zero cost.
        for c in &mut result {
            c.score += c.composition_cost;
        }
        let direct_match = last.direct.iter().any(|p| p.kind == Kind::Exact);
        if context.is_empty() && !direct_match {
            super::collocations::extend(&res.base, &q.rank, raw, &last.direct, &mut result);
        }
        q.preferences(raw, &mut result);
        // Correlative constructions can span whole words or a Latin name,
        // beyond the reach of a trigram. Score only complete paths so that
        // the bonus cannot be charged again every time a token is appended.
        if raw.contains("zai") && raw.contains("xian") {
            for c in &mut result {
                if super::ranking::sequential_actions(&c.text) {
                    c.score += 7.;
                }
            }
        }
        let short_mixed = raw.len() <= 4 && !result.iter().any(|p| p.kind == Kind::Exact);
        // The last initial of a mixed spelling often repeats the final
        // consonant of its first syllable. Give a real compound a chance
        // before assuming that keystroke was accidental.
        let mixed_word = raw.len() >= 5 && !direct_match;
        // A complete word is stronger evidence than an accidental expansion
        // of the same letters. Do not propagate this preference to subwords.
        result.extend(last.direct.iter().cloned().map(|mut word| {
            if !direct_match
                && context.is_empty()
                && raw.len() > 2
                && matches!(word.kind, Kind::Abbreviated | Kind::Correction)
            {
                word.score += q.rank.attested(&word.text);
            }
            if short_mixed && raw.len() == 2 && word.kind == Kind::Abbreviated {
                word.score += super::collocations::standalone(&q.rank, &word, last.direct[0].score);
            }
            word.score += match word.kind {
                Kind::Exact => 7.,
                Kind::Abbreviated | Kind::Correction => 4.,
                _ => 0.,
            };
            if word.kind == Kind::Abbreviated
                && word.text.chars().count() >= 4
                && word.text.chars().all(pinyin::is_han)
            {
                word.score += 14.;
            } else if !direct_match && word.kind == Kind::Abbreviated && raw.len() > 3 {
                word.score += super::collocations::three_characters(&q.rank, &word);
            }
            if short_mixed && word.kind == Kind::Abbreviated {
                word.score += 5.;
            }
            if mixed_word
                && word.kind == Kind::Abbreviated
                && word
                    .keys
                    .first()
                    .and_then(|k| k.split_once('\t'))
                    .and_then(|(_, py)| py.split_once(' '))
                    .is_some_and(|(first, _)| first.len() >= 2 && raw.starts_with(first))
            {
                word.score += 4.;
            }
            if word.kind == Kind::Correction
                && word
                    .keys
                    .first()
                    .is_some_and(|s| s.split_once('\t').is_some_and(|(_, py)| py.contains(' ')))
            {
                // A valid compound across several syllables provides more
                // support for a repair than one very common character.
                word.score += 3.;
            }
            word
        }));
        if raw.len() >= 12
            && result
                .iter()
                .any(|p| p.kind == Kind::Exact && p.text.chars().count() >= 5)
        {
            for c in &mut result {
                match c.kind {
                    Kind::Abbreviated => c.score -= 15.,
                    Kind::Correction => c.score -= 1.,
                    _ => (),
                }
            }
        }
        if raw.len() >= 7
            && raw.len() < 12
            && context.is_empty()
            && raw.bytes().all(|b| b.is_ascii_lowercase() || b == b'\'')
            && !direct_match
        {
            // An initial at a word boundary can also complete an adjacent
            // syllable (xian + g vs xiang, s + heng vs sheng). In a close
            // race prefer the full reading, preserving explicit separators.
            let full = snapshot.config.scheme == Scheme::Full
                && result
                    .iter()
                    .any(|c| c.kind == Kind::Exact && c.text.chars().all(pinyin::is_han));
            for c in &mut result {
                if full && c.kind == Kind::Abbreviated && c.keys.len() > 1 {
                    c.score -= 3.;
                }
                c.score += q.rank.edges(&c.text);
            }
        }
        if !private && let Some(phrases) = snapshot.personal.phrases.get(raw) {
            result.extend(
                phrases
                    .iter()
                    .take(LIMIT)
                    .enumerate()
                    .map(|(i, text)| Candidate {
                        text: text.clone(),
                        end: raw.len(),
                        kind: Kind::Exact,
                        keys: Vec::new(),
                        score: 300. - i as f32,
                        topics: 0,
                        composition_cost: 0.,
                        fluency: None,
                    }),
            );
        }
        // A technical name is strong evidence. In an entirely Chinese
        // sentence, require corroboration from a second domain term.
        if snapshot.config.developer
            && let Some(lex) = &res.developer
        {
            for c in &mut result {
                if c.keys.len() < 2 && !c.text.bytes().any(|b| b.is_ascii_uppercase()) {
                    continue;
                }
                let count = c.technical_terms(lex);
                if let Some((before, after)) = q.name_context(&c.text) {
                    // One cue establishes the domain. Counting every noun
                    // again favours unrelated strings of technical terms.
                    if count > 0 {
                        c.score += 9.;
                    }
                    c.score +=
                        super::ranking::across_name(before, after, q.rank.context(before, after));
                } else if count >= 2 {
                    c.score += 3.;
                }
            }
        }
        sort_unique(&mut result, BEAM);
        // Compare like-for-like paths. A correction should not acquire an
        // advantage over a fully spelled candidate just from rescoring.
        let rescore = raw.len() >= 12
            && context.is_empty()
            && result.first().is_some_and(|c| {
                matches!(c.kind, Kind::Exact | Kind::Correction | Kind::Abbreviated)
                    && c.keys.len() > 1
                    && c.text.chars().count() >= 5
                    && c.text.chars().all(pinyin::is_han)
            });
        // Overlap the optional comparison with the remaining statistical
        // work. Don't submit isolated lookups, private or locked text.
        let reordering = if rescore
            && !private
            && snapshot.config.rerank
            && result[0].kind == Kind::Exact
            && super::neural::conversational(&result[0].text)
        {
            res.reranker.as_ref().and_then(|net| net.submit(&result))
        } else {
            None
        };
        if rescore {
            use super::fluency::{Evidence, WEIGHTS, dot, features};
            let cache = Evidence::new(&res.model);
            let residual = |path: &Candidate| {
                path.fluency.unwrap_or_else(|| {
                    dot(&features(&cache, path, None), &WEIGHTS) / WEIGHTS[0] - path.score
                })
            };
            let reference = residual(&result[0]);
            let kind = result[0].kind;
            for c in result.iter_mut().take(BEAM).skip(1) {
                if c.kind == kind && c.text.chars().all(pinyin::is_han) {
                    c.score += (residual(c) - reference).clamp(-38., 38.);
                }
            }
        }
        let mut local = vec![];
        let boundary = raw.find('\'');
        for col in self.columns.iter().rev().skip(1) {
            let explicit = col.direct.first().is_some_and(|c| Some(c.end) == boundary);
            for c in col.direct.iter().take(if explicit { 24 } else { 8 }) {
                // Selecting the preceding syllable consumes the separator
                // in Session. Offering both ni and ni' duplicates the same
                // edit and can push the actual syllable out of the panel.
                if matches!(c.kind, Kind::Exact | Kind::Fuzzy) && !raw[..c.end].ends_with('\'') {
                    let mut item = c.clone();
                    item.score += item.end as f32 * 2.;
                    if explicit {
                        item.score += 256.;
                    } else if res.base.codes.contains_key(&raw[c.end..]) {
                        item.score += 6.;
                    }
                    local.push(item);
                }
            }
        }
        sort_unique(&mut local, 30);
        if let Some(rx) = reordering
            && let Ok(scores) = rx.try_recv()
        {
            #[cfg(feature = "tools")]
            super::neural::metrics::ready();
            // The margin compares two homophones. It remains valid if the
            // statistical pass now prefers the other side of that pair.
            // Don't displace a new winner the network couldn't compare.
            let best = result
                .iter()
                .map(|c| c.score)
                .fold(f32::NEG_INFINITY, f32::max);
            if result[0].score == best
                || scores
                    .iter()
                    .any(|&(i, bonus)| bonus != 0. && result[i].score == best)
            {
                for (i, bonus) in scores {
                    result[i].score += bonus;
                }
            }
        }
        let topics = q.rank.topics(context);
        let clause = raw.contains("dian") || raw.contains("huidao") || raw.starts_with("ba");
        let particle = raw.contains("de") || raw.contains("zai");
        if clause || particle || topics != 0 {
            for c in &mut result {
                if c.topics & topics != 0 {
                    c.score += 6.;
                }
                if clause && c.keys.len() > 1 && c.text.chars().all(pinyin::is_han) {
                    c.score += q.rank.clause(&c.text);
                }
                if particle && c.text.contains(['地', '再']) {
                    c.score += q.rank.particles(c);
                }
            }
        }
        if rescore || clause || particle || topics != 0 {
            result.sort_by(|a, b| b.score.total_cmp(&a.score));
        }
        if !direct_match && result.first().is_some_and(|c| c.kind == Kind::Correction) {
            super::collocations::keep_initial(&q.rank, raw, &mut result);
            result.sort_by(|a, b| b.score.total_cmp(&a.score));
        }
        result.truncate(LIMIT);
        if raw.len() >= 7
            && !result.iter().take(snapshot.config.page_size * 2).any(|c| {
                !snapshot.personal.prefs.is_empty()
                    && c.preference_key()
                        .is_some_and(|k| q.rank.preference(raw, &k) != Some(0.))
            })
        {
            diversify(&mut result, snapshot.config.page_size);
        }
        // Short codes need their full first page for homophones. Promote a
        // partial confirmation when editing a longer multi-word conversion.
        let insert = result.len().min(
            if raw.len() < 7
                || rescore
                || direct_match
                || result
                    .first()
                    .is_some_and(|c| matches!(c.kind, Kind::Correction | Kind::Abbreviated))
            {
                snapshot.config.page_size
            } else {
                2
            },
        );
        if !local.is_empty() {
            result.insert(insert, local.remove(0));
        }
        if snapshot.config.developer
            && ((!private && snapshot.config.spellings.contains_key(raw))
                || res
                    .developer
                    .as_ref()
                    .is_some_and(|d| d.codes.contains_key(raw)))
            && !result.iter().any(|x| x.text == raw)
        {
            result.insert(result.len().min(1), Candidate::literal(raw, raw.len()));
        }
        if snapshot.config.completion && (2..=MAX_COMPLETION).contains(&raw.len()) {
            let pos = result.len().min(3);
            result.splice(pos..pos, q.completions(raw));
        }
        // A full beam used to discard every prefix but the first, making
        // some names impossible to assemble even with explicit boundaries.
        // Keep the remaining homophones reachable on the following pages.
        let next = result.len().min(snapshot.config.page_size + 1);
        let reserved = local
            .iter()
            .take(if boundary.is_some() { 23 } else { 7 })
            .take_while(|c| {
                Some(c.end) == boundary
                    || (!res.base.syllables.contains(raw)
                        && res.base.codes.contains_key(&raw[c.end..]))
            })
            .count();
        result.splice(next..next, local.drain(..reserved));
        result.extend(local);
        unique(&mut result, LIMIT);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotations_follow_the_ui_language_without_changing_candidate_text() {
        let mut candidate = Candidate::literal("你好", 5);
        for (kind, zh, en) in [
            (Kind::Abbreviated, "简拼", "Abbreviated"),
            (Kind::Fuzzy, "模糊音", "Fuzzy"),
            (Kind::Correction, "纠错", "Correction"),
            (Kind::Completion, "补全", "Completion"),
            (Kind::Literal, "原文", "Original"),
        ] {
            candidate.kind = kind;
            for (english, label) in [(true, en), (false, zh)] {
                crate::i18n::with_english(english, || {
                    assert_eq!(candidate.label(true), format!("你好  · {label}"));
                    assert_eq!(candidate.label(false), "你好");
                });
            }
        }
        candidate.kind = Kind::Exact;
        assert_eq!(candidate.label(true), "你好");
    }

    #[test]
    fn close_alternatives_cover_different_edits_without_hiding_any() {
        let mut items = [
            "他恢复得很快",
            "她恢复得很快",
            "它恢复得很快",
            "他回复得很快",
            "他恢复的很快",
        ]
        .into_iter()
        .enumerate()
        .map(|(i, text)| {
            let mut c = Candidate::literal(text, 16);
            c.kind = Kind::Exact;
            c.score = 9. - i as f32 * 0.6;
            c
        })
        .collect::<Vec<_>>();
        diversify(&mut items, 3);
        assert_eq!(
            items.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            [
                "他恢复得很快",
                "她恢复得很快",
                "他回复得很快",
                "它恢复得很快",
                "他恢复的很快"
            ]
        );
        items.swap(2, 3);
        items[3].score -= 2.;
        diversify(&mut items, 3);
        assert_eq!(items[2].text, "它恢复得很快");
    }

    #[test]
    fn keep_the_best_unique_display_for_each_range() {
        let mut v = vec![
            Candidate::literal("好", 3),
            Candidate::literal("你", 2),
            Candidate::literal("你", 2),
            Candidate::literal("你", 3),
            Candidate::literal("他", 3),
        ];
        v[0].score = 4.;
        v[1].score = 2.;
        v[2].score = 3.;
        v[3].score = 1.;
        sort_unique(&mut v, 3);
        let displayed = v
            .iter()
            .map(|p| (p.text.as_str(), p.end, p.score))
            .collect::<Vec<_>>();
        assert_eq!(displayed, [("好", 3, 4.), ("你", 2, 3.), ("你", 3, 1.)]);
        unique(&mut v, 0);
        assert!(v.is_empty());
    }
    #[test]
    fn indexed_completion_matches_exhaustive_ranking() {
        let cfg = Config {
            completion: true,
            ..Config::default()
        };
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let resources = Resources::load(&root, &cfg).unwrap();
        let q = Query {
            res: &resources,
            context: ['\0'; 2],
            rank: Ranker {
                config: &cfg,
                personal: None,
                now: 0,
                model: &resources.model,
            },
        };
        for prefix in ["sh", "nih", "nihao", "xin", "tian", "xinjiapoguol", "zzzz"] {
            let mut expected = Vec::new();
            for (code, ids) in &resources.base.codes {
                if code.starts_with(prefix) && code.len() > prefix.len() {
                    q.push(
                        resources.base.entry(ids[0]),
                        prefix,
                        false,
                        Kind::Completion,
                        (code.len() - prefix.len()) as f32,
                        &mut expected,
                    );
                }
            }
            sort_unique(&mut expected, 5);
            let visible = |items: Vec<Candidate>| {
                items
                    .into_iter()
                    .map(|c| (c.text, c.end, c.score))
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                visible(q.completions(prefix)),
                visible(expected),
                "{prefix}"
            );
        }
    }
}
