//! Independent MASSIVE zh-CN evaluation. Selection sees the source, reading
//! table and overlap filters only. Keep all official partitions out of training.
use super::{
    corpus::{self, Kind},
    is_han, quality,
};
use anyhow::{Context, Result, ensure};
use flate2::read::MultiGzDecoder;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

#[derive(serde::Deserialize)]
struct Utterance {
    id: String,
    locale: String,
    utt: String,
}

fn candidates(source: &str, expected: usize) -> Result<Vec<(String, String)>> {
    let mut seen = HashSet::new();
    let mut pool = Vec::new();
    for (i, line) in source.lines().enumerate() {
        let row: Utterance =
            serde_json::from_str(line).with_context(|| format!("MASSIVE line {}", i + 1))?;
        ensure!(
            row.locale == "zh-CN"
                && !row.id.is_empty()
                && row.id.bytes().all(|b| b.is_ascii_digit())
                && seen.insert(row.id.clone()),
            "wrong locale or invalid or duplicate ID on MASSIVE line {}",
            i + 1
        );
        let compact: String = row.utt.split_whitespace().collect();
        let text = compact.trim_end_matches(['。', '？', '！', '.', '?', '!', '…']);
        if (6..=20).contains(&text.chars().count()) && text.chars().all(is_han) {
            pool.push((row.id, text.to_owned()));
        }
    }
    ensure!(
        seen.len() == expected,
        "expected {expected} MASSIVE records, got {}",
        seen.len()
    );
    // Sort by the original record identifier, independent of text and split.
    pool.sort_by_cached_key(|(id, _)| Sha256::digest(id.as_bytes()));
    Ok(pool)
}

#[derive(clap::Args)]
pub struct Training {
    /// Also exclude the four Haidass dialogue shards (repeat for each JSONL.gz).
    #[arg(long)]
    exclude_chat: Vec<PathBuf>,
    /// Also exclude MOT paragraphs from the concatenated article JSON stream.
    #[arg(long)]
    exclude_article: Option<PathBuf>,
}

// A complete test sentence can occur inside a longer training clause. Check
// the full suffix only when its first four characters match a test sentence.
fn screen(line: &str, prefixes: &HashMap<&str, Vec<&str>>, allowed: &mut HashSet<u64>) {
    quality::exclude_clauses(line, allowed);
    for clause in line.split(|c| !is_han(c)) {
        if clause.chars().take(8).count() < 8 {
            continue;
        }
        for (i, _) in clause.char_indices() {
            let suffix = &clause[i..];
            let Some((end, _)) = suffix.char_indices().nth(4) else {
                break;
            };
            if let Some(probes) = prefixes.get(&suffix[..end]) {
                for &probe in probes {
                    if suffix.starts_with(probe) {
                        quality::exclude_clauses(probe, allowed);
                    }
                }
            }
        }
    }
}

impl Training {
    fn exclude(&self, pool: &[(String, String)], allowed: &mut HashSet<u64>) -> Result<()> {
        let mut prefixes = HashMap::<&str, Vec<&str>>::new();
        for (_, text) in pool {
            let (end, _) = text.char_indices().nth(4).unwrap();
            prefixes.entry(&text[..end]).or_default().push(text);
        }
        let before = allowed.len();
        let mut process = |line: &str| {
            screen(line, &prefixes, allowed);
            Ok(())
        };
        let mut chat = 0;
        if !self.exclude_chat.is_empty() {
            let mut paths = HashSet::new();
            ensure!(self.exclude_chat.len() == 4, "provide four dialogue shards");
            for file in &self.exclude_chat {
                ensure!(
                    paths.insert(file.canonicalize()?),
                    "duplicate dialogue shard path"
                );
                let reader = MultiGzDecoder::new(fs::File::open(file)?);
                chat += corpus::visit(reader, Kind::Dialogue, &mut process)?;
            }
            ensure!(
                chat == 1_065_559,
                "unexpected dialogue record count of {chat}"
            );
        }
        let mut articles = 0;
        if let Some(path) = &self.exclude_article {
            articles = corpus::visit(fs::File::open(path)?, Kind::Article, process)?;
            ensure!(
                articles == 285_579,
                "unexpected article count of {articles}"
            );
        }
        println!(
            "supplemental filtering chat={chat} articles={articles} excluded-fingerprints={}",
            before - allowed.len()
        );
        Ok(())
    }
}

