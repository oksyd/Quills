//! Fixed source split and transparent, automatically transcribed evaluation.
//! No evaluation labels or per-input corrections enter the training pipeline.
use super::readings::{Primary, Simplifier, primary};
use super::*;
use std::collections::HashSet;

pub fn held_out(author: &str) -> bool {
    matches!(author, "LeviHighway" | "nickyeow" | DEVELOPMENT)
}
const DEVELOPMENT: &str = "GlossaMatik";

pub(super) fn normalize(input: &str) -> String {
    input
        .to_lowercase()
        .chars()
        .filter_map(|c| {
            Some(match c {
                'ā' | 'á' | 'ǎ' | 'à' => 'a',
                'ē' | 'é' | 'ě' | 'è' => 'e',
                'ī' | 'í' | 'ǐ' | 'ì' => 'i',
                'ō' | 'ó' | 'ǒ' | 'ò' => 'o',
                'ū' | 'ú' | 'ǔ' | 'ù' => 'u',
                'ü' | 'ǖ' | 'ǘ' | 'ǚ' | 'ǜ' => 'v',
                'a'..='z' => c,
                _ => return None,
            })
        })
        .collect()
}

pub(super) fn split<'a>(
    code: &'a str,
    len: usize,
    syllables: &HashSet<&str>,
) -> Option<Vec<&'a str>> {
    if len == 0 {
        return code.is_empty().then(Vec::new);
    }
    for i in (1..=code.len().min(6)).rev() {
        if syllables.contains(&code[..i])
            && let Some(mut rest) = split(&code[i..], len - 1, syllables)
        {
            rest.insert(0, &code[..i]);
            return Some(rest);
        }
    }
    None
}

fn mutate(code: &str, id: usize) -> String {
    let mut bytes = code.as_bytes().to_vec();
    let i = (id.wrapping_mul(7919) >> 3) % (bytes.len() - 1);
    match id % 4 {
        0 => {
            bytes.remove(i);
        }
        1 => bytes.insert(i, bytes[i]),
        2 => {
            let alphabet = b"qwertyuiopasdfghjklzxcvbnm";
            let k = alphabet.iter().position(|b| *b == bytes[i]).unwrap();
            bytes[i] = alphabet[if matches!(k, 9 | 18 | 25) {
                k - 1
            } else {
                k + 1
            }];
        }
        _ => {
            if let Some(j) = (0..bytes.len() - 1)
                .map(|j| (i + j) % (bytes.len() - 1))
                .find(|j| bytes[*j] != bytes[*j + 1])
            {
                bytes.swap(j, j + 1);
            }
        }
    }
    String::from_utf8(bytes).unwrap()
}

fn vocab(file: &Path, output: &mut String) -> Result<()> {
    let text = fs::read_to_string(file)?;
    let syllables = pinyin::SYLLABLES.split_whitespace().collect();
    let mut count = [0; 3];
    let mut seen = HashSet::new();
    for (id, line) in text.lines().enumerate().skip(1) {
        let fields: Vec<_> = line.splitn(5, ',').collect();
        ensure!(fields.len() == 5, "invalid HSK vocabulary format");
        let word = fields[1].split('|').next().unwrap();
        let code = normalize(fields[3].split('|').next().unwrap());
        if !word.chars().all(is_han) || code.is_empty() || !seen.insert((word, code.clone())) {
            continue;
        }
        output.push_str(&format!("word\t{code}\t{word}\n"));
        count[0] += 1;
        if word.chars().count() >= 2
            && let Some(syllables) = split(&code, word.chars().count(), &syllables)
        {
            let mixed = syllables
                .iter()
                .enumerate()
                .map(|(i, s)| if id % 2 == 1 && i == 0 { *s } else { &s[..1] })
                .collect::<String>();
            if mixed != code {
                output.push_str(&format!("mixed\t{mixed}\t{word}\n"));
                count[1] += 1;
            }
        }
        if (5..=24).contains(&code.len()) {
            let error = mutate(&code, id);
            if error != code {
                output.push_str(&format!("typo\t{error}\t{word}\n"));
                count[2] += 1;
            }
        }
    }
    println!("words={} mixed={} typos={}", count[0], count[1], count[2]);
    Ok(())
}

