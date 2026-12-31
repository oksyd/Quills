//! Linear features for comparing full-pinyin paths. Each feature is a sum
//! over the path, so the model can learn from differences between spellings.
use super::{
    decoder::Candidate,
    dictionary::{BOS, EOS, LanguageModel, class_key, gram, long_class_key},
};
pub const DIM: usize = 135;
pub type Features = [f32; DIM];
// A single keypress typically compares many sentences differing by one
// character. Cache the raw counts for that comparison only. Colliding
// slots simply cause another lookup and never alias two observations.
pub struct Evidence<'a> {
    model: &'a LanguageModel,
    slots: [std::cell::Cell<(u64, u32)>; 512],
}
impl<'a> Evidence<'a> {
    pub fn new(model: &'a LanguageModel) -> Self {
        Self {
            model,
            slots: [const { std::cell::Cell::new((u64::MAX, 0)) }; 512],
        }
    }
    fn count(&self, key: u64) -> u32 {
        let slot = &self.slots[(key.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 55) as usize];
        let (k, n) = slot.get();
        if k == key {
            return n;
        }
        let n = self.model.count(key);
        slot.set((key, n));
        n
    }
    fn observations(&self, key: u64) -> f32 {
        self.model.scale(self.count(key))
    }
    fn mass(&self) -> f32 {
        self.model.mass()
    }
    fn frequency(&self, c: char) -> f32 {
        self.model.frequency(c)
    }
}

