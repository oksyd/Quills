use super::{
    dictionary::{BOS, EOS, LanguageModel, gram},
    learning::{Personal, Preference, preference_key},
};
use crate::config::Config;

pub struct Ranker<'a> {
    pub config: &'a Config,
    pub personal: Option<&'a Personal>,
    pub model: &'a LanguageModel,
    pub now: u64,
}

// All links with a common prefix or suffix share these lookups. The
// character next to the boundary is always first, on either side.
#[derive(Clone, Copy)]
pub(super) struct Edge {
    near: char,
    far: char,
    frequency: f32,
    conditional: f32,
}

impl Ranker<'_> {
    /// Discount a hand-tuned lookup weight when this token is only a
    /// fragment of a composition. Keep learning and preference scores intact.
    pub fn composition_cost(&self, text: &str, weight: u32) -> f32 {
        if !self.model.available() {
            return 0.;
        }
        let mut chars = text.chars();
        let Some(a) = chars.next().filter(|&c| super::pinyin::is_han(c)) else {
            return 0.;
        };
        let b = chars.next();
        let cap = match (b, chars.next(), chars.next()) {
            (None, _, _) => self.frequency(a) + 8.,
            (Some(b), None, _) => 12. * (self.model.observations(gram('\0', a, b)) + 1.),
            (Some(b), Some(c), None) => 12. * (self.model.observations(gram(a, b, c)) + 3.),
            _ => return 0.,
        };
        let weight = weight as f32;
        let discount = headword(weight) - headword(weight.min(cap));
        // Multi-character headwords received a larger lexical prior at
        // compile time. Partially offset it when comparing segmentations.
        let offset = if b.is_some() {
            2.66
        } else {
            let isolated = self.model.observations(gram('\0', a, '\0'));
            if isolated > 0. {
                0.35 + 0.8 * ((cap + 16.) / (isolated + 24.)).ln().clamp(-1.5, 3.)
            } else {
                0.
            }
        };
        0.7 * discount + offset
    }

    pub fn lexical(&self, weight: u32, key: &str, user: bool) -> f32 {
        let mut score = if !user && key.starts_with(super::pinyin::is_han) {
            headword(weight as f32)
        } else {
            (weight as f32).ln_1p() * 2.25 - 28.
        };
        if let Some(p) = self.personal {
            if user {
                score += 25.0;
            }
            if let Some(stat) = p.stats.get(key) {
                score += stat.bonus(self.now);
            }
        }
        score
    }
    pub fn preference(&self, input: &str, key: &str) -> Option<f32> {
        let Some(p) = self.personal.filter(|p| !p.prefs.is_empty()) else {
            return Some(0.);
        };
        match p
            .prefs
            .get(&preference_key(self.config.scheme.name(), input, key))
        {
            Some(Preference::Hide) => None,
            Some(Preference::Demote) => Some(-24.),
            Some(Preference::Pin(order)) => Some(1000. - (*order as f32).min(500.)),
            _ => Some(0.),
        }
    }

    fn frequency(&self, c: char) -> f32 {
        self.model.frequency(c)
    }

    // Sentence boundaries are evidence only when choosing the final beam.
    // Adding a terminal cost to intermediate columns would bias later edits.
    pub fn edges(&self, text: &str) -> f32 {
        let first = text.chars().next().unwrap_or_default();
        let last = text.chars().next_back().unwrap_or_default();
        if !super::pinyin::is_han(first) || !super::pinyin::is_han(last) {
            return 0.;
        }
        let start = self.model.observations(gram('\0', BOS, first));
        let end = self.model.observations(gram('\0', last, EOS));
        let log_proportion = |n: f32, total: f32| ((n + 1.) / (total + 25.)).ln().max(-6.);
        1.125 * log_proportion(start, self.frequency(first))
            + 1.5 * log_proportion(end, self.frequency(last))
    }

    pub(super) fn left(&self, [a, b]: [char; 2]) -> Edge {
        self.edge(b, a, gram('\0', a, b))
    }
    pub(super) fn right(&self, text: &str) -> Edge {
        let mut chars = text.chars();
        let c = chars.next().unwrap_or_default();
        let d = chars.next().unwrap_or_default();
        self.edge(c, d, gram('\0', c, d))
    }
    fn edge(&self, near: char, far: char, pair: u64) -> Edge {
        let frequency = self.frequency(near) + 1.;
        let far = if super::pinyin::is_han(far) {
            far
        } else {
            '\0'
        };
        let conditional = if far == '\0' {
            0.
        } else {
            self.model.observations(pair) / frequency
        };
        Edge {
            near,
            far,
            frequency,
            conditional,
        }
    }
    pub fn context(&self, prev: [char; 2], text: &str) -> f32 {
        if prev[1] == '\0' {
            return 0.;
        }
        self.transition(self.left(prev), self.right(text))
    }

    pub(super) fn transition(&self, left: Edge, right: Edge) -> f32 {
        let (a, b, c, d) = (left.far, left.near, right.near, right.far);
        if !self.model.available() || !super::pinyin::is_han(b) || !super::pinyin::is_han(c) {
            return 0.;
        }
        let pair = self.model.observations(gram('\0', b, c));
        // Use the additional evidence supplied by a third character. Under
        // conditional independence, E[abc] = count(ab) * count(bc) / count(b).
        // Smoothing avoids an outsized reward for a single rare occurrence.
        let extra = |observed: f32, expected: f32| ((observed + 0.5) / (expected + 0.5)).ln();
        let before = if a == '\0' {
            0.
        } else {
            extra(
                self.model.observations(gram(a, b, c)),
                left.conditional * pair,
            )
        };
        let after = if d == '\0' {
            0.
        } else {
            extra(
                self.model.observations(gram(b, c, d)),
                right.conditional * pair,
            )
        };
        // Back off to the independent character frequencies for rare
        // pairs. Keep a small floor for unseen words and proper names.
        let expected = (left.frequency + 15.) * (right.frequency + 15.) / self.model.mass();
        let evidence = ((pair + 0.3 * expected + 0.01) / (1.3 * expected + 0.01)).ln();
        // Positive evidence from a pair with an intervening character can
        // keep a low-frequency prefix alive until its next word arrives.
        let skip = |a: char, c: char| {
            if a == '\0' || c == '\0' {
                return 0.;
            }
            let n = self.model.observations(gram(a, '\0', c));
            if n == 0. {
                return 0.;
            }
            let avg = (self.frequency(a) + 16.) * (self.frequency(c) + 16.) / self.model.mass();
            ((n + 0.3 * avg + 0.05) / (1.3 * avg + 0.05))
                .ln()
                .clamp(-0.8, 3.)
        };
        let phrase = super::dictionary::fourgram([a, b, c, d]).map_or(0., |k| {
            let n = self.model.observations(k);
            (3.0 * n).ln_1p().min(4.)
        });
        (evidence * 2.025 + before * 1.8 + after * 1.44).min(13.5) - 1.
            + phrase
            + 0.7 * (skip(a, c) + skip(b, d))
    }
}