// Equality of a one-deletion fingerprint rejects exact duplicates, single
// substitutions, adjacent swaps and single insertions/deletions.
pub(super) fn fingerprints(s: &str) -> Vec<u64> {
    let mut result = vec![];
    for skip in 0..=s.chars().count() {
        let mut hash = 0xcbf29ce484222325u64;
        for (i, c) in s.chars().enumerate() {
            if i != skip {
                hash = (hash ^ c as u64).wrapping_mul(0x100000001b3);
            }
        }
        result.push(hash);
    }
    result
}

pub(super) fn sources(source: &Path) -> Result<(Primary, Simplifier)> {
    let (words, script) = parse_readings(&fs::read(source.join("cedict.gz"))?)?;
    let map = primary(&words, &fs::read(source.join("primary.tsv"))?)?;
    Ok((map, script))
}

pub(super) fn syllables<'a>(mut rest: &str, readings: &'a Primary) -> Option<Vec<&'a str>> {
    let mut out = Vec::new();
    while !rest.is_empty() {
        let (len, py) = rest
            .char_indices()
            .skip(1)
            .map(|(i, _)| i)
            .chain([rest.len()])
            .take(6)
            .filter_map(|i| readings.get(&rest[..i]).map(|py| (i, py)))
            .last()?;
        out.extend(py.split_ascii_whitespace());
        rest = &rest[len..];
    }
    Some(out)
}

pub(super) fn transcribe(rest: &str, readings: &Primary) -> Option<String> {
    let code = syllables(rest, readings)?.concat();
    (code.len() <= 128).then_some(code)
}

pub(super) fn exclude_clauses(line: &str, allowed: &mut HashSet<u64>) {
    for part in line.split(|c| !is_han(c)) {
        if (5..=21).contains(&part.chars().count()) {
            for hash in fingerprints(part) {
                allowed.remove(&hash);
            }
        }
    }
}

fn exclude_dumps(dumps: &[PathBuf], simpl: &Simplifier, allowed: &mut HashSet<u64>) -> Result<()> {
    for xml in dumps {
        news::visit(xml, simpl, |s| exclude_clauses(s, allowed), |_, _| Ok(()))?;
    }
    Ok(())
}

#[derive(clap::Args, Default)]
pub struct Exclusions {
    /// Exclude clauses from each Wikimedia training dump (repeatable).
    #[arg(long)]
    exclude_xml: Vec<PathBuf>,
    /// Write the intersecting fingerprints of two XML dumps to a new file.
    #[arg(long, requires = "exclude_xml")]
    write_exclusions: Option<PathBuf>,
    /// Reuse a verified fingerprint cache instead of scanning XML.
    #[arg(long, conflicts_with_all = ["exclude_xml", "write_exclusions"])]
    read_exclusions: Option<PathBuf>,
}

