//! Quality thresholds for the classes in one file. Never pool sources,
//! substitute one group for another, or compare rounded display values.
use super::{Hits, is_han};
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, fmt::Write};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Rule {
    Word,
    Sentence,
    TopFive,
    Literal,
}

const CLASSES: [(&str, Rule); 8] = [
    ("word", Rule::Word),
    ("sentence", Rule::Sentence),
    ("mixed", Rule::TopFive),
    ("typo", Rule::TopFive),
    ("literal", Rule::Literal),
    ("aishell", Rule::Sentence),
    ("query", Rule::Sentence),
    ("utterance", Rule::Sentence),
];

fn rule(name: &str) -> Result<Rule> {
    CLASSES
        .iter()
        .find_map(|&(class, rule)| (name == class).then_some(rule))
        .with_context(|| format!("unknown evaluation class {name}"))
}

pub(super) fn validate(class: &str, raw: &str, answers: &[&str], line: usize) -> Result<()> {
    let rule = rule(class)?;
    if rule == Rule::Literal {
        ensure!(
            answers == [raw],
            "line {line} requires an exact copy of the literal input"
        );
        return Ok(());
    }
    ensure!(
        answers.iter().all(|answer| answer.chars().all(is_han)),
        "line {line} requires Han-only references for {class}"
    );
    if rule == Rule::Sentence {
        ensure!(
            answers
                .iter()
                .all(|a| (6..=20).contains(&a.chars().count())),
            "each {class} reference on line {line} must contain 6 to 20 Han characters"
        );
        ensure!(
            raw.split('\'')
                .all(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_lowercase())),
            "line {line} requires full pinyin for {class}"
        );
    }
    Ok(())
}

fn check(class: &str, hits: Hits) -> Result<(bool, String)> {
    let rule = rule(class)?;
    let (minimum, top1, top5): (usize, u128, u128) = match rule {
        Rule::Word => (10_000, 95, 99),
        Rule::Sentence => (5_000, 80, 0),
        Rule::TopFive => (3_000, 0, 85),
        Rule::Literal => (1_000, 100, 0),
    };
    let n = hits.rows;
    let mut passed = n >= minimum;
    let mut details = format!(
        "rows={n} min-rows={minimum} missing-rows={}",
        minimum.saturating_sub(n)
    );
    for (metric, actual, percent) in [("top1", hits.first, top1), ("top5", hits.five, top5)] {
        if percent == 0 {
            continue;
        }
        // Round counts up for minimum hit rates and down for maximum CER.
        let required = (n as u128 * percent).div_ceil(100);
        let missing = required.saturating_sub(actual as u128);
        passed &= missing == 0;
        write!(
            details,
            " {metric}={actual}/{n} min-{metric}={required} missing-{metric}={missing}"
        )?;
    }
    if rule == Rule::Sentence {
        let allowed = hits.chars as u128 * 4 / 100;
        let excess = (hits.errors as u128).saturating_sub(allowed);
        passed &= excess == 0;
        write!(
            details,
            " errors={}/{} max-errors={allowed} excess-errors={excess}",
            hits.errors, hits.chars
        )?;
    }
    Ok((passed, details))
}

