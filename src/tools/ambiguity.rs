//! Audit the references alone. The input is the exact keystroke string,
//! including case, separators and spaces. No candidate data enters this audit.
use anyhow::{Result, ensure};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::Path,
};

#[derive(Default)]
struct Group<'a> {
    by_input: HashMap<&'a str, HashMap<&'a str, usize>>,
    rows: usize,
    multiple_answers: usize,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Ceiling {
    duplicate_rows: usize,
    conflicting_inputs: usize,
    over_five_inputs: usize,
    first: usize,
    five: usize,
}

impl Group<'_> {
    fn ceiling(&self) -> Option<Ceiling> {
        // Two rows with overlapping sets of accepted answers may both be
        // satisfied by one candidate. Never split those sets into extra rows.
        if self.multiple_answers != 0 {
            return None;
        }
        let mut limit = Ceiling::default();
        for answers in self.by_input.values() {
            limit.conflicting_inputs += usize::from(answers.len() > 1);
            limit.over_five_inputs += usize::from(answers.len() > 5);
            // Repeated identical rows count as repeated requests for the
            // same answer. Each distinct answer occupies only one slot.
            let mut counts: Vec<_> = answers.values().copied().collect();
            counts.sort_unstable_by(|a, b| b.cmp(a));
            limit.duplicate_rows += counts.iter().map(|&n| n - 1).sum::<usize>();
            limit.first += counts[0];
            limit.five += counts.iter().take(5).sum::<usize>();
        }
        Some(limit)
    }
}

fn groups(source: &str) -> Result<BTreeMap<&str, Group<'_>>> {
    let mut groups = BTreeMap::<&str, Group>::new();
    for (i, line) in source.lines().enumerate() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split('\t');
        let class = fields.next().unwrap_or_default();
        let raw = fields.next().unwrap_or_default();
        let answer = fields.next().unwrap_or_default();
        ensure!(
            !class.is_empty()
                && !raw.is_empty()
                && !answer.split('|').any(str::is_empty)
                && fields.next().is_none(),
            "invalid row {}",
            i + 1
        );
        let group = groups.entry(class).or_default();
        group.rows += 1;
        group.multiple_answers += usize::from(answer.contains('|'));
        let counts = group.by_input.entry(raw).or_default();
        *counts.entry(answer).or_default() += 1;
    }
    ensure!(!groups.is_empty(), "no evaluation rows");
    Ok(groups)
}

pub(super) fn run(input: &Path) -> Result<()> {
    let data = fs::read_to_string(input)?;
    for (class, group) in groups(&data)? {
        let n = group.rows;
        let inputs = group.by_input.len();
        let Some(limit) = group.ceiling() else {
            println!(
                "ambiguity {class} n={n} unique-inputs={inputs} multi-answer-rows={} \
                 fixed-top1-limit=unknown fixed-top5-limit=unknown",
                group.multiple_answers
            );
            continue;
        };
        println!(
            "ambiguity {class} n={n} unique-inputs={inputs} duplicate-rows={} \
             conflicting-inputs={} over-five-inputs={} \
             fixed-top1-limit={:.2}% top1-max-hits={} top1-min-misses={} \
             fixed-top5-limit={:.2}% top5-max-hits={} top5-min-misses={}",
            limit.duplicate_rows,
            limit.conflicting_inputs,
            limit.over_five_inputs,
            limit.first as f64 * 100.0 / n as f64,
            limit.first,
            n - limit.first,
            limit.five as f64 * 100.0 / n as f64,
            limit.five,
            n - limit.five
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_evaluator_when_examples_are_distinct() -> Result<()> {
        let mut source = String::new();
        let mut coverage = super::super::Coverage::default();
        for answer in ["天", "田", "提案", "甜", "填", "添"] {
            source.push_str(&format!("word\ttian\t{answer}\n"));
            assert!(coverage.add("tian", answer).is_some());
        }
        let audit = groups(&source)?["word"].ceiling().unwrap();
        assert_eq!(coverage.ceiling(1), Some(audit.first));
        assert_eq!(coverage.ceiling(5), Some(audit.five));
        Ok(())
    }

    #[test]
    fn repeated_rows_add_weight_without_taking_extra_slots() -> Result<()> {
        let source = "# fixture\n\nword\ttian\t甜\nword\ttian\t田\nword\ttian\t添\n\
                      word\ttian\t天\nword\ttian\t填\nword\ttian\t提案\nword\tti'an\t提案\n\
                      mixed\ttian\t天\nword\ttian\t田\nword\ttian\t提案\nword\ttian\t田\n";
        let classes = groups(source)?;
        assert_eq!(classes["word"].rows, 10);
        assert_eq!(
            classes["word"].ceiling(),
            Some(Ceiling {
                duplicate_rows: 3,
                conflicting_inputs: 1,
                over_five_inputs: 1,
                first: 4,
                five: 9,
            })
        );
        assert_eq!(classes["mixed"].ceiling().unwrap().first, 1);
        Ok(())
    }

    #[test]
    fn overlapping_answers_suppress_only_their_own_group() -> Result<()> {
        let classes = groups("a\ttian\t天|添\na\ttian\t添\nb\tX\t甲\nb\tx\t乙\n")?;
        assert_eq!(classes["a"].multiple_answers, 1);
        assert_eq!(classes["a"].ceiling(), None);
        assert_eq!(classes["b"].ceiling().unwrap().first, 2);
        Ok(())
    }

    #[test]
    fn malformed_rows_cannot_silently_change_the_denominator() {
        for source in [
            "# empty",
            "\tx\ta",
            "a\t\ta",
            "a\tx",
            "a\tx\ta|",
            "a\tx\ta\tb",
        ] {
            assert!(groups(source).is_err());
        }
    }
}
