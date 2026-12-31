//! Collect anonymous counts from JSON text. Input is streamed, one object
//! per record. Count windows in memory, persist only sorted numeric counts.
use super::{
    dictionary::{BOS, EOS, fourgram},
    gram, is_han, numbers, paths,
    quality::fingerprints,
};
use anyhow::{Context, Result, ensure};
use flate2::{Compression, write::GzEncoder};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Kind {
    Dialogue,
    Article,
}
#[derive(Deserialize)]
struct Turn {
    content: String,
}
#[derive(Deserialize)]
struct Chat {
    messages: Vec<Turn>,
}
#[derive(Deserialize)]
struct Article {
    paragraphs: Vec<String>,
}

// Both the count compiler and independent holdout filtering must see the
// same text, including adjacent JSON objects with no newline between them.
pub(super) fn visit(
    input: impl io::Read,
    kind: Kind,
    mut process: impl FnMut(&str) -> Result<()>,
) -> Result<usize> {
    let reader = serde_json::Deserializer::from_reader(BufReader::with_capacity(1 << 20, input));
    let mut rows = 0;
    match kind {
        Kind::Dialogue => {
            for entry in reader.into_iter::<Chat>() {
                for turn in entry?.messages {
                    process(&turn.content)?;
                }
                rows += 1;
            }
        }
        Kind::Article => {
            for entry in reader.into_iter::<Article>() {
                for paragraph in entry?.paragraphs {
                    process(&numbers::spoken(&paragraph))?;
                }
                rows += 1;
            }
        }
    }
    Ok(rows)
}

#[derive(Default)]
struct Text {
    exclude: HashSet<u64>,
    phrases: HashMap<String, Vec<String>>,
    letters: Vec<char>,
    removed: usize,
}

impl Text {
    fn exclude(&mut self, phrase: &str) {
        self.exclude.extend(fingerprints(phrase));
        self.phrases
            .entry(phrase.chars().take(4).collect())
            .or_default()
            .push(phrase.to_owned());
    }

    fn overlaps(&self, clause: &str, len: usize) -> bool {
        if (5..=21).contains(&len)
            && fingerprints(clause)
                .iter()
                .any(|key| self.exclude.contains(key))
        {
            return true;
        }
        // A longer paragraph can contain an entire held-out sentence.
        // Probe by four-character prefix, then compare the original text.
        len >= 8
            && clause.char_indices().any(|(i, _)| {
                let suffix = &clause[i..];
                suffix.char_indices().nth(4).is_some_and(|(n, _)| {
                    self.phrases
                        .get(&suffix[..n])
                        .is_some_and(|probes| probes.iter().any(|p| suffix.starts_with(p)))
                })
            })
    }

    fn add(&mut self, s: &str) -> Result<()> {
        for clause in s.split(|c| !is_han(c)).filter(|s| !s.is_empty()) {
            let len = clause.chars().count();
            if self.overlaps(clause, len) {
                self.removed += 1;
                continue;
            }
            ensure!(
                self.letters.len() + len + 2 <= 650_000_000,
                "corpus is too large, extract it in batches"
            );
            self.letters.push(BOS);
            self.letters.extend(clause.chars());
            self.letters.push(EOS);
        }
        Ok(())
    }

    // Separate orders keep peak memory proportional to one u64 per position.
    // Do not let a window cross a message, a punctuation mark, or a removed clause.
    fn keys(&self, order: usize) -> impl Iterator<Item = u64> + '_ {
        self.letters.windows(order).filter_map(move |w| {
            if w[1..].contains(&BOS) || w[..order - 1].contains(&EOS) {
                return None;
            }
            match w {
                [BOS | EOS] => None,
                [c] => Some(gram('\0', '\0', *c)),
                [b, c] => Some(gram('\0', *b, *c)),
                [a, b, c] => Some(gram(*a, *b, *c)),
                [a, b, c, d] => fourgram([*a, *b, *c, *d]),
                _ => None,
            }
        })
    }
}

