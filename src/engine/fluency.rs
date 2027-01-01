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
    0.22230528,
    0.17495278,
    -0.21614799,
    -0.5023053,
    0.1052711,
    0.40249044,
    -0.15970534,
    0.15828794,
    0.089424856,
    -0.2795079,
    0.38100496,
    0.46098867,
    -0.378404,
    0.1219733,
    0.29999357,
    0.100011736,
    0.13005693,
    -0.047642507,
    -0.05052259,
    -0.06712383,
    0.16872673,
    0.064933464,
    0.1615637,
    -0.042558394,
    -0.06748181,
    0.124573685,
    0.22589271,
    0.09483137,
    -0.33367854,
    0.2426918,
    -0.10605085,
    -0.0040794886,
    0.25290003,
    -0.26269197,
    0.051859155,
    0.10144976,
    0.11863779,
    0.096856244,
    -0.37007365,
    0.015585657,
    0.17577645,
    0.6483637,
    0.16992508,
    0.018139869,
    -0.08697081,
    -0.0073769027,
    0.059571404,
    0.7300095,
    -0.23215885,
    0.055407472,
    -0.34892997,
    0.13592668,
    -0.12971026,
    -0.0056843567,
    0.046622597,
    0.106395476,
    -0.14251451,
    0.62587756,
    0.18231641,
    -0.23853719,
    -0.09897282,
    0.21736561,
    -0.014608509,
    -0.09453844,
    -0.059539363,
    0.14151613,
    -0.0507507,
    -0.04374104,
    -0.09287851,
    0.23526818,
    -0.30698448,
    -0.0704283,
    0.027124984,
    0.052747767,
    0.11580948,
    0.004183046,
    -0.025062729,
    -0.13200532,
    -0.22933526,
    0.03705215,
    0.15698825,
    0.11384115,
    0.031544324,
    0.26487553,
    -0.20550664,
    0.18133748,
    0.41926995,
    -0.1715859,
    0.0038965086,
    -0.18273373,
    0.569394,
    -0.25391406,
    0.19830069,
    -0.027680106,
    -0.012184599,
    -0.21305713,
    0.014894183,
    -0.032462843,
    -0.20344794,
    0.12348564,
    -0.31325653,
    0.0026343162,
    0.552447,
    0.18859588,
    0.72364736,
    -0.31628335,
    -0.15967606,
    0.06826094,
    0.16459028,
    0.09031785,
    -0.016305316,
    -0.024019917,
    0.10258972,
    0.18055978,
    -0.26487076,
    -0.056365535,
    -0.23911911,
    -0.043735515,
    -0.06853304,
    0.23255873,
    0.26404685,
    -0.11162308,
    0.28054526,
    -0.058559444,
    -0.017433858,
    0.011771265,
    0.12327745,
    0.2059902,
    0.5047716,
    -0.08670856,
    0.053652998,
    -0.039454814,
    -0.0061141206,
    0.22532909,
    -0.029858263,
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
