//! Explain missing full-pinyin references without changing the decoder's
//! search space. Only request a trace when the displayed list missed.
use crate::{
    config::Config,
    engine::{decoder::Decoder, dictionary::Lexicon, pinyin::is_han},
    paths::AppPaths,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

// Ordered by how far an exact spelling got through the pipeline.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Stage {
    Dictionary,
    Token,
    Prefix,
    FinalBeam,
    Display,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Route {
    stage: Stage,
    // Byte range in the reference of the first token lost at this stage.
    end: usize,
    start: usize,
}

type Column = (Vec<String>, Vec<(usize, String)>);

/// Each cell (input bytes, reference bytes) stores the best surviving
/// segmentation. Within one path the earliest filtering stage wins, even
/// when a later token would already have failed without any beam pruning.
/// Across paths prefer the one that got furthest through the pipeline.
fn locate(base: &Lexicon, raw: &str, answer: &str, trace: &[Column]) -> Route {
    let initial = Route {
        stage: Stage::Display,
        end: 0,
        start: 0,
    };
    // A standalone dictionary hit can bypass the per-token composition
    // limit. Seeing it at the final column is conclusive in either case.
    if trace
        .last()
        .is_some_and(|(kept, _)| kept.iter().any(|s| s == answer))
    {
        return initial;
    }
    let mut cells = vec![BTreeMap::<usize, Route>::new(); raw.len() + 1];
    cells[0].insert(0, initial);
    for (i, (kept, tokens)) in trace.iter().enumerate() {
        let end = i + 1;
        let (before, after) = cells.split_at_mut(end);
        for (start, states) in before
            .iter()
            .enumerate()
            .skip(end.saturating_sub(base.max_code))
        {
            if states.is_empty() {
                continue;
            }
            let Some(ids) = base.codes.get(&raw[start..end]) else {
                continue;
            };
            // Deliberately inspect the complete index, including entries
            // beyond both the lookup and pre-join limits.
            for &id in ids {
                let word = base.entry(id).text;
                for (&pos, &previous) in states {
                    if !answer[pos..].starts_with(word) {
                        continue;
                    }
                    let next = pos + word.len();
                    let stage = if !tokens.iter().any(|(s, t)| *s == start && t == word) {
                        Stage::Token
                    } else if kept.iter().any(|s| s == &answer[..next]) {
                        Stage::Display
                    } else if end == raw.len() {
                        Stage::FinalBeam
                    } else {
                        Stage::Prefix
                    };
                    let route = if stage < previous.stage {
                        Route {
                            stage,
                            end: next,
                            start: pos,
                        }
                    } else {
                        previous
                    };
                    let best = after[0].entry(next).or_insert(route);
                    *best = (*best).max(route);
                }
            }
        }
    }
    cells[raw.len()]
        .get(&answer.len())
        .copied()
        .unwrap_or(Route {
            stage: Stage::Dictionary,
            ..initial
        })
}

#[derive(Default)]
struct Counts {
    first: usize,
    page: usize,
    later: usize,
    missed: BTreeMap<Stage, usize>,
    tokens: BTreeMap<String, usize>,
    prefix_chars: BTreeMap<usize, usize>,
}

impl Counts {
    fn record(&mut self, answer: &str, route: Route) {
        *self.missed.entry(route.stage).or_default() += 1;
        match route.stage {
            Stage::Token => {
                let word = answer[route.start..route.end].to_owned();
                *self.tokens.entry(word).or_default() += 1;
            }
            Stage::Prefix => {
                let len = answer[..route.end].chars().count();
                *self.prefix_chars.entry(len).or_default() += 1;
            }
            _ => {}
        }
    }

    fn show(&self, class: &str) {
        let absent: usize = self.missed.values().sum();
        let n = self.first + self.page + self.later + absent;
        let count = |stage| self.missed.get(&stage).copied().unwrap_or_default();
        println!(
            "diagnose {class} n={n} first={} positions-2-5={} later={} absent={absent} \
             dictionary={} token={} prefix={} final-beam={} display={}",
            self.first,
            self.page,
            self.later,
            count(Stage::Dictionary),
            count(Stage::Token),
            count(Stage::Prefix),
            count(Stage::FinalBeam),
            count(Stage::Display),
        );
        // Each miss supplies at most one witness, even for ambiguous splits.
        if !self.tokens.is_empty() {
            let mut frequent: Vec<_> = self.tokens.iter().collect();
            frequent.sort_by_key(|&(_, n)| std::cmp::Reverse(*n));
            frequent.truncate(20);
            println!("token-cut {class} top={frequent:?}");
        }
        if !self.prefix_chars.is_empty() {
            println!("prefix-cut {class} chars={:?}", self.prefix_chars);
        }
    }
}

pub(super) fn run(paths: &AppPaths, input: &Path) -> Result<()> {
    let snap = super::engine(
        paths,
        Config {
            learning: false,
            rerank: false,
            ..Config::default()
        },
    )?;
    let resources = snap
        .resources
        .as_ref()
        .context("base dictionary is not loaded")?;
    let data = fs::read_to_string(input)?;
    let mut groups = BTreeMap::<&str, Counts>::new();
    let mut seen = BTreeSet::new();
    let mut skipped = 0;
    for (i, line) in data.lines().enumerate() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split('\t');
        let (Some(class), Some(raw), Some(answer), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            anyhow::bail!("invalid row {}", i + 1);
        };
        ensure!(
            !class.is_empty() && !raw.is_empty() && !answer.split('|').any(str::is_empty),
            "invalid row {}",
            i + 1
        );
        ensure!(
            seen.insert((class, raw, answer)),
            "duplicate input on line {}",
            i + 1
        );
        if matches!(class, "mixed" | "typo" | "literal" | "shorthand" | "slip")
            || raw.len() > 128
            || !raw.bytes().all(|c| c.is_ascii_lowercase())
            || !answer.chars().all(is_han)
        {
            skipped += 1;
            continue;
        }
        let group = groups.entry(class).or_default();
        let mut decoder = Decoder::default();
        let candidates = decoder.decode(raw, "", &snap, false, 0);
        // Count the actual positions, including slots occupied by partial
        // confirmations. A correct display via another route still counts.
        match candidates
            .iter()
            .position(|c| c.end == raw.len() && c.text == answer)
        {
            Some(0) => group.first += 1,
            Some(1..=4) => group.page += 1,
            Some(_) => group.later += 1,
            None => {
                let trace = decoder.search_trace(raw, &snap);
                ensure!(
                    trace.len() == raw.len(),
                    "incomplete trace on line {}",
                    i + 1
                );
                group.record(answer, locate(&resources.base, raw, answer, &trace));
            }
        }
    }
    ensure!(
        !groups.is_empty(),
        "no full-pinyin samples have a single Han-only reference"
    );
    for (class, group) in groups {
        group.show(class);
    }
    println!("diagnose skipped={skipped}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::dictionary::Entry;

    #[test]
    fn failures_follow_the_best_complete_segmentation() -> Result<()> {
        let entries =
            [("提", "ti"), ("案", "an"), ("提案", "ti an"), ("书", "shu")].map(|(text, py)| {
                Entry {
                    text,
                    py,
                    traditional: "",
                    weight: 1,
                }
            });
        let base = Lexicon::personal(&entries, &Config::default())?;
        let probe = |trace: &[Column]| locate(&base, "tianshu", "提案书", trace);
        let mut trace = vec![Column::default(); 7];
        trace[1].1.push((0, "提".into()));
        trace[3].1.push((2, "案".into()));
        // A later missing token still rules out all exact segmentations.
        assert_eq!(probe(&trace).stage, Stage::Token);
        trace[6].1.push((4, "书".into()));
        assert_eq!(probe(&trace).stage, Stage::Prefix);
        // A longer headword bypasses both lost intermediate prefixes.
        trace[3].1.push((0, "提案".into()));
        trace[3].0.push("提案".into());
        assert_eq!(probe(&trace).stage, Stage::FinalBeam);
        trace[6].0.push("提案书".into());
        assert_eq!(probe(&trace).stage, Stage::Display);
        trace[6].1.clear();
        assert_eq!(probe(&trace).stage, Stage::Display);
        assert_eq!(
            locate(&base, "tianshu", "提按书", &trace).stage,
            Stage::Dictionary
        );
        Ok(())
    }
}