pub(super) fn collect(
    output: &Path,
    exclusions: &[PathBuf],
    kind: Kind,
    xml: &[PathBuf],
    source: Option<&Path>,
    associations: bool,
) -> Result<()> {
    let mut text = Text::default();
    for file in exclusions {
        let mut n = 0;
        for row in fs::read_to_string(file)?
            .lines()
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
        {
            let mut fields = row.split('\t');
            let (Some(class), Some(_), Some(answer), None) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                anyhow::bail!("invalid evaluation exclusion file format");
            };
            if !matches!(class, "sentence" | "aishell" | "query") {
                continue;
            }
            for line in answer.split('|') {
                ensure!(
                    line.chars().all(is_han) && (6..=20).contains(&line.chars().count()),
                    "invalid evaluation sentence"
                );
                text.exclude(line);
                n += 1;
            }
        }
        ensure!(
            n > 0,
            "exclusion file contains no valid evaluation sentences"
        );
    }
    let rows = visit(io::stdin().lock(), kind, |s| text.add(s))?;
    ensure!(rows > 0 && !text.letters.is_empty(), "no training data");
    println!(
        "rows={rows} letters+edges={} excluded={}",
        text.letters.len(),
        text.removed
    );
    if associations {
        return paths::atomic_write(output, &text.associations()?, false);
    }
    // Pre-filter the long tail of four-grams against the union of all
    // potential word sources. The compiler later checks the actual lexicon.
    let source = source.context("n-gram extraction requires --source")?;
    let (vocabulary, script) = super::parse_readings(&fs::read(source.join("cedict.gz"))?)?;
    let mut possible = compounds(&vocabulary);
    drop(vocabulary);
    for name in [
        "lexical.txt.gz",
        "web.tsv.gz",
        "dialogue.tsv.gz",
        "common.tsv",
        "compositions.tsv",
    ] {
        let bytes = fs::read(source.join(name))?;
        let raw = if name.ends_with(".gz") {
            super::gz(&bytes)?
        } else {
            String::from_utf8(bytes)?
        };
        possible.extend(
            raw.lines()
                .filter_map(|line| compact_word(line.split_ascii_whitespace().next()?)),
        );
    }
    let mut out = GzEncoder::new(Vec::new(), Compression::best());
    let mut keys = Vec::with_capacity(text.letters.len());
    for (i, min) in [1usize, 4, 8, 3].into_iter().enumerate() {
        keys.clear();
        if i == 3 && !xml.is_empty() {
            let removed = text.removed;
            for file in xml {
                let mut result = Ok(());
                super::news::visit(
                    file,
                    &script,
                    |line| {
                        if result.is_ok() {
                            result = text.add(&numbers::spoken(line));
                        }
                    },
                    |_, _| Ok(()),
                )?;
                result?;
            }
            println!(
                "Wikimedia letters+edges(total)={} excluded={}",
                text.letters.len(),
                text.removed - removed
            );
            keys.reserve(text.letters.len());
        }
        keys.extend(text.keys(i + 1));
        keys.sort_unstable();
        let mut bins = [0; 8];
        for group in keys.chunk_by(|a, b| a == b) {
            let n = group.len();
            if n >= min && (i != 3 || n >= 24 || word_pair(group[0], &possible)) {
                out.write_all(&group[0].to_le_bytes())?;
                out.write_all(&(n as u32).to_le_bytes())?;
                for (i, t) in [1, 3, 5, 8, 12, 20, 32, 64].into_iter().enumerate() {
                    bins[i] += usize::from(n >= t);
                }
            }
        }
        println!("order={} thresholds={bins:?}", i + 1);
    }
    paths::atomic_write(output, &out.finish()?, false)
}

pub(super) fn topics(stats: &mut super::Stats, source: &[u8]) -> Result<()> {
    for (i, line) in std::str::from_utf8(source)?
        .lines()
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
        .enumerate()
    {
        ensure!(i < 15, "too many topic groups");
        for term in line.split_whitespace() {
            ensure!(term.chars().all(is_han), "invalid topic term");
            let key = crate::engine::dictionary::topic_key(term)
                .with_context(|| format!("invalid length for topic term {term}"))?;
            *stats.grams.entry(key).or_default() |= 1 << i;
        }
    }
    Ok(())
}

// Two logarithms fit in one u16. Store metadata after deriving skip
// counts so the marker cannot be counted as a character in a sentence.
pub(super) fn profiles(stats: &mut super::Stats, counts: HashMap<u64, [u32; 2]>) -> Result<()> {
    for (k, [chat, news]) in counts {
        if chat.max(news) < 56 {
            continue;
        }
        let a = char::from_u32((k >> 21) as u32).context("invalid character pair")?;
        let b = char::from_u32((k & 0x1fffff) as u32).context("invalid character pair")?;
        let log = |n: u32| (f64::from(n).ln_1p() * 12.).round().min(255.) as u32;
        let key = gram(a, '\x05', b);
        ensure!(
            stats
                .grams
                .insert(key, log(chat) | (log(news) << 8))
                .is_none(),
            "source counts conflict with existing records"
        );
    }
    Ok(())
}
const PAIR_MASK: u64 = (1 << 30) - 1;
fn compact_word(word: &str) -> Option<u64> {
    if word.chars().count() != 2 {
        return None;
    }
    Some((crate::engine::dictionary::topic_key(word)? >> 30) & PAIR_MASK)
}

