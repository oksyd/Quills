//! Additional observations from short encyclopedic titles and published
//! word pair counts. Neither is treated as a complete sentence.
use super::{Stats, gram, gz, is_han, parse_readings, paths};
use anyhow::{Context, Result, ensure};
use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    path::Path,
};

pub(super) fn titles(index: &Path, lexicon: &Path, out: &Path) -> Result<()> {
    let (_, script) = parse_readings(&fs::read(lexicon)?)?;
    let mut seen = HashSet::new();
    let mut rows = GzEncoder::new(Vec::new(), Compression::best());
    for line in BufReader::new(File::open(index)?).lines() {
        let line = line?;
        let mut parts = line.splitn(3, ':');
        parts.next();
        let id = parts.next().context("missing page ID")?.parse::<u32>()?;
        let title = parts.next().context("missing page title")?;
        if (2..=4).contains(&title.chars().count()) && title.chars().all(is_han) {
            let text = script.convert(title);
            if seen.insert(text.clone()) {
                writeln!(rows, "{id}\t{text}")?;
            }
        }
    }
    ensure!(!seen.is_empty(), "no titles found");
    println!("titles={}", seen.len());
    paths::atomic_write(out, &rows.finish()?, true)
}

fn book_line(line: &str) -> Result<Option<(&str, &str, u64)>> {
    let mut fields = line.trim_end().split('\t');
    let Some((x, y)) = fields.next().and_then(|s| s.split_once(' ')) else {
        return Ok(None);
    };
    // The same observation also appears with POS tags on either or both
    // words. Use just the plain form. Reject spaces, tags and punctuation.
    if [x, y]
        .iter()
        .any(|s| s.is_empty() || s.chars().count() > 5 || !s.chars().all(is_han))
    {
        return Ok(None);
    }
    let mut total = 0u64;
    for field in fields {
        let mut parts = field.split(',');
        let year = parts.next().context("missing year")?.parse::<u16>()?;
        let count = parts
            .next()
            .context("missing written frequency")?
            .parse::<u32>()?;
        if year >= 1980 {
            total += u64::from(count);
        }
    }
    Ok((total >= 40).then_some((x, y, total)))
}
pub(super) fn books(dir: &Path, limit: usize, out: &Path) -> Result<()> {
    let mut rows = GzEncoder::new(Vec::new(), Compression::best());
    let mut kept = 0;
    for i in 0..6 {
        let f = File::open(dir.join(format!("2-{i:05}-of-00006.gz")))?;
        let mut reader = BufReader::new(MultiGzDecoder::new(f));
        let mut line = String::new();
        for _ in 0..limit {
            line.clear();
            ensure!(
                reader.read_line(&mut line)? > 0 && line.ends_with('\n'),
                "book word-pair shard is too short"
            );
            if let Some((a, b, count)) = book_line(&line)? {
                writeln!(rows, "{a}\t{b}\t{count}")?;
                kept += 1;
            }
        }
    }
    ensure!(kept > 0, "no usable book word pairs");
    println!("book pairs={kept}");
    paths::atomic_write(out, &rows.finish()?, true)
}

pub(super) fn add_titles(stats: &mut Stats, bytes: &[u8]) -> Result<()> {
    for row in gz(bytes)?.lines() {
        let (_, title) = row.split_once('\t').context("corrupt title record")?;
        ensure!(
            (2..=4).contains(&title.chars().count()) && title.chars().all(is_han),
            "title is not a short word"
        );
        let mut a = '\0';
        let mut b = '\0';
        for c in title.chars() {
            if b != '\0' {
                *stats.grams.entry(gram('\0', b, c)).or_default() += 4;
            }
            if a != '\0' {
                *stats.grams.entry(gram(a, b, c)).or_default() += 16;
            }
            a = b;
            b = c;
        }
    }
    Ok(())
}

pub(super) fn add_books(stats: &mut Stats, bytes: &[u8]) -> Result<()> {
    for row in gz(bytes)?.lines() {
        let mut fields = row.split('\t');
        let (Some(x), Some(y), Some(n), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            anyhow::bail!("invalid book word-pair record")
        };
        let n = n.parse::<u64>()?;
        ensure!(
            n <= 10_000_000_000
                && [x, y]
                    .iter()
                    .all(|s| !s.is_empty() && s.chars().all(is_han)),
            "invalid book word pair"
        );
        let inc = n.isqrt() as u32 * 2;
        let mut l = x.chars().rev();
        let b = l.next().unwrap();
        let mut r = y.chars();
        let c = r.next().unwrap();
        let mut add = |key| -> Result<()> {
            let v = stats.grams.entry(key).or_default();
            *v = v.checked_add(inc).context("written frequency overflow")?;
            Ok(())
        };
        add(gram('\0', b, c))?;
        let a = l.next();
        let d = r.next();
        if let (Some(a), Some(d)) = (a, d)
            && let Some(key) = crate::engine::dictionary::fourgram([a, b, c, d])
        {
            add(key)?;
        }
        if let Some(a) = a {
            add(gram(a, b, c))?
        }
        if let Some(d) = d {
            add(gram(b, c, d))?
        }
    }
    Ok(())
}

// Aggregate over middle characters. The NUL in the middle is never emitted
// by the corpus scanner and keeps these counts separate from adjacent pairs.
pub(super) fn skip_pairs(stats: &mut Stats) -> Result<()> {
    let mut pairs = HashMap::<u64, u32>::new();
    for (&key, &value) in &stats.grams {
        let a = key >> 42;
        let c = key & 0x1fffff;
        if key >> 63 != 0 || a < 0x3400 || c < 0x3400 {
            continue;
        }
        let n = pairs.entry((a << 42) | c).or_default();
        *n = n.checked_add(value).context("skip-pair count overflow")?;
    }
    stats
        .grams
        .extend(pairs.into_iter().filter(|&(_, count)| count >= 48));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn count_each_untagged_pair_once() -> Result<()> {
        assert_eq!(
            book_line("开始 工作\t1950,999,300\t1980,33,17\t2000,75,1")?,
            Some(("开始", "工作", 108))
        );
        assert_eq!(book_line("开始_VERB 工作\t1980,75,35")?, None);
        assert_eq!(book_line("开始 工作\t1975,4000,4")?, None);
        Ok(())
    }
}
