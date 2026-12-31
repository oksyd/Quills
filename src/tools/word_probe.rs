//! Supplementary AISHELL-1 tests. Selection depends only on the segmented
//! transcript and its source readings, never on decoder output or scores.
use super::{is_han, paths, quality, readings::Primary};
use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
    fs,
    path::Path,
};

fn ranked<T: Ord>(counts: HashMap<T, usize>) -> Vec<(T, usize)> {
    let mut rows: Vec<_> = counts.into_iter().collect();
    rows.sort_unstable_by(|(a, n), (b, m)| m.cmp(n).then_with(|| a.cmp(b)));
    rows
}

fn abbreviated(syllables: &[&str], mixed: bool) -> String {
    let mut input = String::new();
    for (i, s) in syllables.iter().enumerate() {
        if mixed && (i == 0 || i + 1 == syllables.len()) {
            input.push_str(s);
        } else {
            input.push_str(&s[..1]);
        }
    }
    input
}

fn generate(
    data: &str,
    readings: &Primary,
    words: usize,
    pairs: usize,
    compare: bool,
) -> Result<String> {
    let mut ids = HashSet::new();
    let mut word_freq = HashMap::new();
    let mut pair_freq = HashMap::new();
    let mut excluded = 0;
    for (i, line) in data.lines().enumerate() {
        let mut fields = line.split_whitespace();
        let Some(id) = fields.next() else { continue };
        ensure!(
            id.starts_with("BAC")
                && id.bytes().all(|c| c.is_ascii_alphanumeric())
                && ids.insert(id)
                && fields.clone().next().is_some(),
            "invalid or duplicate ID or empty transcript on AISHELL-1 line {}",
            i + 1
        );
        let mut previous = None;
        for word in fields {
            if word.chars().nth(1).is_none() || !word.chars().all(is_han) {
                // Never bridge a skipped token or an utterance boundary.
                previous = None;
                excluded += 1;
                continue;
            }
            *word_freq.entry(word).or_default() += 1;
            if let Some(left) = previous {
                *pair_freq.entry((left, word)).or_default() += 1;
            }
            previous = Some(word);
        }
    }

    let mut rows = String::new();
    let mut seen = HashSet::new();
    let mut surfaces = 0;
    let mut untranscribed = 0;
    let mut homophones = 0;
    for (word, _) in ranked(word_freq) {
        let Some(code) = quality::transcribe(word, readings) else {
            untranscribed += 1;
            continue;
        };
        // Keep every homophone in the first series. The second series
        // asks a different question about the most frequent intent per code.
        if surfaces < words {
            writeln!(rows, "word\t{code}\t{word}")?;
            surfaces += 1;
        }
        if seen.insert(code.clone()) {
            writeln!(rows, "frequent\t{code}\t{word}")?;
        } else {
            homophones += 1;
        }
        if seen.len() == words {
            break;
        }
    }
    ensure!(
        seen.len() == words,
        "too few distinct full-pinyin inputs in AISHELL-1"
    );
    println!(
        "excluded-tokens={excluded} word={surfaces} frequent={} untranscribed={untranscribed} frequent-skipped-homophones={homophones}",
        seen.len()
    );

    if compare {
        rows.clear();
    }
    let mut targets = HashSet::new();
    let mut skipped = 0;
    let mut repeated = 0;
    for ((left, right), _) in ranked(pair_freq) {
        // Respect the supplied boundary when deciding polyphonic readings.
        let (Some(mut a), Some(b)) = (
            quality::syllables(left, readings),
            quality::syllables(right, readings),
        ) else {
            skipped += 1;
            continue;
        };
        let boundary = a.len();
        a.extend(b);
        let code = abbreviated(&a, targets.len() % 2 == 1);
        if code.len() > 128 || code.len() == a.iter().map(|s| s.len()).sum::<usize>() {
            skipped += 1;
            continue;
        }
        let text = format!("{left}{right}");
        if !targets.insert(text.clone()) {
            repeated += 1;
            continue;
        }
        if compare {
            // Keep identical targets and boundaries. Change only which
            // letters the typist supplies, even for a collision.
            let mut first = a[..boundary].concat();
            first.push_str(&abbreviated(&a[boundary..], false));
            let mut last = abbreviated(&a[..boundary], false);
            last.push_str(&a[boundary..].concat());
            for (label, keys) in [
                ("initials", abbreviated(&a, false)),
                ("outer", abbreviated(&a, true)),
                ("first_word", first),
                ("last_word", last),
                ("full", a.concat()),
            ] {
                ensure!(keys.len() <= 128, "input is too long");
                writeln!(rows, "{label}\t{keys}\t{text}")?;
            }
        } else {
            writeln!(rows, "pairs\t{code}\t{text}")?;
        }
        if targets.len() == pairs {
            break;
        }
    }
    ensure!(
        targets.len() == pairs,
        "too few adjacent word pairs in AISHELL-1"
    );
    println!("pairs={pairs} pairs-skipped={skipped} pairs-duplicate-surfaces={repeated}");
    Ok(rows)
}