pub(super) fn compounds(words: &super::Words) -> HashSet<u64> {
    words.keys().filter_map(|(s, _)| compact_word(s)).collect()
}
fn word_pair(k: u64, words: &HashSet<u64>) -> bool {
    words.contains(&((k >> 30) & PAIR_MASK)) && words.contains(&(k & PAIR_MASK))
}

fn observation_key(k: u64) -> bool {
    let alphabet = |n: u64| (4..=0x9fff - 0x3400 + 4).contains(&n);
    if k >> 63 != 0 {
        let [a, b, c, d] = [45, 30, 15, 0].map(|i| (k >> i) & 0x7fff_u64);
        return k >> 60 == 8
            && (a == BOS as u64 || alphabet(a))
            && alphabet(b)
            && alphabet(c)
            && (d == EOS as u64 || alphabet(d));
    }
    let [a, b, c] =
        [42, 21, 0].map(|i| char::from_u32(((k >> i) & 0x1fffff_u64) as u32).unwrap_or_default());
    // `gram` stores up to three 21-bit scalars. Reject reserved marker,
    // skip-pair and word-class keys before they can affect model metadata.
    is_han(c)
        && ((a == '\0' && (b == '\0' || b == BOS || is_han(b)))
            || ((a == BOS || is_han(a)) && is_han(b)))
        || (c == EOS && is_han(b) && (a == '\0' || a == BOS || is_han(a)))
}

/// Corpus counts already represent 1/96 of one dialogue observation.
pub(super) fn augment(
    stats: &mut super::Stats,
    source: &[u8],
    words: &HashSet<u64>,
    profiles: &mut HashMap<u64, [u32; 2]>,
    kind: Kind,
) -> Result<()> {
    use std::io::Read;
    let mut buf = Vec::new();
    flate2::read::MultiGzDecoder::new(source)
        .take((256 << 20) + 1)
        .read_to_end(&mut buf)?;
    ensure!(
        !buf.is_empty() && buf.len() <= 256 << 20 && buf.len() % 12 == 0,
        "corrupt collocation table"
    );
    let source_id = match kind {
        Kind::Dialogue => 0,
        Kind::Article => 1,
    };
    let mut prev = 0;
    for row in buf.as_chunks::<12>().0 {
        let k = u64::from_le_bytes(row[..8].try_into()?);
        let n = u32::from_le_bytes(row[8..].try_into()?);
        ensure!(
            k > prev && observation_key(k) && n > 0,
            "collocation table has unsorted or reserved keys"
        );
        prev = k;
        if k < 1 << 42 && n >= 12 {
            profiles.entry(k).or_default()[source_id] = n;
        }
        let min = if k >> 63 != 0 {
            // Keep rarer four-character combinations when both halves
            // are words. Such pairs are valuable in abbreviated input.
            if word_pair(k, words) { 3 } else { 24 }
        } else if k >= 1 << 42 {
            8
        } else if k >= 1 << 21 {
            4
        } else {
            1
        };
        if n >= min {
            let value = stats.grams.entry(k).or_default();
            *value = value.checked_add(n).context("collocation count overflow")?;
        }
    }
    Ok(())
}

