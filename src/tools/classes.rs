//! Train class transitions on the same clauses as the dialogue model.
//! The word-to-class index and transition counts share the existing gram
//! format, but neither is scaled like the character probabilities.
use super::{Stats, dictionary::class_key, gram, is_han};
use anyhow::{Result, ensure};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const UNKNOWN: char = '\u{e000}';
const BEGIN: char = '\u{e001}';
const END: char = '\u{e002}';
const FIRST: u32 = 0xe003;

pub(super) fn train(lexical: &str, sentences: &[String], stats: &mut Stats) -> Result<()> {
    let mut rows = Vec::new();
    let mut singles = Vec::new();
    let mut names = BTreeSet::new();
    let mut total = 0_u64;
    for (i, line) in lexical.lines().enumerate() {
        let mut fields = line.split_ascii_whitespace();
        let (Some(text), Some(count), Some(pos), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            anyhow::bail!("malformed part-of-speech record on line {}", i + 1)
        };
        if !text.chars().all(is_han) {
            continue;
        }
        let n: u32 = count.parse()?;
        ensure!(
            n > 0 && pos.is_ascii(),
            "invalid part-of-speech record on line {}",
            i + 1
        );
        total += u64::from(n);
        rows.push((text, n, pos));
        if text.chars().count() == 1 {
            singles.push((std::cmp::Reverse(n), text));
        }
        names.insert(pos);
    }
    ensure!(total > 0, "part-of-speech table contains no Han words");
    // Lexicalize frequent short function words. Sort both ties and class
    // names independently of file order and randomized hash iteration.
    singles.sort_unstable();
    names.extend(singles.into_iter().take(100).map(|(_, text)| text));
    ensure!(
        names.len() <= (0xf900 - FIRST) as usize,
        "too many part-of-speech classes"
    );
    let ids: BTreeMap<_, _> = names
        .into_iter()
        .enumerate()
        .map(|(i, name)| (name, char::from_u32(FIRST + i as u32).unwrap()))
        .collect();
    let mut additions = BTreeMap::new();
    let mut words = HashMap::with_capacity(rows.len());
    let mut longest = 1;
    let normalizer = (total as f64).ln();
    for (text, n, pos) in rows {
        let class = if let Some(key) = class_key(text) {
            let id = ids.get(text).copied().unwrap_or(ids[pos]);
            // Only the lower half is a class ID. The independent word
            // count fits in the same entry, so lexical evidence does not
            // require another heap index in the input service.
            additions.insert(key, id as u32 | (n.min(u16::MAX as u32) << 16));
            id
        } else {
            UNKNOWN
        };
        longest = longest.max(text.chars().count());
        let score = (n as f64).ln() - normalizer;
        ensure!(
            words.insert(text, (score, class)).is_none(),
            "duplicate dictionary entry {text}"
        );
    }

    let mut offsets = Vec::new();
    let mut best = Vec::new();
    for line in sentences {
        for clause in line.split(|c| !is_han(c)).filter(|s| !s.is_empty()) {
            offsets.clear();
            offsets.extend(clause.char_indices().map(|(i, _)| i));
            let len = offsets.len();
            offsets.push(clause.len());
            // Suffix Viterbi. Each state stores the score, next character
            // offset and class. Prefer the longer word on an exact tie.
            best.resize(len + 1, (0., 0, UNKNOWN));
            best[len] = (0., len, END);
            for i in (0..len).rev() {
                let mut winner = (best[i + 1].0 - normalizer - 1., i + 1, UNKNOWN);
                for j in (i + 1..=len.min(i + longest)).rev() {
                    let text = &clause[offsets[i]..offsets[j]];
                    if let Some(&(weight, tag)) = words.get(text) {
                        let score = weight + best[j].0;
                        if score > winner.0 {
                            winner = (score, j, tag);
                        }
                    }
                }
                best[i] = winner;
            }
            let mut i = 0;
            let classes = std::iter::from_fn(|| {
                if i == len {
                    return None;
                }
                let (_, next, tag) = best[i];
                i = next;
                Some(tag)
            });
            let (mut a, mut b) = ('\0', '\0');
            for (i, c) in [BEGIN].into_iter().chain(classes).chain([END]).enumerate() {
                let keys = [gram('\0', '\0', c), gram('\0', b, c), gram(a, b, c)];
                for key in keys.into_iter().take(i + 1) {
                    *additions.entry(key).or_default() += 1;
                }
                (a, b) = (b, c);
            }
        }
    }
    ensure!(
        additions.keys().all(|k| !stats.grams.contains_key(k)),
        "part-of-speech index conflicts with existing counts"
    );
    stats.grams.append(&mut additions);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const MARK: char = '\u{1}';

    #[test]
    fn class_counts_respect_boundaries_and_do_not_overwrite_other_models() -> Result<()> {
        let source = "学 3 v\n生 2 n\n学生 200 n\n来 8 v\n小朋友 20 n\n";
        let lines = ["学生来。学生来呀！小朋友".to_owned()];
        let mut stats = Stats::default();
        stats.grams.insert(0, 96);
        train(source, &lines, &mut stats)?;
        let g = &stats.grams;
        let noun = char::from_u32(g[&gram('学', MARK, '生')] & 0xffff).unwrap();
        let come = char::from_u32(g[&gram('\0', MARK, '来')] & 0xffff).unwrap();
        assert_eq!(g[&gram('学', MARK, '生')] >> 16, 200);
        assert_eq!(noun, '\u{e003}');
        assert_ne!(come, noun);
        assert_eq!(g[&0], 96);
        assert_eq!(g[&gram('\0', '\0', BEGIN)], 3);
        assert_eq!(g[&gram('\0', '\0', END)], 3);
        assert_eq!(g[&gram('\0', '\0', UNKNOWN)], 1);
        assert_eq!(g[&class_key("小朋友").unwrap()], (20 << 16) | noun as u32);
        assert_eq!(g[&gram('\0', noun, come)], 2);
        assert_eq!(g[&gram(BEGIN, noun, come)], 2);
        assert_eq!(g[&gram(noun, come, END)], 1);
        assert!(!g.contains_key(&gram('\0', END, BEGIN)));
        let original = g.clone();
        assert!(train(source, &lines, &mut stats).is_err());
        assert_eq!(stats.grams, original);
        Ok(())
    }

    #[test]
    fn frequency_can_beat_longest_match_and_row_order_is_irrelevant() -> Result<()> {
        let mut a = Stats::default();
        let mut b = Stats::default();
        let lines = ["甲乙".to_owned()];
        train("甲 100 n\n乙 100 n\n甲乙 1 n", &lines, &mut a)?;
        train("甲乙 1 n\n乙 100 n\n甲 100 n", &lines, &mut b)?;
        assert_eq!(a.grams, b.grams);
        let tag = |c| char::from_u32(a.grams[&gram('\0', MARK, c)] & 0xffff).unwrap();
        assert_ne!(tag('甲'), tag('乙'));
        assert_eq!(a.grams[&gram(BEGIN, tag('甲'), tag('乙'))], 1);
        Ok(())
    }
}