pub(super) fn lexical_gain(phrase: u32, word: u32) -> f32 {
    if phrase == word {
        0.
    } else {
        headword(phrase as f32) - headword(word as f32)
    }
}

fn headword(weight: f32) -> f32 {
    let base = weight.ln_1p() * 2.25 - 28.;
    if weight > 12_000. {
        base - 1.25 * (weight / 12_000.).ln()
    } else {
        base
    }
}

fn placement_verb(c: char) -> bool {
    "放留住坐站写寫贴貼挂掛装裝存".contains(c)
}

/// Latin names are absent from the character model. Prefer constructions
/// that take a noun between their two halves. A complete sentence can also
/// supply weak evidence from the character transition across the name.
pub(super) fn across_name([a, b]: [char; 2], after: &str, transition: f32) -> f32 {
    if b == '在' && after.starts_with(['里', '裡', '中', '上', '下', '内', '內']) {
        return if placement_verb(a) { 15. } else { 6. };
    }
    let mut score = transition.clamp(-4., 5.);
    if "这這那哪一两兩每几幾".contains(a) && "个個段份条條款行台本套项項种種篇".contains(b)
    {
        score += 8.;
    }
    if b == '用'
        && after.starts_with([
            '写', '寫', '读', '讀', '做', '编', '編', '建', '调', '調', '查', '改', '画', '畫',
        ])
    {
        score += 6.;
    }
    score
}

pub(super) fn sequential_actions(text: &str) -> bool {
    let Some((before, rest)) = text.split_once('先') else {
        return false;
    };
    if before.ends_with(['优', '领', '祖', '領', '優'])
        || rest.starts_with(['生', '进', '進', '后', '後', '前'])
    {
        return false;
    }
    let Some((action, next)) = rest.split_once('再') else {
        return false;
    };
    // A location after a placement verb is much more likely to need 在.
    !action.is_empty() && !next.is_empty() && !action.ends_with(placement_verb)
}

#[cfg(test)]
#[test]
fn sequential_actions_require_two_clauses() {
    for text in ["先了解再决定", "请先吃饭再出门", "先打开IDE再编译"] {
        assert!(sequential_actions(text));
    }
    for text in [
        "先生再见",
        "先再说",
        "请先看看再",
        "优先再考虑",
        "先把东西放再门口",
    ] {
        assert!(!sequential_actions(text));
    }
}