// A separate table for non-adjacent characters in the same clause. The
// observations are undirected. Marginals count endpoints in the very same
// windows, so even short clauses and characters at an edge are normalized.
impl Text {
    fn associations(&self) -> Result<Vec<u8>> {
        const LIMIT: usize = 5000;
        let mut frequencies = vec![0u32; 65536];
        for &c in &self.letters {
            if let Some(n) = frequencies.get_mut(c as usize) {
                *n += 1;
            }
        }
        let mut alphabet = frequencies
            .into_iter()
            .enumerate()
            .filter_map(|(i, n)| {
                let c = char::from_u32(i as u32)?;
                (n > 0 && is_han(c)).then_some((std::cmp::Reverse(n), c))
            })
            .collect::<Vec<_>>();
        alphabet.sort_unstable();
        alphabet.truncate(LIMIT);
        alphabet.sort_unstable_by_key(|p| p.1);
        let size = alphabet.len();
        let mut ids = vec![size; 65536];
        for (i, &(_, c)) in alphabet.iter().enumerate() {
            ids[c as usize] = i;
        }
        let mut counts = vec![0u32; size * size];
        let mut mass = vec![0u64; size];
        for clause in self.letters.split(|&c| c == BOS || c == EOS) {
            let mut recent = [size; 8];
            for &c in clause {
                let b = ids.get(c as usize).copied().unwrap_or(size);
                if b < size {
                    for &a in &recent[1..] {
                        if a < size {
                            counts[a.min(b) * size + a.max(b)] += 1;
                            mass[a] += 1;
                            mass[b] += 1;
                        }
                    }
                }
                recent.rotate_right(1);
                recent[0] = b;
            }
        }
        let total = mass.iter().sum::<u64>().max(1) as f64;
        let mut out = GzEncoder::new(Vec::new(), Compression::best());
        let mut kept = 0;
        for (a, &(_, x)) in alphabet.iter().enumerate() {
            for (b, &(_, y)) in alphabet.iter().enumerate().skip(a) {
                let n = f64::from(counts[a * size + b]);
                let expected =
                    mass[a] as f64 * mass[b] as f64 / total / if a == b { 2. } else { 1. };
                // Shrink weak evidence toward independence. Small ratios
                // are omitted, with zero as the fallback score.
                let pmi = ((n + 12.) / (expected + 12.)).ln();
                if pmi.abs() < 0.6 {
                    continue;
                }
                let q = (pmi * 24.).round().clamp(-127., 127.) as i8;
                out.write_all(&(x as u16).to_le_bytes())?;
                out.write_all(&(y as u16).to_le_bytes())?;
                out.write_all(&q.to_le_bytes())?;
                kept += 1;
            }
        }
        println!("associations={kept}");
        Ok(out.finish()?)
    }
}

