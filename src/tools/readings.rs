//! Derive the common script and reading table from the source material.
//! No trained frequency or candidate rank participates in transcription.
use super::{Words, gz, is_han, pinyin};
use anyhow::{Result, ensure};
use std::collections::{BTreeMap, HashMap};

#[derive(Default)]
pub(super) struct Simplifier {
    chars: HashMap<char, char>,
    phrases: HashMap<char, Vec<(String, String)>>,
}

impl Simplifier {
    /// Include identity mappings in the vote so ambiguous characters can
    /// remain unchanged. The longest matching phrase overrides the vote.
    fn from_words(words: &Words) -> Self {
        let mut votes = BTreeMap::<char, BTreeMap<char, usize>>::new();
        for ((text, _), (trad, _)) in words {
            let source = if trad.is_empty() { text } else { trad };
            if source.chars().count() != text.chars().count() {
                continue;
            }
            for (a, b) in source.chars().zip(text.chars()) {
                *votes.entry(a).or_default().entry(b).or_default() += 1;
                if a != b {
                    *votes.entry(b).or_default().entry(b).or_default() += 1;
                }
            }
        }
        let mut result = Self::default();
        for (ch, choices) in votes {
            let (best, _) = choices
                .into_iter()
                .max_by_key(|(c, n)| (*n, *c == ch))
                .unwrap();
            if ch != best {
                result.chars.insert(ch, best);
            }
        }
        for ((text, _), (trad, _)) in words {
            let source = if trad.is_empty() { text } else { trad };
            if source.chars().count() > 1
                && source
                    .chars()
                    .map(|c| result.chars.get(&c).copied().unwrap_or(c))
                    .ne(text.chars())
            {
                result
                    .phrases
                    .entry(source.chars().next().unwrap())
                    .or_default()
                    .push((source.clone(), text.clone()));
            }
        }
        for variants in result.phrases.values_mut() {
            variants.sort_by_key(|(s, _)| std::cmp::Reverse(s.len()));
            variants.dedup();
        }
        result
    }

    pub(super) fn convert(&self, mut s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        while let Some(c) = s.chars().next() {
            if let Some((phrase, to)) = self
                .phrases
                .get(&c)
                .and_then(|v| v.iter().find(|(from, _)| s.starts_with(from)))
            {
                out.push_str(to);
                s = &s[phrase.len()..];
            } else {
                out.push(self.chars.get(&c).copied().unwrap_or(c));
                s = &s[c.len_utf8()..];
            }
        }
        out
    }
}

pub(super) fn parse_readings(bytes: &[u8]) -> Result<(Words, Simplifier)> {
    parse(bytes, |_, _| {})
}

/// A classifier, a verb sense or several senses are weak indicators of
/// ordinary vocabulary. Avoid giving a rare spelling the same prior as
/// its canonical headword just because they have similar corpus counts.
pub(super) fn usage(gloss: &str) -> u32 {
    if [
        "variant of ",
        "(archaic)",
        "(literary)",
        "(obsolete)",
        "(dialect)",
        "(surname)",
    ]
    .iter()
    .any(|tag| gloss.contains(tag))
    {
        return 2;
    }
    let senses = gloss.split('/').filter(|s| !s.trim().is_empty()).count();
    6 + (senses.clamp(1, 5) as u32 - 1) * 2
        + 6 * u32::from(
            gloss.contains("/to ") || gloss.contains("CL:") || gloss.contains("(coll.)"),
        )
}

pub(super) fn parse(
    bytes: &[u8],
    mut observe: impl FnMut(&(String, String), &str),
) -> Result<(Words, Simplifier)> {
    let mut words = Words::default();
    for line in gz(bytes)?.lines().filter(|l| !l.starts_with('#')) {
        let Some((forms, phonetic)) = line.split_once(" [") else {
            continue;
        };
        let Some((trad, text)) = forms.split_once(' ') else {
            continue;
        };
        let Some((py, gloss)) = phonetic.split_once(']') else {
            continue;
        };
        if !text.chars().all(is_han) || !trad.chars().all(is_han) || text.chars().count() > 16 {
            continue;
        }
        let py = pinyin::normalize(&py.replace(['1', '2', '3', '4', '5'], ""));
        if !py.bytes().all(|c| c.is_ascii_lowercase() || c == b' ')
            || py.split(' ').count() != text.chars().count()
        {
            continue;
        }
        let prior = if phonetic.starts_with(|c: char| c.is_ascii_uppercase()) {
            1
        } else {
            3
        };
        let t = if trad == text { "" } else { trad };
        let key = (text.to_owned(), py);
        observe(&key, gloss);
        let value = words.entry(key).or_default();
        if prior > value.1 {
            *value = (t.to_owned(), prior);
        }
    }
    ensure!(!words.is_empty(), "no valid reading data found");
    let simplified = Simplifier::from_words(&words);
    Ok((words, simplified))
}

