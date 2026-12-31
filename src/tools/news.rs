//! Extract dictionary occurrences and N-gram counts from Wikimedia prose.
//! Page and revision IDs let a reader look up the original and its contributors.
use super::{Stats, gz, is_han, parse_readings, paths};
use anyhow::{Context, Result, ensure};
use flate2::{Compression, write::GzEncoder};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
};

fn prose(line: &str) -> String {
    let mut text = String::new();
    let mut rest = line.trim();
    if rest.starts_with(['|', '!', '*', '=', ':', '#', ';']) {
        return text;
    }
    while !rest.is_empty() {
        if let Some(body) = rest.strip_prefix("[[") {
            let Some((link, tail)) = body.split_once("]]") else {
                break;
            };
            if !link.contains(':') {
                text.push_str(link.rsplit('|').next().unwrap_or(""));
            }
            rest = tail;
        } else if let Some(body) = rest.strip_prefix("{{") {
            let Some((_, tail)) = body.split_once("}}") else {
                break;
            };
            rest = tail;
        } else if let Some(body) = rest.strip_prefix("&lt;") {
            let Some((_, tail)) = body.split_once("&gt;") else {
                break;
            };
            rest = tail;
        } else {
            let c = rest.chars().next().unwrap();
            if c != '\'' {
                text.push(c);
            }
            rest = &rest[c.len_utf8()..];
        }
    }
    text
}

fn article(page: &str) -> Option<(u32, u32, &str)> {
    if !page.contains("<ns>0</ns>") || page.contains("<redirect ") {
        return None;
    }
    let (head, revision) = page.split_once("<revision>")?;
    let id = |s: &str| {
        s.split_once("<id>")?
            .1
            .split_once("</id>")?
            .0
            .parse::<u32>()
            .ok()
    };
    let body = revision
        .split_once("<text ")?
        .1
        .split_once('>')?
        .1
        .split_once("</text>")?
        .0;
    Some((id(head)?, id(revision)?, body))
}

pub fn extract(xml: &Path, output: &Path, readings: &Path, wikipedia: bool) -> Result<()> {
    let (words, simplified) = parse_readings(&fs::read(readings)?)?;
    let mut stats = Stats::default();
    for ((word, _), _) in words {
        stats.occurrences.insert(word, 0);
    }
    let mut out = GzEncoder::new(Vec::new(), Compression::best());
    let pages = visit(
        xml,
        &simplified,
        |s| stats.add(&super::numbers::spoken(s)),
        |id, revision| {
            writeln!(out, "P\t{id}\t{revision}")?;
            Ok(())
        },
    )?;
    let ordered = stats.occurrences.into_iter().collect::<BTreeMap<_, _>>();
    for (word, count) in ordered {
        if count >= 2 {
            writeln!(out, "W\t{word}\t{count}")?;
        }
    }
    let (pair, triple) = if wikipedia { (2, 3) } else { (2, 2) };
    for (gram, count) in stats.grams {
        if count >= if gram < (1 << 42) { pair } else { triple } {
            writeln!(out, "G\t{gram}\t{count}")?;
        }
    }
    let bytes = out.finish()?;
    println!("articles={pages} bytes={}", bytes.len());
    paths::atomic_write(output, &bytes, true)
}

/// Both frequency collection and cross-source duplicate removal must
/// inspect the same normalized sentences.
pub(super) fn visit(
    xml: &Path,
    simplified: &super::readings::Simplifier,
    mut process: impl FnMut(&str),
    mut mark: impl FnMut(u32, u32) -> Result<()>,
) -> Result<usize> {
    let mut pages = 0;
    let mut page = String::new();
    let mut done = false;
    for line in BufReader::new(fs::File::open(xml)?).lines() {
        let line = line?;
        if line.trim() == "</mediawiki>" {
            done = true;
            break;
        }
        if line.trim() == "<page>" {
            page.clear();
        }
        page.push_str(&line);
        page.push('\n');
        ensure!(page.len() <= 8 << 20, "XML page exceeds the size limit");
        if line.trim() != "</page>" {
            continue;
        }
        if let Some((id, revision, content)) = article(&page) {
            let mut used = false;
            for raw in content.lines() {
                let line = prose(raw);
                if line.chars().filter(|c| is_han(*c)).take(10).count() < 10 {
                    continue;
                }
                let clean = simplified.convert(&line);
                process(&clean);
                used = true;
            }
            if used {
                mark(id, revision)?;
                pages += 1;
            }
        }
    }
    ensure!(done && pages > 0, "incomplete XML or no usable text");
    Ok(pages)
}

pub(super) const SCALE: u32 = 96;

pub fn augment(stats: &mut Stats, bytes: &[u8], wikipedia: bool) -> Result<()> {
    // The Wikipedia shard contains far more prose than the news dump.
    // Keep high-frequency encyclopedic terms from dominating conversation.
    let (word_scale, gram_scale) = if wikipedia { (8, 96) } else { (1, 12) };
    for line in gz(bytes)?.lines() {
        let mut fields = line.split('\t');
        let (Some(kind), Some(key), Some(count), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            anyhow::bail!("unknown Wikimedia statistics format")
        };
        let n = count.parse::<u32>()?;
        match kind {
            "P" => continue,
            "W" => {
                // Compress the long tail of domain-specific word counts.
                let count = stats
                    .occurrences
                    .get_mut(key)
                    .context("reading data version mismatch")?;
                let increment = n.div_ceil(word_scale).isqrt();
                *count = count
                    .checked_add(increment)
                    .context("word frequency out of range")?;
            }
            "G" => {
                let key = key.parse()?;
                ensure!(key != 0, "reserved language model key");
                let count = stats.grams.entry(key).or_default();
                let increment = n
                    .checked_mul(SCALE / gram_scale)
                    .context("language model count overflow")?;
                *count = count
                    .checked_add(increment)
                    .context("language model count overflow")?;
            }
            _ => anyhow::bail!("invalid Wikimedia statistics record"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_and_namespaces() {
        assert_eq!(
            prose("{{date|date}}今天[[校门|学校]]开学[[File:test.png]]。"),
            "今天学校开学。"
        );
        assert!(article("<ns>4</ns><id>1</id><revision>").is_none());
        assert!(article("<ns>0</ns><redirect title=\"Main\"/>").is_none());
    }
}