pub(super) fn add_associations(stats: &mut super::Stats, source: &[u8]) -> Result<()> {
    use std::io::Read;
    let mut buf = Vec::new();
    flate2::read::MultiGzDecoder::new(source)
        .take((80 << 20) + 1)
        .read_to_end(&mut buf)?;
    ensure!(
        !buf.is_empty() && buf.len() <= 80 << 20 && buf.len() % 5 == 0,
        "invalid association table length"
    );
    let mut last = 0;
    for &[a, b, c, d, q] in buf.as_chunks::<5>().0 {
        let han = |lo, hi| {
            char::from_u32(u16::from_le_bytes([lo, hi]) as u32)
                .filter(|&c| is_han(c))
                .context("invalid character in association table")
        };
        let x = han(a, b)?;
        let y = han(c, d)?;
        let k = gram(x, '\x04', y);
        ensure!(
            x <= y && k > last && q != 0 && q != 128,
            "invalid ordering or value in association table"
        );
        stats.grams.insert(k, q.into());
        last = k;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{Stats, Words};
    use super::*;
    use crate::engine::dictionary::topic_key;

    #[test]
    fn association_windows_reset_at_boundaries_and_ignore_neighbors() -> Result<()> {
        let mut t = Text::default();
        for _ in 0..200 {
            t.add("甲申乙，丙申丁。戊申己")?;
        }
        let mut stats = Stats::default();
        let raw = t.associations()?;
        assert_eq!(t.associations()?, raw);
        add_associations(&mut stats, &raw)?;
        let lookup = |x: char, y: char| {
            stats
                .grams
                .get(&gram(x.min(y), '\x04', x.max(y)))
                .copied()
                .unwrap_or_default() as u8 as i8
        };
        assert!(lookup('甲', '乙') > 0);
        assert!(lookup('甲', '丁') < 0);
        assert_eq!(lookup('申', '甲'), 0);
        assert!(add_associations(&mut stats, &raw[..raw.len() - 1]).is_err());
        Ok(())
    }

    fn compressed(rows: &[(u64, u32)]) -> Result<Vec<u8>> {
        let mut out = GzEncoder::new(Vec::new(), Compression::fast());
        for (key, count) in rows {
            out.write_all(&key.to_le_bytes())?;
            out.write_all(&count.to_le_bytes())?;
        }
        Ok(out.finish()?)
    }

    #[test]
    fn corpus_profiles_preserve_independent_counts() -> Result<()> {
        let mut stats = Stats::default();
        let mut records = HashMap::new();
        let words = HashSet::new();
        let key = gram('\0', '怎', '么');
        let low = gram('\0', '\0', '好');
        for (kind, n) in [(Kind::Dialogue, 128), (Kind::Article, 28)] {
            augment(
                &mut stats,
                &compressed(&[(low, 40), (key, n)])?,
                &words,
                &mut records,
                kind,
            )?;
        }
        profiles(&mut stats, records)?;
        assert_eq!(stats.grams[&key], 156);
        assert_eq!(stats.grams[&gram('怎', '\x05', '么')], 58 | (40 << 8));
        assert!(!stats.grams.contains_key(&gram('\0', '\x05', '好')));
        Ok(())
    }

    #[test]
    fn fourgram_discount_requires_two_dictionary_words() -> Result<()> {
        let mut words = Words::default();
        for term in ["中文", "输入", "输入法"] {
            words.entry((term.into(), String::new())).or_default();
        }
        let known = compounds(&words);
        assert_eq!(known.len(), 2);
        let both = fourgram(['中', '文', '输', '入']).unwrap();
        let left = fourgram(['中', '文', '输', '出']).unwrap();
        let right = fourgram(['英', '文', '输', '入']).unwrap();
        let other = fourgram(['英', '文', '输', '出']).unwrap();
        let mut records = [
            (both, 3),
            (left, 23),
            (right, 23),
            (other, 24),
            (gram('中', '文', '输'), 8),
            (gram('文', '输', '入'), 7),
        ];
        records.sort_unstable();
        let mut stats = Stats::default();
        augment(
            &mut stats,
            &compressed(&records)?,
            &known,
            &mut HashMap::new(),
            Kind::Dialogue,
        )?;
        assert_eq!(stats.grams.len(), 3);
        assert_eq!(stats.grams[&both], 3);
        assert_eq!(stats.grams[&other], 24);
        assert_eq!(stats.grams[&gram('中', '文', '输')], 8);
        Ok(())
    }

    #[test]
    fn topic_masks_cannot_be_injected_as_observation_counts() -> Result<()> {
        let mut stats = Stats::default();
        topics(&mut stats, "中文 输入\n中文 中文输入".as_bytes())?;
        let mask = topic_key("中文").unwrap();
        let phrase = fourgram(['中', '文', '输', '入']).unwrap();
        let words = HashSet::new();
        augment(
            &mut stats,
            &compressed(&[(phrase, 96)])?,
            &words,
            &mut HashMap::new(),
            Kind::Dialogue,
        )?;
        assert!(
            augment(
                &mut stats,
                &compressed(&[(mask, 96)])?,
                &words,
                &mut HashMap::new(),
                Kind::Dialogue
            )
            .is_err()
        );
        for reserved in [
            gram('中', '\0', '文'),
            gram('中', '\x01', '文'),
            gram('\0', '中', '\0'),
            (1 << 63) | 4,
        ] {
            assert!(
                augment(
                    &mut stats,
                    &compressed(&[(reserved, 96)])?,
                    &words,
                    &mut HashMap::new(),
                    Kind::Dialogue
                )
                .is_err()
            );
        }
        assert_eq!(stats.grams[&mask], 3);
        assert_eq!(stats.grams[&topic_key("中文输入").unwrap()], 2);
        assert_eq!(stats.grams[&phrase], 96);
        Ok(())
    }

    #[test]
    fn excluded_variants_do_not_connect_adjacent_turns() -> Result<()> {
        let mut text = Text::default();
        text.exclude.extend(fingerprints("早上记得吃饭"));
        text.add("开会。早上记得吃饭，早上记得吃")?;
        text.add("早上记得吃早饭，早上得记吃饭。回家")?;
        assert_eq!(text.removed, 4);
        assert_eq!(
            text.keys(4).collect::<Vec<_>>(),
            [
                fourgram([BOS, '开', '会', EOS]).unwrap(),
                fourgram([BOS, '回', '家', EOS]).unwrap(),
            ]
        );
        assert_eq!(text.keys(3).count(), 4);
        assert!(!text.keys(2).any(|k| k == gram('\0', '会', '回')));
        Ok(())
    }

    #[test]
    fn long_clauses_containing_a_probe_are_also_removed() -> Result<()> {
        let mut text = Text::default();
        text.exclude("我们明天出发");
        text.add("刚才在客厅里面很大声地告诉所有家人我们明天出发大家都很开心。周末来玩")?;
        assert_eq!(text.removed, 1);
        assert_eq!(text.keys(1).count(), 4);
        Ok(())
    }

    #[test]
    fn filtered_spans_and_punctuation_are_hard_boundaries() -> Result<()> {
        let mut t = Text::default();
        t.exclude.extend(fingerprints("早上记得吃饭"));
        t.add("中文，早上记得吃面。输入法")?;
        assert_eq!(t.removed, 1);
        assert_eq!(t.keys(1).count(), 5);
        assert_eq!(t.keys(2).count(), 7);
        assert_eq!(t.keys(3).count(), 5);
        assert_eq!(t.keys(4).count(), 3);
        assert!(!t.keys(2).any(|k| k == gram('\0', '文', '输')));
        assert!(t.keys(4).all(|k| k >> 63 == 1));
        assert!(fourgram(['𠀀', '一', '二', '三']).is_none());
        Ok(())
    }
}