fn file_digest(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    std::io::copy(&mut fs::File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

// Bind the cache to both the raw inputs and the exact set reaching the XML
// exclusion step. Bump the format on changes to normalization or matching.
fn cache_key(
    task: &str,
    source: &Path,
    input: Option<&Path>,
    candidates: &[u64],
) -> Result<String> {
    use std::fmt::Write;
    let mut key = format!("quills-exclusions 1 {task}\n");
    for name in ["cedict.gz", "primary.tsv", "cmn.tsv.gz"] {
        writeln!(key, "{}  {name}", file_digest(&source.join(name))?)?;
    }
    if let Some(path) = input {
        writeln!(key, "{}  input", file_digest(path)?)?;
    }
    let mut hash = Sha256::new();
    for fingerprint in candidates {
        hash.update(fingerprint.to_le_bytes());
    }
    writeln!(key, "{:x}  candidates\nxml-sha256", hash.finalize())?;
    Ok(key)
}

fn read_cache(path: &Path, key: &str, allowed: &mut HashSet<u64>) -> Result<()> {
    // No valid cache can contain more records than the candidate set.
    const XML_HEADER: usize = 2 * (64 + 1) + 1;
    let limit = key.len() + XML_HEADER + 8 * allowed.len() + 32;
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        (32..=limit).contains(&bytes.len()),
        "invalid exclusion cache length"
    );
    let (data, checksum) = bytes.split_at(bytes.len() - 32);
    ensure!(
        &Sha256::digest(data)[..] == checksum,
        "exclusion cache checksum mismatch"
    );
    let body = data
        .strip_prefix(key.as_bytes())
        .context("exclusion cache version, sample set or input file mismatch")?;
    let (header, payload) = body
        .split_at_checked(XML_HEADER)
        .context("incomplete exclusion cache header")?;
    let mut lines = std::str::from_utf8(header)?.split('\n');
    let xml = [
        lines.next().unwrap_or_default(),
        lines.next().unwrap_or_default(),
    ];
    ensure!(
        xml[0] < xml[1]
            && xml
                .iter()
                .all(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            && header.ends_with(b"\n\n")
            && payload.len().is_multiple_of(8),
        "invalid exclusion cache format"
    );
    let mut previous = None;
    for &record in payload.as_chunks::<8>().0 {
        let fingerprint = u64::from_le_bytes(record);
        ensure!(
            previous.is_none_or(|p| p < fingerprint) && allowed.remove(&fingerprint),
            "invalid exclusion cache fingerprint"
        );
        previous = Some(fingerprint);
    }
    println!("xml-sha256={xml:?} excluded={}", payload.len() / 8);
    Ok(())
}

impl Exclusions {
    pub(super) fn has_xml_pair(&self) -> bool {
        self.read_exclusions.is_some() || matches!(self.exclude_xml.as_slice(), [a, b] if a != b)
    }

    fn apply(
        &self,
        task: &str,
        source: &Path,
        input: Option<&Path>,
        simplified: &Simplifier,
        allowed: &mut HashSet<u64>,
    ) -> Result<()> {
        if self.read_exclusions.is_none() && self.write_exclusions.is_none() {
            return exclude_dumps(&self.exclude_xml, simplified, allowed);
        }
        let mut candidates: Vec<_> = allowed.iter().copied().collect();
        candidates.sort_unstable();
        let key = cache_key(task, source, input, &candidates)?;
        if let Some(path) = &self.read_exclusions {
            return read_cache(path, &key, allowed);
        }
        let path = self.write_exclusions.as_ref().unwrap();
        ensure!(
            self.exclude_xml.len() == 2,
            "writing the exclusion cache requires two XML dumps"
        );
        let mut xml = [
            file_digest(&self.exclude_xml[0])?,
            file_digest(&self.exclude_xml[1])?,
        ];
        xml.sort_unstable();
        ensure!(
            xml[0] != xml[1],
            "the two XML dumps have identical contents"
        );
        exclude_dumps(&self.exclude_xml, simplified, allowed)?;
        // Store exactly the removed fingerprints, never references or raw XML.
        let mut data = format!("{key}{}\n{}\n\n", xml[0], xml[1]).into_bytes();
        for &fingerprint in &candidates {
            if !allowed.contains(&fingerprint) {
                data.extend_from_slice(&fingerprint.to_le_bytes());
            }
        }
        data.extend_from_slice(&Sha256::digest(&data));
        paths::atomic_write(path, &data, false)?;
        println!(
            "xml-sha256={xml:?} excluded={} cache-sha256={:x}",
            candidates.len() - allowed.len(),
            Sha256::digest(&data)
        );
        Ok(())
    }
}

fn sentences(
    source: &Path,
    hsk: &Path,
    out: &mut String,
    development: bool,
    exclusions: &Exclusions,
) -> Result<()> {
    let (readings, simpl) = sources(source)?;
    let mut fingerprints_seen = HashSet::new();
    let mut heldout = vec![];
    for line in gz(&fs::read(source.join("cmn.tsv.gz"))?)?.lines() {
        let mut fields = line.split('\t');
        let Some(sentence) = fields.nth(2) else {
            continue;
        };
        let Some(author) = fields.next() else {
            continue;
        };
        let clean: String = simpl
            .convert(sentence)
            .chars()
            .filter(|c| is_han(*c))
            .collect();
        if !(5..=21).contains(&clean.chars().count()) {
            continue;
        }
        if held_out(author) && (author == DEVELOPMENT) == development {
            if (6..=20).contains(&clean.chars().count())
                && !sentence.contains(|c: char| c.is_ascii_alphanumeric())
            {
                heldout.push(clean);
            }
        } else {
            fingerprints_seen.extend(fingerprints(&clean));
        }
    }
    let mut allowed: HashSet<_> = heldout.iter().flat_map(|s| fingerprints(s)).collect();
    exclusions.apply(
        if development {
            "development"
        } else {
            "samples"
        },
        source,
        (!development).then_some(hsk),
        &simpl,
        &mut allowed,
    )?;
    let mut n = 0;
    for text in heldout {
        let prints = fingerprints(&text);
        if prints
            .iter()
            .any(|hash| fingerprints_seen.contains(hash) || !allowed.contains(hash))
        {
            continue;
        }
        let Some(code) = transcribe(&text, &readings) else {
            continue;
        };
        fingerprints_seen.extend(prints);
        out.push_str(&format!("sentence\t{code}\t{text}\n"));
        n += 1;
        if n == if development { 1500 } else { 5000 } {
            break;
        }
    }
    println!("held-out Mandarin sentences={n}");
    Ok(())
}

/// Evaluation only. Never use references or their scores in build_data.
pub fn holdout(
    source: &Path,
    transcript: &Path,
    output: &Path,
    exclusions: &Exclusions,
) -> Result<()> {
    let (readings, simplified) = sources(source)?;
    let data = fs::read_to_string(transcript)?;
    let mut pool = BTreeMap::new();
    for line in data.lines() {
        let mut fields = line.split_whitespace();
        let Some(id) = fields.next() else { continue };
        ensure!(
            id.starts_with("BAC") && id.bytes().all(|c| c.is_ascii_alphanumeric()),
            "invalid AISHELL-1 record ID"
        );
        let text = fields.collect::<String>();
        if (6..=20).contains(&text.chars().count()) && text.chars().all(is_han) {
            pool.insert(Sha256::digest(id.as_bytes()), (id.to_owned(), text));
        }
    }
    select(
        source,
        output,
        exclusions,
        &readings,
        &simplified,
        pool.into_values(),
        ("aishell", "AISHELL-1", transcript),
    )
}

/// Use the two questions separately, never the semantic-equivalence label.
/// Hashing the normalized text also eliminates duplicates between splits.
pub(super) fn questions(
    source: &Path,
    input: &Path,
    output: &Path,
    exclusions: &Exclusions,
) -> Result<()> {
    #[derive(serde::Deserialize)]
    struct Pair {
        sentence1: String,
        sentence2: String,
    }
    let (mut readings, simplified) = sources(source)?;
    // The particle and the brand suffix are bei. The Buddhist chant
    // reading bai is inappropriate here. Keep the original holdouts frozen.
    readings.insert("呗".into(), "bei".into());
    let mut pool = BTreeMap::new();
    for (i, line) in fs::read_to_string(input)?.lines().enumerate() {
        let pair: Pair = serde_json::from_str(line)?;
        for (side, raw) in [pair.sentence1, pair.sentence2].into_iter().enumerate() {
            let text = raw
                .trim()
                .trim_end_matches(['？', '?', '！', '!', '。', '，']);
            if (6..=20).contains(&text.chars().count()) && text.chars().all(is_han) {
                pool.entry(Sha256::digest(text.as_bytes()))
                    .or_insert_with(|| (format!("{}-{}", i + 1, side + 1), text.to_owned()));
            }
        }
    }
    select(
        source,
        output,
        exclusions,
        &readings,
        &simplified,
        pool.into_values(),
        ("query", "AFQMC", input),
    )
}

fn select(
    source: &Path,
    output: &Path,
    exclusions: &Exclusions,
    readings: &Primary,
    simplified: &Simplifier,
    candidates: impl Iterator<Item = (String, String)>,
    (class, label, input): (&str, &str, &Path),
) -> Result<()> {
    let pool: Vec<_> = candidates.collect();
    let allowed = independent_filter(
        source, input, class, exclusions, readings, simplified, &pool,
    )?;
    write_selection(output, readings, pool, allowed, class, label)
}

pub(super) fn independent_filter(
    source: &Path,
    input: &Path,
    class: &str,
    exclusions: &Exclusions,
    readings: &Primary,
    simplified: &Simplifier,
    pool: &[(String, String)],
) -> Result<HashSet<u64>> {
    // Keep only the candidate fingerprints in memory. A training dump can
    // be far larger than this index. Duplicate candidates share the filter.
    let mut allowed: HashSet<_> = pool.iter().flat_map(|(_, s)| fingerprints(s)).collect();
    for word in readings.keys() {
        exclude_clauses(word, &mut allowed);
    }
    for row in gz(&fs::read(source.join("cmn.tsv.gz"))?)?.lines() {
        if let Some(raw) = row.split('\t').nth(2) {
            let clean = simplified.convert(raw);
            exclude_clauses(&clean, &mut allowed);
        }
    }
    exclusions.apply(class, source, Some(input), simplified, &mut allowed)?;
    Ok(allowed)
}

pub(super) fn write_selection(
    output: &Path,
    readings: &Primary,
    pool: Vec<(String, String)>,
    mut allowed: HashSet<u64>,
    class: &str,
    label: &str,
) -> Result<()> {
    // Preserve the 5,000-sentence cross-source baseline. For questions
    // reserve a separate 1,000-row development set before final testing.
    let target = if class == "query" { 6000 } else { 5000 };
    let mut n = 0;
    let mut rows = String::new();
    for (id, text) in pool {
        let keys = fingerprints(&text);
        if !keys.iter().all(|key| allowed.contains(key)) {
            continue;
        }
        let Some(raw) = transcribe(&text, readings) else {
            continue;
        };
        for key in keys {
            allowed.remove(&key);
        }
        rows.push_str(&format!("# {label} {id}\n{class}\t{raw}\t{text}\n"));
        n += 1;
        if n == target {
            break;
        }
    }
    ensure!(
        n == target,
        "insufficient independent samples, got {n} of {target} required"
    );
    paths::atomic_write(output, rows.as_bytes(), false)?;
    println!(
        "{n} independent {label} examples, sha256={:x}",
        Sha256::digest(rows.as_bytes())
    );
    Ok(())
}

#[cfg(test)]
#[test]
fn overlap_filter_handles_typos_and_adjacent_swaps() {
    let train: HashSet<_> = fingerprints("今晚回来吃饭").into_iter().collect();
    let overlaps = |s| fingerprints(s).iter().any(|k| train.contains(k));
    for shadow in [
        "今晚回来吃饭",
        "明晚回来吃饭",
        "今晚来回吃饭",
        "今晚回来吃晚饭",
        "今晚回吃饭",
    ] {
        assert!(overlaps(shadow));
    }
    assert!(!overlaps("明天上午开会"));
    let original = fingerprints("今晚回来吃饭");
    let mut allowed: HashSet<_> = original.iter().copied().collect();
    exclude_clauses("天气预报，明天上午开会。", &mut allowed);
    assert_eq!(allowed.len(), original.len());
    exclude_clauses("他说，今晚回来吃晚饭。", &mut allowed);
    assert!(allowed.len() < original.len());
}

pub fn samples(
    source: &Path,
    hsk: &Path,
    file: &Path,
    development: bool,
    exclusions: &Exclusions,
) -> Result<()> {
    let mut out = String::new();
    if !development {
        vocab(hsk, &mut out)?;
    }
    sentences(source, hsk, &mut out, development, exclusions)?;
    let replace = exclusions.read_exclusions.is_none() && exclusions.write_exclusions.is_none();
    if development {
        return paths::atomic_write(file, out.as_bytes(), replace);
    }
    for i in 0..200 {
        for s in [
            format!("https://example.org/v{i}?k={i}"),
            format!("/etc/Quills/v{i}/file-{i}.rs"),
            format!("v1.{i}.4+k3s1"),
            format!("Dev.Team{i}@example.org"),
            format!("192.168.1.{i}:8080"),
        ] {
            out.push_str(&format!("literal\t{s}\t{s}\n"));
        }
    }
    paths::atomic_write(file, out.as_bytes(), replace)
}

#[cfg(test)]
mod exclusion_tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn cache_flags_preserve_the_original_xml_requirements() {
        for task in ["samples", "holdout", "questions"] {
            let accepts = |flags: &[&str]| {
                crate::cli::Args::try_parse_from(
                    [
                        "quills", "tools", task, "input", "output", "--source", "corpus",
                    ]
                    .into_iter()
                    .chain(flags.iter().copied()),
                )
                .is_ok()
            };
            assert_eq!(accepts(&[]), task == "samples");
            assert!(accepts(&["--exclude-xml", "news"]));
            assert!(accepts(&["--read-exclusions", "cache"]));
            assert!(!accepts(&["--write-exclusions", "cache"]));
            assert!(!accepts(&[
                "--read-exclusions",
                "cache",
                "--exclude-xml",
                "news"
            ]));
            assert!(accepts(&[
                "--exclude-xml",
                "news",
                "--exclude-xml",
                "wiki",
                "--write-exclusions",
                "cache",
            ]));
        }
    }

    #[test]
    fn cached_removals_reproduce_the_scan_and_bind_the_input_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        for name in ["cedict.gz", "primary.tsv", "cmn.tsv.gz"] {
            fs::write(root.join(name), name)?;
        }
        let input = root.join("input");
        fs::write(&input, "original")?;
        let mut xml = vec![];
        for (id, sentence) in ["今晚回来吃晚饭", "明天去学校读书"].iter().enumerate()
        {
            let path = root.join(format!("{id}.xml"));
            fs::write(
                &path,
                format!(
                    "<mediawiki>\n<page>\n<ns>0</ns><id>{id}</id><revision><id>5</id>\n\
                 <text bytes=\"100\">{sentence}，我们一起出发。</text></revision>\n\
                 </page>\n</mediawiki>\n"
                ),
            )?;
            xml.push(path);
        }
        let seeds = || {
            ["今晚回来吃饭", "明天去学校读书", "夏天快要到了"]
                .into_iter()
                .flat_map(fingerprints)
                .collect::<HashSet<_>>()
        };
        let filter = |options: &Exclusions, task: &str, mut keys| -> Result<HashSet<u64>> {
            options.apply(task, root, Some(&input), &Simplifier::default(), &mut keys)?;
            Ok(keys)
        };
        let mut scan = Exclusions {
            exclude_xml: xml.clone(),
            ..Default::default()
        };
        let expected = filter(&scan, "samples", seeds())?;
        assert!(expected.len() < seeds().len() && !expected.is_empty());
        let cache = root.join("saved.bin");
        scan.write_exclusions = Some(cache.clone());
        assert_eq!(filter(&scan, "samples", seeds())?, expected);
        assert!(filter(&scan, "samples", seeds()).is_err());
        let reversed = root.join("reversed.bin");
        scan.write_exclusions = Some(reversed.clone());
        scan.exclude_xml.reverse();
        filter(&scan, "samples", seeds())?;
        assert_eq!(fs::read(&cache)?, fs::read(reversed)?);
        for file in xml {
            fs::remove_file(file)?;
        }
        let read = Exclusions {
            read_exclusions: Some(cache.clone()),
            ..Default::default()
        };
        assert_eq!(filter(&read, "samples", seeds())?, expected);
        assert!(filter(&read, "development", seeds()).is_err());
        let mut other = seeds();
        other.insert(123);
        assert!(filter(&read, "samples", other).is_err());
        fs::write(&input, "changed")?;
        assert!(filter(&read, "samples", seeds()).is_err());
        fs::write(&input, "original")?;
        fs::write(root.join("primary.tsv"), "changed")?;
        assert!(filter(&read, "samples", seeds()).is_err());
        Ok(())
    }

    #[test]
    fn reject_corrupt_or_inconsistent_cache_records() -> Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let bytes = |ids: &[u64]| {
            let mut data = format!("key\n{:064x}\n{:064x}\n\n", 1, 2).into_bytes();
            for id in ids {
                data.extend_from_slice(&id.to_le_bytes());
            }
            data.extend_from_slice(&Sha256::digest(&data));
            data
        };
        let check = |data: &[u8]| {
            fs::write(file.path(), data)?;
            read_cache(file.path(), "key\n", &mut HashSet::from([1, 2, 3]))
        };
        check(&bytes(&[]))?;
        check(&bytes(&[1, 3]))?;
        let mut damaged = bytes(&[1, 2]);
        damaged[0] ^= 1;
        assert!(check(&damaged).is_err());
        assert!(check(&damaged[..10]).is_err());
        assert!(check(&bytes(&[1, 1])).is_err());
        assert!(check(&bytes(&[2, 1])).is_err());
        assert!(check(&bytes(&[4])).is_err());
        Ok(())
    }
}