pub(super) fn run(source: &Path, transcript: &Path, output: &Path, compare: bool) -> Result<()> {
    let (readings, _) = quality::sources(source)?;
    let rows = generate(
        &fs::read_to_string(transcript)?,
        &readings,
        10_000,
        3_000,
        compare,
    )?;
    paths::atomic_write(output, rows.as_bytes(), false)?;
    println!(
        "AISHELL-1 word probe sha256={:x}",
        Sha256::digest(rows.as_bytes())
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn readings() -> Primary {
        [
            ("会议", "hui yi"),
            ("会意", "hui yi"),
            ("银行", "yin hang"),
            ("成功", "cheng gong"),
            ("银行会议", "yin xing hui yi"),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect()
    }

    #[test]
    fn both_homophones_count_and_only_the_more_frequent_is_reused() -> Result<()> {
        let a = "BAC1 银行 会议 成功\n";
        let b = "BAC2 银行 会议 成功\n";
        let c = "BAC3 会意 和 会意 和 会意\n";
        let rows = generate(&format!("{a}{b}{c}"), &readings(), 3, 2, false)?;
        assert_eq!(
            rows,
            generate(&format!("{c}{b}{a}"), &readings(), 3, 2, false)?
        );
        assert!(rows.contains("word\thuiyi\t会意\n"));
        assert!(rows.contains("word\thuiyi\t会议\n"));
        assert!(rows.contains("frequent\thuiyi\t会意\n"));
        assert!(!rows.contains("frequent\thuiyi\t会议\n"));
        assert!(rows.contains("frequent\tyinhang\t银行\n"));
        assert!(rows.contains("pairs\thycg\t会议成功\n"));
        assert!(rows.contains("pairs\tyinhhyi\t银行会议\n"));
        Ok(())
    }

    #[test]
    fn compare_the_same_pairs_without_reading_across_the_boundary() -> Result<()> {
        let rows = generate("BAC1 银行 会议", &readings(), 2, 1, true)?;
        assert_eq!(
            rows,
            concat!(
                "initials\tyhhy\t银行会议\n",
                "outer\tyinhhyi\t银行会议\n",
                "first_word\tyinhanghy\t银行会议\n",
                "last_word\tyhhuiyi\t银行会议\n",
                "full\tyinhanghuiyi\t银行会议\n",
            )
        );
        Ok(())
    }

    #[test]
    fn no_pairs_across_exclusions_or_record_boundaries() {
        for data in [
            "BAC1 银行 和 会议",
            "BAC1 银行 123 会议",
            "BAC1 银行\nBAC2 会议",
            "BAC1 银行 不认识 会议",
            "BAC1 银行 会议\nBAC1 银行 会议",
        ] {
            assert!(generate(data, &readings(), 2, 1, false).is_err(), "{data}");
        }
    }
}
