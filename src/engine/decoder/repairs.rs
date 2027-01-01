//! One-edit paths share the regular search beam. Only an exact neighbour
//! can extend a repair, so multiple edits never compound in one conversion.
use super::{BEAM, Candidate, Column, Kind, Query, TOKEN_LIMIT, last_two, pinyin, sort_unique};
use crate::engine::dictionary::gram;

impl Query<'_> {
    pub(super) fn correct(&self, input: &str, out: &mut Vec<Candidate>, competing: bool) {
        pinyin::corrections(input, |variant, cost| {
            let base = &self.res.base;
            if !competing {
                self.exact(base, input, variant, Kind::Correction, cost, out);
            } else if let Some(ids) = base.codes.get(variant) {
                // An existing exact path deserves a higher burden of proof.
                // Prefer common initial/final slips over changing a vowel.
                let penalty = if pinyin::close_spelling(input, variant) {
                    3.
                } else {
                    10.
                };
                for &id in ids.iter().take(8) {
                    let e = base.entry(id);
                    if e.weight >= 250 && e.py.contains(' ') {
                        self.push(e, input, false, Kind::Correction, cost + penalty, out);
                    }
                }
            }
        });
    }

    // Short input alone must not trigger correction. Require an observed
    // join to a fully spelled neighbour before adding a syllable repair.
    fn syllable_repairs(&self, raw: &str, accepted: impl Fn(char) -> bool) -> Vec<Candidate> {
        let base = &self.res.base;
        let mut found = vec![];
        pinyin::edits(raw, |code, cost| {
            if code.len() < 2 || !base.syllables.contains(code) {
                return;
            }
            let Some(ids) = base.codes.get(code) else {
                return;
            };
            for &id in ids.iter().take(5) {
                let entry = base.entry(id);
                if entry.py == code
                    && entry.weight >= 200
                    && entry.text.chars().next().is_some_and(&accepted)
                {
                    self.push(entry, raw, false, Kind::Correction, cost + 3., &mut found);
                }
            }
        });
        found
    }
    pub(super) fn leading_repairs(
        &self,
        prefix: &str,
        tokens: &[Candidate],
        end: usize,
        out: &mut Vec<Candidate>,
    ) {
        let valid = self.res.base.syllables.contains(prefix);
        let words: Vec<_> = tokens
            .iter()
            .filter(|c| {
                c.kind == Kind::Exact
                    && (!valid || c.text.chars().nth(1).is_some())
                    && c.text.chars().all(pinyin::is_han)
            })
            .take(4)
            .cloned()
            .collect();
        if words.is_empty() {
            return;
        }
        let mut paths = self.syllable_repairs(prefix, |x| {
            words.iter().any(|w| {
                let mut tail = w.text.chars();
                let Some(y) = tail.next() else { return false };
                if let Some(z) = tail.next() {
                    self.rank.model.observations(gram(x, y, z)) >= 1.
                } else {
                    self.rank.model.observations(gram('\0', x, y)) >= 20.
                }
            })
        });
        if !paths.is_empty() {
            self.prune_tokens(&mut paths);
            self.join(
                &Column {
                    paths,
                    ..Column::default()
                },
                &words,
                end,
                out,
            );
        }
    }

    fn short_repairs(&self, suffix: &str, prefixes: &[Candidate]) -> Vec<Candidate> {
        if self.res.base.syllables.contains(suffix) {
            return vec![];
        }
        let Some(prefix) = prefixes.iter().take(3).find(|p| p.kind == Kind::Exact) else {
            return vec![];
        };
        let [a, b] = last_two(&prefix.text);
        if !pinyin::is_han(a) || !pinyin::is_han(b) {
            return vec![];
        }
        self.syllable_repairs(suffix, |c| {
            self.rank.model.observations(gram(a, b, c)) >= 0.5
        })
    }

    pub(super) fn repair_suffix(&self, raw: &str, cols: &[Column], paths: &mut Vec<Candidate>) {
        // A typo after a valid prefix cannot be repaired by looking up
        // edits of the whole buffer. Retry only a short suffix, without
        // crossing explicit boundaries. A very rare reading may hide a
        // dropped key, even if the raw spelling is technically valid.
        let exact = paths
            .iter()
            .filter(|p| p.kind == Kind::Exact)
            .max_by(|a, b| a.score.total_cmp(&b.score));
        let weak_end = exact.is_some_and(|p| {
            p.text
                .chars()
                .next_back()
                .is_some_and(|c| self.res.model.frequency(c) < 8.)
        });
        let competing = exact.is_some() && !weak_end;
        for start in raw.len().saturating_sub(12).max(1)..=raw.len() - 2 {
            let prefixes = &cols[start - 1].paths;
            if !prefixes
                .iter()
                .take(if competing { 3 } else { BEAM })
                .any(|p| p.kind == Kind::Exact)
            {
                continue;
            }
            let mut corrections = if raw.len() - start < 4 {
                self.short_repairs(&raw[start..], prefixes)
            } else {
                let mut tokens = Vec::new();
                self.correct(&raw[start..], &mut tokens, competing);
                tokens
            };
            if corrections.is_empty() {
                continue;
            }
            for c in &mut corrections {
                c.score -= c.composition_cost;
            }
            sort_unique(&mut corrections, TOKEN_LIMIT);
            self.join(&cols[start - 1], &corrections, raw.len(), paths);
        }
    }
}
