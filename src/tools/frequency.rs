//! General word usage is a second source of evidence for homophones. Only
//! text counts are imported. All readings and character forms come from
//! the project's own reading table, independently of evaluation inputs.
use super::{Stats, Words, gram, is_han, readings::Primary};
use anyhow::{Context, Result, ensure};
use std::collections::HashMap;

pub(super) fn combine(
    words: &mut Words,
    primary: &Primary,
    source: &str,
    dialogue: &str,
    stats: &mut Stats,
) -> Result<()> {
    let mut standalone = HashMap::<char, u32>::new();
    let mut frequencies = HashMap::new();
    for (i, line) in source.lines().enumerate() {
        let mut fields = line.split_ascii_whitespace();
        let (Some(text), Some(n), Some(tag), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            anyhow::bail!("invalid word frequency record on line {}", i + 1)
        };
        let count: u32 = n.parse().context("invalid word frequency")?;
        ensure!(
            count != 0 && count <= 100_000_000,
            "word frequency out of range"
        );
        if text.chars().count() == 1 && text.chars().all(is_han) {
            standalone.insert(text.chars().next().unwrap(), count);
        } else if (2..=6).contains(&text.chars().count()) && text.chars().all(is_han) {
            frequencies.insert(text, (count, tag, 0_u32));
        }
    }
    ensure!(!frequencies.is_empty(), "empty word frequency table");
    // Prefer counts spread across different conversations to repeated use
    // of a name in a single title. No subtitle text enters the model.
    let mut rows = dialogue.lines().skip(2);
    ensure!(
        rows.next()
            .is_some_and(|header| header.starts_with("Word\tWCount\tW/million\tlogW\tW-CD\t")),
        "missing spoken word frequency header"
    );
    for line in rows {
        let mut fields = line.split('\t');
        let text = fields.next().unwrap_or_default();
        let n: u32 = fields
            .next()
            .context("missing spoken word frequency")?
            .parse()?;
        let contexts: u32 = fields
            .nth(2)
            .context("missing spoken context count")?
            .parse()?;
        ensure!(
            (1..=n).contains(&contexts) && contexts <= 6243,
            "spoken context count out of range"
        );
        if text.chars().count() == 1 && text.chars().all(is_han) {
            let p = standalone.entry(text.chars().next().unwrap()).or_default();
            *p = p
                .checked_add(n)
                .context("single-character frequency overflow")?;
        } else if (2..=6).contains(&text.chars().count()) && text.chars().all(is_han) {
            let value = (u64::from(n) * u64::from(contexts)).isqrt() as u32;
            frequencies.entry(text).or_insert((0, "", 0)).2 = value;
        }
    }
    // NUL is never a corpus character or an end-of-sentence marker. Use
    // this otherwise unused bigram to distinguish single-word counts from
    // character occurrences inside longer headwords.
    for (c, n) in standalone {
        stats.grams.insert(
            gram('\0', c, '\0'),
            n.checked_mul(2)
                .context("single-character frequency overflow")?,
        );
    }
    for ((text, py), (_, weight)) in words.iter_mut() {
        if text.chars().count() < 2 {
            continue;
        }
        let n = frequencies
            .get(text.as_str())
            .map_or(0, |&(written, _, spoken)| (written + spoken * 3) / 2);
        let usage = if primary[text] == *py { n } else { n / 6 };
        // Phrases with a stable part of speech are more likely to be
        // intended as a standalone word than a number + classifier,
        // a name fragment or an unsegmented pair of adjacent words.
        let pos = match frequencies.get(text.as_str()).map(|x| x.1) {
            Some("v" | "a" | "ad" | "an" | "i" | "l" | "vn" | "d") => 15,
            Some("m" | "mq" | "q" | "nr" | "nrfg" | "nrt") => 3,
            _ => 10,
        };
        let coverage = match frequencies.get(text.as_str()) {
            Some((written, _, spoken)) if *written > 0 && *spoken > 0 => 42,
            Some((written, _, spoken)) if *written >= 4 || *spoken >= 2 => 9,
            _ => 5,
        };
        // Geometric pooling keeps specialised terms from overwhelming the
        // conversational corpus. A nonzero floor preserves unseen words.
        let product =
            u128::from(*weight) * (u128::from(usage) + 24) * pos * pos * coverage * coverage;
        *weight = (product / 10000)
            .isqrt()
            .try_into()
            .context("combined word frequency overflow")?;
    }
    for (text, (written, tag, spoken)) in frequencies {
        if (written < 48 && spoken < 24) || primary.contains_key(text) || tag.starts_with("nr") {
            continue;
        }
        let count = (written + spoken * 3) / 2;
        if let Some((py, traditional)) = transcribe(text, primary, words) {
            let weight = (u64::from(count) * 36).isqrt() as u32;
            words.insert((text.to_owned(), py), (traditional, weight));
        }
    }
    Ok(())
}