pub(super) type Primary = BTreeMap<String, String>;

/// Compound headwords provide evidence about which sound is more common.
/// Human-assigned defaults cover frequent particles and ambiguous readings.
/// Alternative readings remain in the lexicon.
pub(super) fn primary(words: &Words, defaults: &[u8]) -> Result<Primary> {
    let mut votes = HashMap::<(char, &str), u32>::new();
    for ((text, py), (_, prior)) in words {
        if py.contains(' ') {
            for item in text.chars().zip(py.split(' ')) {
                *votes.entry(item).or_default() += prior;
            }
        }
    }
    let mut scores = BTreeMap::new();
    let mut result = Primary::new();
    for ((text, py), (_, prior)) in words {
        let count = votes
            .get(&(text.chars().next().unwrap(), py.as_str()))
            .copied()
            .unwrap_or(0);
        let weight = (*prior, count);
        let old = scores.entry(text).or_default();
        if *old < weight {
            *old = weight;
            result.insert(text.clone(), py.clone());
        }
    }
    let mut assigned = std::collections::HashSet::new();
    for (i, line) in std::str::from_utf8(defaults)?.lines().enumerate() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((text, py)) = line.split_once('\t') else {
            anyhow::bail!("invalid primary.tsv record on line {}", i + 1);
        };
        ensure!(
            assigned.insert(text) && words.contains_key(&(text.into(), py.into())),
            "duplicate entry or unknown reading in primary.tsv on line {}",
            i + 1
        );
        result.insert(text.into(), py.into());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;

    #[test]
    fn canonical_script_and_readings_without_a_model() -> Result<()> {
        // A synthetic dictionary exercises character ties, phrase overrides,
        // compound reading votes, and explicit pronunciation preferences.
        let entries = [
            "么 幺 [yao1]",
            "什麼 什么 [shen2 me5]",
            "東西 东西 [dong1 xi5]",
            "著急 着急 [zhao2 ji2]",
            "著迷 着迷 [zhao2 mi2]",
            "著作 著作 [zhu4 zuo4]",
            "頭髮 头发 [tou2 fa5]",
            "乾杯 干杯 [gan1 bei1]",
            "說 说 [shui4]",
            "說 说 [shuo1]",
            "說話 说话 [shuo1 hua4]",
            "便宜 便宜 [bian4 yi2]",
            "便宜 便宜 [pian2 yi5]",
            "銀行 银行 [yin2 hang2]",
            "湯 汤 [tang1]",
            "湯 汤 [shang1]",
        ];
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        gz.write_all(entries.join("\n").as_bytes())?;
        let (words, script) = parse_readings(&gz.finish()?)?;
        let cleaned = "什么东西，著作和头发，干杯！";
        assert_eq!(script.convert("什麼東西，著作和頭髮，乾杯！"), cleaned);
        assert_eq!(script.convert(cleaned), cleaned);
        assert_eq!(script.convert("著急看著作"), "着急看著作");
        let map = primary(&words, "便宜\tpian yi\n汤\ttang\n".as_bytes())?;
        for (text, expected) in [
            ("说", "shuo"),
            ("便宜", "pian yi"),
            ("银行", "yin hang"),
            ("汤", "tang"),
        ] {
            assert_eq!(map[text], expected);
        }
        assert!(primary(&words, "说\tshuo\n说\tshui".as_bytes()).is_err());
        assert!(primary(&words, "银行\tyin xing".as_bytes()).is_err());
        Ok(())
    }
}