pub fn features(model: &Evidence, path: &Candidate, prefix: Option<&mut f32>) -> Features {
    let mut f = [0.; DIM];
    f[0] = path.score;
    f[1] = path.keys.len() as f32;
    let mut a = '\0';
    let mut older = '\0';
    let mut b = BOS;
    let mut prev = 0.;
    let mut pair = 0.;
    let mut boundary = true;
    let mut tags = ClassHistory::default();
    let mut segmentation = [0.; 2];
    let mut words = [Segmentation::default(); 4];
    let mut domain = 0.;
    let mut last_bias = 0.;
    let mut recent = ['\0'; 8];
    for key in &path.keys {
        let Some((text, _)) = key.split_once('\t') else {
            continue;
        };
        let entry = class_key(text).map_or(0, |k| model.count(k));
        tags.add(model, class(entry), &mut f[47..57]);
        let len = text.chars().count();
        if len <= 4 {
            let value = (entry >> 16) as f32;
            let i = match len {
                1 => 62,
                2 => 66,
                _ => 94,
            };
            f[i] += value.ln_1p();
            f[i + 1] += f32::from(value > 0.);
            f[i + 2] += f32::from(value > 10.);
            f[i + 3] += f32::from(value > 100.);
        }
        f[2] += f32::from(len == 1);
        f[3] += f32::from(len >= 3);
        for (j, c) in text.chars().enumerate() {
            // The training windows exclude immediate neighbors. Count
            // positive and negative evidence separately so a single
            // surprising combination cannot swamp a common construction.
            for (i, &x) in recent.iter().enumerate().skip(1) {
                if x == '\0' {
                    break;
                }
                let n = model.count(gram(x.min(c), '\x04', x.max(c))) as u8 as i8;
                if n != 0 {
                    let index = 86 + 4 * usize::from(i > 2) + 2 * usize::from(n < 0);
                    f[index] += f32::from(n) / 24.;
                    f[index + 1] += 1.;
                }
            }
            recent.rotate_right(1);
            recent[0] = c;
            // The low and high bytes store dialogue and news counts in
            // units of 1/12 nat. A missing record contributes no preference.
            let profile = |x| {
                let v = model.count(gram(x, '\x05', c));
                [(v & 255) as f32 / 12., (v >> 8) as f32 / 12.]
            };
            let totals = profile('\0');
            let pair_profile = profile(b);
            for i in 0..2 {
                let v = pair_profile[i];
                f[115 + i] += totals[i];
                f[117 + i] += v;
                f[119 + i] += f32::from(v > 0.);
                f[121 + i] += f32::from(v > 0. && j > 0);
                f[123 + i] += (v - totals[i]).max(-7.);
                f[125 + i] += f32::from(v > 0. && pair_profile[1 - i] == 0.);
                f[127 + i] += f32::from(totals[i] > 0.);
            }
            // Account for the log ratio of corpus sizes. Separate pairs
            // sharing a character from the rest of the sentence.
            let bias = if pair_profile == [0., 0.] {
                0.
            } else {
                (pair_profile[0].max(3.) - pair_profile[1].max(3.) - 0.43).clamp(-3., 3.)
            };
            f[129] += bias.abs();
            f[130] += bias * (domain - last_bias);
            f[131] += bias * last_bias;
            domain += bias;
            last_bias = bias;
            f[132] += bias;
            f[133] += f32::from(pair_profile[0] > 0. && pair_profile[1] > 0.);
            f[134] += if j == 0 { 0. } else { bias };
            let freq = model.frequency(c);
            let alone = model.observations(gram('\0', c, '\0'));
            let joint = model.observations(gram('\0', b, c));
            // Compare against an independent segmentation into one- and
            // two-character words. In particular a plausible word may
            // straddle the boundary chosen by the first search pass.
            let single_entry = model.count(gram('\0', '\x01', c));
            let double_entry = if b == BOS {
                0
            } else {
                model.count(gram(b, '\x01', c))
            };
            let single = (single_entry >> 16) as f32;
            let compound = (double_entry >> 16) as f32;
            // ln of the total token mass in the independent frequency list.
            const LOG_MASS: f32 = 17.9;
            let split = segmentation[0] + (single + 0.6).ln() - LOG_MASS;
            let best = if compound == 0. {
                split
            } else {
                split.max(segmentation[1] + compound.ln() - LOG_MASS)
            };
            segmentation = [best, segmentation[0]];
            // Estimate a second segmentation independently of the decoder's
            // chosen word boundaries. Only the four most recent best paths
            // can participate in the next comparison.
            let lookup = |chars| long_class_key(chars).map_or(0, |k| model.count(k));
            let three = if !matches!(a, '\0' | BOS) {
                lookup([a, b, c, BOS])
            } else {
                0
            };
            let four = if !matches!(older, '\0' | BOS) {
                lookup([older, a, b, c])
            } else {
                0
            };
            let mut state = words[0];
            state.score += (single + 0.6).ln() - LOG_MASS;
            let mut winner = single_entry;
            for (i, candidate) in [double_entry, three, four].into_iter().enumerate() {
                let n = (candidate >> 16) as f32;
                if n > 0. {
                    let score = words[i + 1].score + n.ln() - LOG_MASS;
                    if i > 0 {
                        let k = 98 + 2 * (i - 1);
                        f[k] += n.ln_1p();
                        f[k + 1] += 1.;
                        f[102] += f32::from(j <= i);
                    }
                    if score > state.score {
                        state = words[i + 1];
                        state.score = score;
                        winner = candidate;
                    }
                }
            }
            state.history.add(model, class(winner), &mut state.features);
            state.length += 1;
            words.rotate_right(1);
            words[0] = state;
            f[70] += single.ln_1p();
            f[71] += compound.ln_1p();
            f[72] += f32::from(compound > 0.);
            f[73] = best;
            f[74] += f32::from(compound > 2.);
            f[75] += f32::from(joint < 0.5);
            f[76] += f32::from(joint < 0.1);
            f[77] += f32::from(freq < 24.);
            f[78] += f32::from(alone < 1.);
            f[61] += 1.;
            f[4] += freq.ln_1p();
            f[5] += alone.ln_1p();
            f[6] += f32::from(freq < 3.);
            if len == 1 {
                f[7] += freq.ln_1p();
                f[8] += alone.ln_1p();
                f[9] += f32::from(alone == 0.);
            }
            if b == BOS {
                edge(&mut f[10..14], joint, freq);
            } else {
                let index = if j == 0 { 14 } else { 19 };
                let expected = (freq + 1.) * (prev + 1.) / model.mass();
                joint_features(&mut f[index..index + 5], joint, expected);
                let triple = model.observations(gram(a, b, c));
                let bigram = (joint + 40. * (freq + 0.1) / model.mass()) / (prev + 40.);
                let trigram = (triple + 2. * bigram) / (pair + 2.);
                f[79] += trigram.ln();
                f[80] += bigram.ln();
                f[81] += f32::from(triple > 0.);
                f[82] += ((triple + 0.04) / (joint.min(pair) + 0.04)).ln();
                f[83] += f32::from(j == 0 && compound > 0.);
                f[84] += f32::from(compound == 0. && single == 0.);
                f[85] += f32::from(triple > 0. && compound > 0.);
                let expected = pair * joint / prev.max(0.1);
                let index = if a == BOS {
                    24
                } else if j == 0 && boundary {
                    29
                } else {
                    34
                };
                joint_features(&mut f[index..index + 5], triple, expected);
                f[39] += f32::from(b == c);
                if a != BOS {
                    let skip = model.observations(gram(a, '\0', c));
                    let expected = (model.frequency(a) + 16.) * (freq + 16.) / model.mass();
                    joint_features(&mut f[42..47], skip, expected);
                }
            }
            longer(model, &mut f, [older, a, b, c]);
            older = a;
            (a, b, prev, pair, boundary) = (b, c, freq, joint, j == 0);
        }
    }
    f[130] /= f[61].max(1.);
    let mut state = words[0];
    f[103] = state.score - segmentation[0];
    f[104] = state.length as f32;
    if let Some(prefix) = prefix {
        f[105..115].copy_from_slice(&state.features);
        *prefix = dot(&f, &WEIGHTS) / WEIGHTS[0] - path.score;
    }
    longer(model, &mut f, [older, a, b, EOS]);
    let end = model.observations(gram('\0', b, EOS));
    let last = model.observations(gram(a, b, EOS));
    f[40] = ((end + 0.2) / (prev + 1.)).ln();
    f[41] = ((last + 0.1) / (pair + 0.25)).ln();
    tags.add(model, '\u{e002}', &mut f[47..57]);
    state.history.add(model, '\u{e002}', &mut state.features);
    f[105..115].copy_from_slice(&state.features);
    f
}
fn longer(model: &Evidence, f: &mut Features, [a, b, c, d]: [char; 4]) {
    let Some(key) = super::dictionary::fourgram([a, b, c, d]) else {
        return;
    };
    let obs = model.observations(key);
    if obs > 0. {
        let expected = model.observations(gram(a, b, c)) * model.observations(gram(b, c, d))
            / model.observations(gram('\0', b, c)).max(0.1);
        f[57] += 1.;
        f[58] += obs.ln_1p();
        f[59] += expected.ln_1p();
        f[60] += f32::from(a == BOS || d == EOS);
    }
}

