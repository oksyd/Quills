//! Independent vocabulary diagnostic. Use HSK 3.0 and the main sheet of
//! NAER's 2026 TBCL (CC BY), never decoder candidates or their ranks.
use super::{is_han, paths, pinyin, quality, readings::Simplifier};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet, btree_map::Entry},
    fmt::Write,
    fs,
    path::Path,
};

#[derive(Default)]
struct Vocabulary {
    words: BTreeMap<String, Reading>,
    single: usize,
    invalid: usize,
    duplicate: usize,
}

struct Reading {
    full: String,
    suffix_r: bool,
}

impl Vocabulary {
    fn add(&mut self, word: &str, reading: &str) {
        let reading = reading.trim();
        // Distinguish zhèr (one syllable) from nǚ'ér before stripping tones.
        let suffix_r = word.ends_with('儿')
            && reading.ends_with('r')
            && !reading.ends_with("ér")
            && !reading.ends_with("'er");
        let full = quality::normalize(reading);
        if word.is_empty() || !word.chars().all(is_han) || full.is_empty() {
            self.invalid += 1;
        } else if word.chars().count() - usize::from(suffix_r) < 2 {
            self.single += 1;
        } else if let Entry::Vacant(entry) = self.words.entry(word.to_owned()) {
            entry.insert(Reading { full, suffix_r });
        } else {
            self.duplicate += 1;
        }
    }

    fn hsk(&mut self, csv: &str) -> Result<()> {
        let mut lines = csv.lines();
        ensure!(
            lines
                .next()
                .is_some_and(|h| h.starts_with("ID,Simplified,Traditional,Pinyin,")),
            "invalid HSK 3.0 header"
        );
        for line in lines {
            let fields: Vec<_> = line.splitn(5, ',').collect();
            ensure!(fields.len() == 5, "invalid HSK 3.0 vocabulary format");
            self.add(
                fields[1].split('|').next().unwrap(),
                fields[3].split('|').next().unwrap(),
            );
        }
        Ok(())
    }

    // Read only the pinned sheet's serial number, headword and Pinyin fields.
    // Do not accidentally include the two appendices or silent blank rows.
    fn tbcl(&mut self, xml: &str, script: &Simplifier) -> Result<usize> {
        let sheet = xml
            .split_once("<table:table table:name=\"【主詞表】TBCL華語文詞表2026修訂版\"")
            .and_then(|(_, s)| s.split_once("</table:table>"))
            .context("missing 2026 TBCL main vocabulary sheet")?
            .0;
        let mut rows = sheet
            .split("<table:table-row ")
            .skip(1)
            .filter(|r| r.contains("<text:p>"));
        let (id, word, py) = cells(rows.next().context("empty TBCL header")?)?;
        ensure!(
            id == "序號" && word == "詞語" && py == "漢語拼音",
            "invalid TBCL header"
        );
        let mut count = 0;
        for row in rows {
            let (id, word, py) = cells(row)?;
            count += 1;
            ensure!(
                id.parse::<usize>()? == count,
                "nonconsecutive TBCL record IDs"
            );
            let word = word
                .split(['／', '/'])
                .next()
                .unwrap()
                .trim()
                .trim_end_matches(|c: char| c.is_ascii_digit());
            let py = py.split(['／', '/', '(', '（']).next().unwrap();
            self.add(&script.convert(word), py);
        }
        Ok(count)
    }
}

fn cells(row: &str) -> Result<(String, String, String)> {
    let mut cells = row.split("<table:table-cell ").skip(1);
    let value = |cell: Option<&str>| {
        let text = cell
            .and_then(|s| s.split_once("<text:p>"))
            .and_then(|(_, s)| s.split_once("</text:p>"))
            .context("empty TBCL cell")?
            .0;
        Ok::<String, anyhow::Error>(
            text.split('<')
                .map(|s| s.split_once('>').map_or(s, |(_, t)| t))
                .collect(),
        )
    };
    Ok((
        value(cells.next())?,
        value(cells.next())?,
        value(cells.nth(2))?,
    ))
}

fn shortcuts(word: &str, reading: &Reading, legal: &HashSet<&str>) -> Option<[String; 2]> {
    let full = &reading.full;
    let suffix = usize::from(reading.suffix_r);
    let parts = quality::split(
        &full[..full.len() - suffix],
        word.chars().count() - suffix,
        legal,
    )?;
    let initials: String = parts.iter().map(|s| &s[..1]).collect();
    let partial = format!("{}{}", parts[0], &initials[1..]);
    (initials != *full).then_some([initials, partial])
}