// Prefer an attested compound reading over independent character readings.
// Only primary (original) headwords can be used, irrespective of iteration order.
fn transcribe(text: &str, primary: &Primary, words: &Words) -> Option<(String, String)> {
    let mut rest = text;
    let mut py = String::new();
    let mut traditional = String::new();
    while !rest.is_empty() {
        let (token, reading) = rest
            .char_indices()
            .map(|(i, c)| &rest[..i + c.len_utf8()])
            .rev()
            .find_map(|t| primary.get(t).map(|p| (t, p)))?;
        let (form, _) = words.get(&(token.to_owned(), reading.clone()))?;
        if !py.is_empty() {
            py.push(' ');
        }
        py.push_str(reading);
        traditional.push_str(if form.is_empty() { token } else { form });
        rest = &rest[token.len()..];
    }
    if text == traditional {
        traditional.clear();
    }
    Some((py, traditional))
}

// Zipf is log10 occurrences per billion, recorded in hundredths. Match
// the scale of the smaller word list before combining the two estimates.
pub(super) fn balance(words: &mut Words, primary: &Primary, source: &str) -> Result<()> {
    let mut counts = HashMap::new();
    for line in source.lines() {
        let (text, n) = line
            .split_once('\t')
            .context("missing aggregate word frequency")?;
        let z = n.parse::<u32>()?;
        ensure!(
            (200..=900).contains(&z)
                && (1..=6).contains(&text.chars().count())
                && text.chars().all(is_han),
            "invalid aggregate word frequency"
        );
        let freq = 10_f64.powf(z as f64 / 100. - 1.25).round() as u32;
        counts.insert(text, (z, freq));
    }
    let mut totals = HashMap::new();
    let mut readings = HashMap::new();
    for ((text, py), (_, weight)) in words.iter() {
        if !py.contains(' ') {
            continue;
        }
        for (c, syl) in text.chars().zip(py.split_whitespace()) {
            let evidence = weight.saturating_add(1).ilog2() + 1;
            *totals.entry(c).or_insert(0u32) += evidence;
            *readings.entry((c, syl.to_owned())).or_insert(0u32) += evidence;
        }
    }
    for ((text, py), (_, weight)) in words.iter_mut() {
        let n = counts.get(text.as_str()).map_or(0, |&(_, n)| n);
        let alt = primary.get(text).is_some_and(|s| s != py);
        let single = !py.contains(' ');
        let other = if single { n / 3 } else { n * 3 };
        let other = if alt { other / 6 } else { other };
        *weight = (((*weight as f64 + 5.).powi(2) * (other as f64 + 20.))
            .cbrt()
            .round()) as u32;
        if single && alt {
            let c = text.chars().next().unwrap();
            let total = totals.get(&c).copied().unwrap_or(0) + 10;
            let count = readings.get(&(c, py.to_owned())).copied().unwrap_or(0);
            let ratio = (count * 800 / total).clamp(5, 100);
            *weight = (*weight * ratio / 100).max(1);
        }
    }
    for (text, (z, count)) in counts {
        if z < 290 || primary.contains_key(text) || text.chars().count() < 2 {
            continue;
        }
        if let Some((py, traditional)) = transcribe(text, primary, words) {
            words
                .entry((text.to_owned(), py))
                .or_insert_with(|| (traditional, (u64::from(count) * 48).isqrt() as u32));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supplement_uses_compound_readings_and_keeps_existing_forms() -> Result<()> {
        let mut words = Words::from([
            (("银行".into(), "yin hang".into()), ("銀行".into(), 10)),
            (("卡".into(), "ka".into()), (String::new(), 3)),
        ]);
        let readings = Primary::from([
            ("银行".into(), "yin hang".into()),
            ("卡".into(), "ka".into()),
        ]);
        let sample = "a\nb\nWord\tWCount\tW/million\tlogW\tW-CD\t...\n银行卡\t36\t1\t2\t25\n";
        let mut stats = Stats::default();
        combine(
            &mut words,
            &readings,
            "卡 30 n\n银行 987 n\n银行卡 39 n\n银行员 95 n\n卡卡 145 nr\n",
            sample,
            &mut stats,
        )?;
        assert_eq!(stats.grams[&gram('\0', '卡', '\0')], 60);
        assert_eq!(words.len(), 3);
        assert_eq!(words[&("银行卡".into(), "yin hang ka".into())].0, "銀行卡");
        assert_eq!(words[&("卡".into(), "ka".into())].1, 3);
        assert!(combine(&mut words, &readings, "银行 0 n", sample, &mut stats).is_err());
        assert!(
            combine(
                &mut words,
                &readings,
                "银行 4 n",
                &sample.replace("25", "50"),
                &mut stats
            )
            .is_err()
        );
        Ok(())
    }
}