fn class(entry: u32) -> char {
    char::from_u32(entry & 0xffff)
        .filter(|v| ('\u{e003}'..='\u{f8ff}').contains(v))
        .unwrap_or('\u{e000}')
}

#[derive(Default, Clone, Copy)]
struct Segmentation {
    score: f32,
    history: ClassHistory,
    features: [f32; 10],
    length: usize,
}

#[derive(Default, Clone, Copy)]
struct ClassHistory {
    previous: char,
    last: char,
    pair: f32,
}
impl ClassHistory {
    fn add(&mut self, m: &Evidence, c: char, f: &mut [f32]) {
        let (a, b) = (
            self.previous,
            if self.last == '\0' {
                '\u{e001}'
            } else {
                self.last
            },
        );
        let n = |a, b, c| m.count(gram(a, b, c)) as f32;
        let total = n('\0', '\0', b).max(1.);
        let p = n('\0', b, c);
        f[0] += f32::from(c == '\u{e000}');
        f[1] += n('\0', '\0', c).ln_1p();
        f[2] += p.ln_1p();
        f[3] += f32::from(p > 0.);
        f[4] += ((p + 0.01) / (total + 1.)).ln();
        if a != '\0' {
            let triple = n(a, b, c);
            joint_features(&mut f[5..10], triple, p * self.pair / total);
        }
        (self.previous, self.last, self.pair) = (b, c, p);
    }
}
fn edge(out: &mut [f32], n: f32, total: f32) {
    out[0] += n.ln_1p();
    out[1] += (n + 0.05).ln();
    out[2] += total.ln_1p();
    out[3] += f32::from(n > 0.);
}
fn joint_features(out: &mut [f32], n: f32, expected: f32) {
    out[0] += f32::from(n > 0.);
    out[1] += (n + 0.03).ln();
    out[2] += n.ln_1p();
    out[3] += (n + expected * 0.3 + 0.01).ln();
    out[4] += (expected + 0.03).ln();
}
pub fn dot(x: &Features, w: &Features) -> f32 {
    x.iter().zip(w).map(|(a, b)| a * b).sum()
}