pub(super) fn require(totals: &BTreeMap<&str, Hits>) -> Result<()> {
    ensure!(!totals.is_empty(), "no samples to evaluate");
    let checked = totals.keys().copied().collect::<Vec<_>>().join(",");
    let unchecked = CLASSES
        .iter()
        .filter_map(|&(class, _)| (!totals.contains_key(class)).then_some(class))
        .collect::<Vec<_>>();
    println!(
        "targets scope=file-only checked={checked} unchecked={}",
        if unchecked.is_empty() {
            "none".into()
        } else {
            unchecked.join(",")
        }
    );
    let mut failed = Vec::new();
    for (&class, &hits) in totals {
        let (passed, details) = check(class, hits)?;
        println!("target {class} passed={passed} {details}");
        if !passed {
            failed.push(class);
        }
    }
    ensure!(
        failed.is_empty(),
        "quality targets were missed for {}",
        failed.join(",")
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn base_targets_and_reranking_are_mutually_exclusive() {
        let args = [
            "quills",
            "tools",
            "evaluate",
            "file.tsv",
            "--require-targets",
        ];
        assert!(crate::cli::Args::try_parse_from(args).is_ok());
        assert!(crate::cli::Args::try_parse_from(args.into_iter().chain(["--rerank"])).is_err());
    }

    #[test]
    fn word_limits_apply_to_both_ranks_without_display_rounding() -> Result<()> {
        let mut hits = Hits {
            rows: 10_000,
            first: 9_500,
            five: 9_900,
            chars: 20_000,
            ..Hits::default()
        };
        assert!(check("word", hits)?.0);
        hits.five -= 1;
        assert!(!check("word", hits)?.0);
        hits.rows = 10_019;
        hits.first = 9_518;
        hits.five = 9_919;
        assert!(hits.to_string().contains("top1=95.00%"));
        let (passed, details) = check("word", hits)?;
        assert!(!passed && details.contains("missing-top1=1"));
        hits.first += 1;
        assert!(check("word", hits)?.0);
        Ok(())
    }

    #[test]
    fn sentence_sources_are_independent_and_cer_uses_character_counts() -> Result<()> {
        let passing = Hits {
            rows: 5_000,
            first: 4_000,
            five: 4_500,
            chars: 30_000,
            errors: 1_200,
        };
        let mut extra_error = passing;
        extra_error.chars += 24;
        extra_error.errors += 1;
        assert!(extra_error.to_string().contains("CER=4.00%"));
        for class in ["sentence", "aishell", "query", "utterance"] {
            assert!(check(class, passing)?.0);
            let (passed, details) = check(class, extra_error)?;
            assert!(!passed && details.contains("excess-errors=1"));
            let mut short = passing;
            short.rows -= 1;
            assert!(!check(class, short)?.0);
            let mut missed = passing;
            missed.first -= 1;
            assert!(!check(class, missed)?.0);
        }
        let groups = BTreeMap::from([("sentence", extra_error), ("utterance", passing)]);
        let message = require(&groups).unwrap_err().to_string();
        assert!(message.contains("sentence") && !message.contains("utterance"));
        Ok(())
    }

    #[test]
    fn sample_sizes_and_literal_identity_are_mandatory() -> Result<()> {
        for (class, n, correct) in [
            ("word", 10_000, 9_900),
            ("mixed", 3_000, 2_550),
            ("typo", 3_000, 2_550),
            ("literal", 1_000, 1_000),
        ] {
            let mut hits = Hits {
                rows: n,
                first: correct,
                five: correct,
                ..Hits::default()
            };
            assert!(check(class, hits)?.0);
            hits.rows -= 1;
            hits.first = hits.rows;
            hits.five = hits.rows;
            assert!(!check(class, hits)?.0);
            hits.rows = n;
            hits.first = correct - 1;
            hits.five = correct - 1;
            assert!(!check(class, hits)?.0);
        }
        assert!(validate("literal", "aB", &["ab"], 1).is_err());
        assert!(validate("literal", "aB", &["aB", "ab"], 1).is_err());
        Ok(())
    }

    #[test]
    fn every_sentence_reference_must_be_six_to_twenty_han_characters() -> Result<()> {
        let valid = "我们明天出发";
        for class in ["sentence", "aishell", "query", "utterance"] {
            let raw = "womenmingtianchufa";
            validate(class, raw, &[valid, &"字".repeat(20)], 1)?;
            for invalid in ["字".repeat(5), "字".repeat(21), "不是汉字！啊".into()] {
                assert!(validate(class, raw, &[valid, &invalid], 2).is_err());
            }
            assert!(validate(class, valid, &[valid], 1).is_err());
        }
        assert!(validate("daily", "nihao", &["你好"], 1).is_err());
        assert!(require(&BTreeMap::new()).is_err());
        Ok(())
    }
}