fn generate(words: &BTreeMap<String, Reading>) -> Result<String> {
    let legal = pinyin::SYLLABLES.split_whitespace().collect();
    let mut full_counts = HashMap::new();
    let mut short_counts = HashMap::new();
    let mut abbreviated = Vec::new();
    for (word, reading) in words {
        *full_counts.entry(&reading.full).or_insert(0) += 1;
        if let Some([initials, partial]) = shortcuts(word, reading, &legal) {
            // Count all possible targets before assigning a mode to any word.
            *short_counts.entry(initials.clone()).or_insert(0) += 1;
            let second = (partial != initials && partial != reading.full).then_some(partial);
            if let Some(key) = &second {
                *short_counts.entry(key.clone()).or_insert(0) += 1;
            }
            abbreviated.push((word, initials, second));
        }
    }

    let mut rows = String::new();
    let mut isolated = 0;
    for (word, reading) in words {
        let code = &reading.full;
        let unique = full_counts[code] == 1;
        isolated += usize::from(unique);
        let class = if unique { "isolated" } else { "ambiguous" };
        writeln!(rows, "all\t{code}\t{word}\n{class}\t{code}\t{word}")?;
    }
    let mixed = abbreviated.len();
    let mut mixed_isolated = 0;
    let mut spelled = 0;
    // Alternate in Unicode surface order. Reserve initial-only slots for
    // words where spelling the first syllable would produce no new shortcut.
    let mut flexible = abbreviated.iter().filter(|(_, _, p)| p.is_some()).count();
    for (i, (word, initials, partial)) in abbreviated.into_iter().enumerate() {
        let code = if let Some(p) = partial {
            flexible -= 1;
            if spelled < mixed / 2 && (spelled * 2 < i || spelled + flexible < mixed / 2) {
                spelled += 1;
                p
            } else {
                initials
            }
        } else {
            initials
        };
        let unique = short_counts[&code] == 1;
        mixed_isolated += usize::from(unique);
        let class = if unique {
            "mixed_isolated"
        } else {
            "mixed_ambiguous"
        };
        writeln!(rows, "mixed\t{code}\t{word}\n{class}\t{code}\t{word}")?;
    }
    let all = words.len();
    println!(
        "all={all} isolated={isolated} ambiguous={} full-codes={}",
        all - isolated,
        full_counts.len()
    );
    println!(
        "mixed={mixed} mixed_isolated={mixed_isolated} mixed_ambiguous={} initials={} first-spelled={spelled} unshortened={}",
        mixed - mixed_isolated,
        mixed - spelled,
        all - mixed
    );
    Ok(rows)
}

pub(super) fn run(source: &Path, hsk: &Path, tbcl: &Path, output: &Path) -> Result<()> {
    let (_, script) = quality::sources(source)?;
    let mut vocab = Vocabulary::default();
    // HSK's first listed reading wins when the two lists share a headword.
    vocab.hsk(&fs::read_to_string(hsk)?)?;
    let hsk_words = vocab.words.len();
    let count = vocab.tbcl(&fs::read_to_string(tbcl)?, &script)?;
    ensure!(
        count == 13_290,
        "unexpected TBCL main sheet row count of {count}"
    );
    println!(
        "hsk={hsk_words} tbcl-added={} single={} invalid={} duplicate={}",
        vocab.words.len() - hsk_words,
        vocab.single,
        vocab.invalid,
        vocab.duplicate
    );
    let rows = generate(&vocab.words)?;
    paths::atomic_write(output, rows.as_bytes(), false)?;
    println!("vocabulary sha256={:x}", Sha256::digest(rows.as_bytes()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separate_syllable_and_erhua_have_different_lengths() -> Result<()> {
        let mut vocab = Vocabulary::default();
        vocab.add("这儿", "zhèr");
        vocab.add("女儿", "nǚ'ér");
        vocab.add("模特儿", "mótèr");
        assert_eq!(vocab.single, 1);
        let rows = generate(&vocab.words)?;
        assert!(rows.contains("mixed\tne\t女儿\n"));
        assert!(rows.contains("mixed\tmot\t模特儿\n"));
        Ok(())
    }

    #[test]
    fn keep_all_homophones_and_count_collisions_before_mode_selection() -> Result<()> {
        let mut vocab = Vocabulary::default();
        for (word, py) in [
            ("书法", "shūfǎ"),
            ("抒发", "shūfā"),
            ("沙发", "shāfā"),
            ("门口", "ménkǒu"),
        ] {
            vocab.add(word, py);
        }
        let rows = generate(&vocab.words)?;
        for word in ["书法", "抒发"] {
            assert!(rows.contains(&format!("all\tshufa\t{word}\nambiguous\tshufa\t{word}\n")));
        }
        assert!(rows.contains("isolated\tshafa\t沙发\n"));
        assert!(rows.contains("mixed_ambiguous\tshuf\t抒发\n"));
        assert!(rows.contains("mixed_ambiguous\tsf\t沙发\n"));
        assert!(rows.contains("mixed_isolated\tmenk\t门口\n"));
        assert_eq!(rows.lines().count(), 16);
        Ok(())
    }

    #[test]
    fn pinned_sheet_and_first_headwords_only() -> Result<()> {
        let row = |a, b, c| {
            format!(
                "<table:table-row x>{}</table:table-row>",
                [a, b, "", "", c]
                    .map(|s| format!("<table:table-cell x><text:p>{s}</text:p></table:table-cell>"))
                    .concat()
            )
        };
        let xml = format!(
            "<table:table table:name=\"【主詞表】TBCL華語文詞表2026修訂版\">{}{}{}</table:table>{}",
            row("序號", "詞語", "漢語拼音"),
            row("1", "门口1／大门", "ménkǒu / dàmén"),
            row("2", "书法", "shū<text:span>fǎ</text:span> (變) x"),
            row("3", "沙发", "shāfā")
        );
        let mut vocab = Vocabulary::default();
        vocab.hsk("ID,Simplified,Traditional,Pinyin,POS\n1,门口|大门,,menkou|damen,N\n")?;
        assert_eq!(vocab.tbcl(&xml, &Simplifier::default())?, 2);
        assert_eq!(vocab.duplicate, 1);
        assert_eq!(vocab.words.len(), 2);
        assert_eq!(vocab.words["书法"].full, "shufa");
        assert!(
            vocab
                .tbcl(&xml.replace(">2<", ">4<"), &Simplifier::default())
                .is_err()
        );
        Ok(())
    }
}