// Reproduce with tools fit on the inputs in resources/manifest.txt.
pub const WEIGHTS: Features = [
    0.2220418,
    0.17704141,
    -0.21975325,
    -0.51222664,
    0.104958706,
    0.40093318,
    -0.16120403,
    0.15603215,
    0.089391775,
    -0.2807691,
    0.37905085,
    0.45920023,
    -0.37664434,
    0.12175924,
    0.2975906,
    0.09854915,
    0.12821728,
    -0.046513397,
    -0.05086168,
    -0.07090014,
    0.16738048,
    0.065649115,
    0.16337422,
    -0.046194438,
    -0.06635577,
    0.12932122,
    0.22532195,
    0.09640092,
    -0.33834773,
    0.2377034,
    -0.10441073,
    0.0006855174,
    0.2524117,
    -0.2645106,
    0.056075655,
    0.09732404,
    0.12250207,
    0.10093214,
    -0.37080446,
    0.010060642,
    0.17675391,
    0.64776206,
    0.16833664,
    0.017516518,
    -0.08772419,
    -0.0058533885,
    0.060206432,
    0.74331933,
    -0.231686,
    0.053441253,
    -0.34895784,
    0.13129716,
    -0.12968703,
    -0.006516474,
    0.044774614,
    0.10740738,
    -0.13704339,
    0.6250651,
    0.18275122,
    -0.24005792,
    -0.096936375,
    0.21614575,
    -0.012080486,
    -0.09767637,
    -0.06280522,
    0.14165145,
    -0.054257307,
    -0.04373553,
    -0.083034165,
    0.23637591,
    -0.3060412,
    -0.07185174,
    0.026388528,
    0.0539314,
    0.1180594,
    0.004012699,
    -0.023573097,
    -0.12827088,
    -0.22082263,
    0.037119523,
    0.15639377,
    0.114714235,
    0.030562172,
    0.27424338,
    -0.2065403,
    0.18102708,
    0.42282158,
    -0.17511085,
    0.008963148,
    -0.17979974,
    0.5688954,
    -0.2518928,
    0.19549638,
    -0.030218886,
    -0.00729734,
    -0.21744327,
    0.008828044,
    -0.032398492,
    -0.21086559,
    0.12207848,
    -0.31957266,
    -0.01258319,
    0.53895706,
    0.1940734,
    0.71860594,
    -0.31749967,
    -0.1594796,
    0.06893929,
    0.16459912,
    0.09318645,
    -0.018240994,
    -0.02239074,
    0.10466384,
    0.17855804,
    -0.26849255,
    -0.054019313,
    -0.23976916,
    -0.043305065,
    -0.0685548,
    0.23324037,
    0.26274118,
    -0.11665928,
    0.2859392,
    -0.0581493,
    -0.016394388,
    0.019419836,
    0.122082636,
    0.2178354,
    0.49163684,
    -0.08627555,
    0.05439835,
    -0.039907183,
    -0.007340615,
    0.22433981,
    -0.028683795,
];

#[cfg(all(test, feature = "tools"))]
mod tests {
    use super::*;
    use crate::engine::{decoder::Kind, dictionary::pack_counts};
    use std::{collections::BTreeMap, fs};

    #[test]
    fn independent_word_history_can_cross_decoder_boundaries() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let file = root.path().join("words.qlm");
        let mut rows = BTreeMap::from([(class_key("输入法").unwrap(), (30 << 16) | 0xe003)]);
        for c in "输入法".chars() {
            rows.insert(gram('\0', '\0', c), 100);
        }
        fs::write(&file, pack_counts(&rows)?)?;
        let model = LanguageModel::open(&file)?;
        let cache = Evidence::new(&model);
        let mut split = Candidate {
            text: "输入法".into(),
            keys: vec!["输入\tshu ru".into(), "法\tfa".into()],
            end: 7,
            kind: Kind::Exact,
            topics: 0,
            score: 0.,
            composition_cost: 0.,
            fluency: None,
        };
        let mut priority = 0.;
        let a = features(&cache, &split, Some(&mut priority));
        split.keys = vec!["输入法\tshu ru fa".into()];
        let b = features(&cache, &split, None);
        assert!(a.iter().chain(&b).all(|v| v.is_finite()) && priority.is_finite());
        assert_eq!(a[95], 0.);
        assert_eq!(b[95], 1.);
        assert_eq!(a[102], 1.);
        assert_eq!(b[102], 0.);
        assert!(a[103] > 0.);
        assert_eq!(a[104], 1.);
        assert_eq!(&a[103..115], &b[103..115]);
        Ok(())
    }
}