pub(super) fn run(
    source: &Path,
    input: &Path,
    output: &Path,
    exclusions: &quality::Exclusions,
    training: &Training,
) -> Result<()> {
    ensure!(
        exclusions.has_xml_pair(),
        "provide two Wikimedia XML dumps or an exclusion cache"
    );
    let pool = candidates(&fs::read_to_string(input)?, 16_521)?;
    println!("MASSIVE zh-CN rows=16521 valid-texts={}", pool.len());
    let (readings, simplified) = quality::sources(source)?;
    let mut allowed = quality::independent_filter(
        source,
        input,
        "utterance",
        exclusions,
        &readings,
        &simplified,
        &pool,
    )?;
    training.exclude(&pool, &mut allowed)?;
    quality::write_selection(output, &readings, pool, allowed, "utterance", "MASSIVE")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_ids_determine_order_across_partitions() -> Result<()> {
        // The digest of "3" sorts before that of "2".
        let one = r#"{"id":"3","locale":"zh-CN","utt":"请 帮 我 打 开 灯 。","partition":"train"}"#;
        let two = r#"{"id":"2","locale":"zh-CN","utt":"明天 天气 怎么样 ？！","partition":"test"}"#;
        let rows = candidates(&format!("{two}\n{one}"), 2)?;
        assert_eq!(rows, candidates(&format!("{one}\n{two}"), 2)?);
        assert_eq!(rows[0], ("3".into(), "请帮我打开灯".into()));
        assert_eq!(rows[1], ("2".into(), "明天天气怎么样".into()));
        assert!(candidates(&format!("{one}\n{one}"), 2).is_err());
        assert!(candidates(&one.replace("zh-CN", "zh-TW"), 1).is_err());
        assert!(candidates(one, 2).is_err());
        Ok(())
    }

    #[test]
    fn never_erase_internal_punctuation_or_other_input_to_make_an_example() -> Result<()> {
        for utt in [
            "请播放 my 音乐",
            "请早上 8 点起床",
            "打开灯，关闭门",
            "打开灯",
            "一二三四五六七八九十一二三四五六七八九十一",
        ] {
            let json = serde_json::json!({"id":"0", "locale":"zh-CN", "utt":utt});
            assert!(candidates(&json.to_string(), 1)?.is_empty());
        }
        Ok(())
    }

    #[test]
    fn stream_training_without_joining_messages_or_articles() -> Result<()> {
        let chat = r#"{"messages":[{"content":"今天请提前出门"},{"content":"明天记得"},{"content":"带钥匙"}]}"#;
        let news = r#"{"paragraphs":["这个长段落里面含有月底记得缴费这几个字"]}{"paragraphs":["星期三见"]}"#;
        let near = "今天请提前出发";
        let embedded = "月底记得缴费";
        let separate = "明天记得带钥匙";
        let mut allowed: HashSet<_> = [near, embedded, separate]
            .into_iter()
            .flat_map(quality::fingerprints)
            .collect();
        let probes = HashMap::from([("月底记得", vec![embedded])]);
        let mut filter = |line: &str| {
            screen(line, &probes, &mut allowed);
            Ok(())
        };
        assert_eq!(
            corpus::visit(chat.as_bytes(), Kind::Dialogue, &mut filter)?,
            1
        );
        assert_eq!(corpus::visit(news.as_bytes(), Kind::Article, filter)?, 2);
        let remains = |text| {
            quality::fingerprints(text)
                .iter()
                .all(|v| allowed.contains(v))
        };
        assert!(!remains(near));
        assert!(!remains(embedded));
        assert!(remains(separate));
        Ok(())
    }
}
