//! Recover forms excluded by the initial-only beam without changing its
//! columns. An initial may occur on either side of either word boundary.
use super::{
    decoder::{Candidate, Kind},
    dictionary::{BOS, Entry, Lexicon, fourgram, gram, topic_key},
    learning::word_key,
    ranking::Ranker,
};
use crate::config::Scheme;

// Limit the cross product, not the individual initial buckets. In a
// spelling like "ditiecz" the full word leaves room for rarer suffixes.
const PAIR_BUDGET: usize = 160 * 160;
const SYLLABLE: usize = 6;

struct Part<'a> {
    entry: Entry<'a>,
    chars: [char; 2],
    omitted: usize,
    first_short: bool,
    last_short: bool,
    ambiguous: bool,
}

fn splits<'a>(lex: &'a Lexicon, raw: &'a str) -> impl Iterator<Item = (&'a str, &'a str)> {
    (raw.len().saturating_sub(SYLLABLE).max(1)..=SYLLABLE.min(raw.len() - 1))
        .map(|i| raw.split_at(i))
        .filter(|&(first, second)| {
            [first, second]
                .iter()
                .all(|s| s.len() == 1 || lex.syllables.contains(*s))
        })
}

fn parts<'a>(lex: &'a Lexicon, raw: &str, only_tail: bool) -> Vec<Part<'a>> {
    let mut out = vec![];
    let whole = lex.syllables.contains(raw);
    for (first, second) in splits(lex, raw) {
        if only_tail && first.len() > 1 && second.len() > 1 {
            continue;
        }
        let initial = [first.as_bytes()[0], second.as_bytes()[0]];
        let Some(ids) = lex.initials.get(std::str::from_utf8(&initial).unwrap()) else {
            continue;
        };
        // Filter by the typed syllable *before* limiting the number of
        // entries. A rare spelling of a common initial can be unambiguous.
        let skip = if only_tail { 200 } else { 0 };
        for &id in ids.iter().skip(skip) {
            let entry = lex.entry(id);
            let Some((a, b)) = entry.py.split_once(' ') else {
                continue;
            };
            if b.contains(' ')
                || (first.len() > 1 && first != a)
                || (second.len() > 1 && second != b)
            {
                continue;
            }
            let mut chars = entry.text.chars();
            if let (Some(x), Some(y), None) = (chars.next(), chars.next(), chars.next()) {
                out.push(Part {
                    entry,
                    chars: [x, y],
                    omitted: usize::from(first != a) + usize::from(second != b),
                    first_short: first != a,
                    last_short: second != b,
                    ambiguous: whole && raw.len() > 2,
                });
            }
        }
    }
    out
}

// An isolated abbreviation has no neighbouring word. Use the lexical
// class's chance of both starting and ending a clause as a weak prior.
pub(super) fn standalone(rank: &Ranker, word: &Candidate, best: f32) -> f32 {
    let Some((text, _)) = word.keys.first().and_then(|key| key.split_once('\t')) else {
        return 0.;
    };
    let mut chars = text.chars();
    let (Some(a), Some(b), None) = (chars.next(), chars.next(), chars.next()) else {
        return 0.;
    };
    let Some(tag) = char::from_u32(rank.model.count(gram(a, '\x01', b)) & 0xffff)
        .filter(|tag| ('\u{e003}'..='\u{f8ff}').contains(tag))
    else {
        return 0.;
    };
    let count = |a, b| rank.model.count(gram('\0', a, b)) as f32 + 1.;
    let mass = count('\0', tag);
    let edges = count('\u{e001}', tag) * count(tag, '\u{e002}');
    // Keep the established default for frequently typed two-key codes.
    let bonus = 0.45 * (edges / mass).ln().clamp(0., 8.);
    bonus.min((best - word.score).max(0.) * 0.9)
}

fn candidate(entries: &[Entry<'_>], rank: &Ranker, end: usize, score: f32) -> Candidate {
    let mut text = String::new();
    let mut keys = Vec::with_capacity(entries.len());
    for entry in entries {
        text.push_str(entry.shown(rank.config.traditional));
        keys.push(word_key(entry.text, entry.py).into());
    }
    Candidate {
        text,
        keys,
        score,
        kind: Kind::Abbreviated,
        end,
        topics: 0,
        composition_cost: 0.,
        fluency: None,
    }
}

// If a four-character phrase was too infrequent to enter the model, both
// overlapping triples can still support the join. Estimate its count from
// P(w | xy) P(z | xy) count(xy), discounting for the missing observation.
fn backoff(rank: &Ranker, [w, x, y, z]: [char; 4]) -> f32 {
    let left = rank.model.count(gram(w, x, y));
    if left == 0 {
        return 0.;
    }
    let right = rank.model.count(gram(x, y, z));
    if right == 0 {
        return 0.;
    }
    let pair = rank.model.count(gram('\0', x, y)).max(left).max(right);
    (left as f32 * right as f32 / pair as f32).sqrt().min(12.)
}

fn combine(
    left: &[Part<'_>],
    right: &[Part<'_>],
    rank: &Ranker,
    end: usize,
    candidates: &mut Vec<Candidate>,
) {
    if left.is_empty() || right.is_empty() {
        return;
    }
    let l_limit = PAIR_BUDGET / right.len().min(160);
    let r_limit = PAIR_BUDGET / left.len().min(160);
    const SUFFIX: u64 = (1 << 30) - 1;
    let right = &right[..right.len().min(r_limit)];
    let mut suffixes: Vec<_> = right
        .iter()
        .enumerate()
        .filter_map(|(j, r)| {
            let [y, z] = r.chars;
            Some((fourgram([BOS, BOS, y, z])? & SUFFIX, j))
        })
        .collect();
    suffixes.sort_unstable();
    let mut counts = vec![0; right.len()];
    for (i, l) in left.iter().take(l_limit).enumerate() {
        let [w, x] = l.chars;
        let Some(prefix) = fourgram([w, x, BOS, BOS]) else {
            continue;
        };
        rank.model
            .fourgram_counts(prefix & !SUFFIX, &suffixes, &mut counts);
        for (j, r) in right.iter().enumerate() {
            let omitted = l.omitted + r.omitted;
            if omitted == 0 {
                continue;
            }
            let [y, z] = r.chars;
            let mut count = counts[j] as f32;
            if count == 0. && i < 48 && j < 48 && fourgram([w, x, y, z]).is_some() {
                count = backoff(rank, [w, x, y, z]);
            }
            if count == 0. {
                continue;
            }
            let entries = [l.entry, r.entry];
            let [first, second] =
                entries.map(|e| topic_key(e.text).map_or(0, |k| rank.model.count(k)));
            let related = if first & second & 0x7fff != 0 { 5. } else { 0. };
            // Do not split a complete syllable (e.g. shui as s + hui)
            // merely to insert one spelled syllable among three initials.
            let split = f32::from(l.ambiguous) + f32::from(r.ambiguous);
            // Alternating between a single initial and a full syllable
            // three times is weak evidence against a one-key correction.
            let alternating = l.first_short == r.first_short
                && l.last_short == r.last_short
                && l.first_short != l.last_short;
            let interior = omitted == 3 && l.first_short && r.last_short;
            let penalty = 7. * split + 7. * f32::from(interior || alternating);
            let score = -17. + 2. * count.ln() - 3. * omitted as f32 + related - penalty;
            candidates.push(candidate(&entries, rank, end, score));
        }
    }
}

pub(super) fn extend(
    lex: &Lexicon,
    rank: &Ranker,
    raw: &str,
    direct: &[Candidate],
    candidates: &mut Vec<Candidate>,
) {
    if rank.config.scheme != Scheme::Full
        || !(3..=SYLLABLE * 3 + 1).contains(&raw.len())
        || !raw.bytes().all(|b| b.is_ascii_lowercase())
        || !rank.model.available()
    {
        return;
    }
    let original = candidates.len();
    if raw.len() <= SYLLABLE + 1 {
        for part in parts(lex, raw, true) {
            if part.omitted == 1 {
                let entry = part.entry;
                let key = word_key(entry.text, entry.py);
                let score = rank.lexical(entry.weight, &key, false) - 1.;
                candidates.push(candidate(&[entry], rank, raw.len(), score));
            }
        }
    }
    for i in raw.len().saturating_sub(2 * SYLLABLE).max(2)..=(raw.len() - 2).min(2 * SYLLABLE) {
        if splits(lex, &raw[i..]).next().is_none() {
            continue;
        }
        let left = parts(lex, &raw[..i], false);
        if !left.is_empty() {
            let right = parts(lex, &raw[i..], false);
            combine(&left, &right, rank, raw.len(), candidates);
        }
    }
    // A single key repair yielding a dictionary word is stronger evidence
    // than an accidental chain of initials. Shift only the rescued paths
    // together, preserving their relative frequencies. A very strong pair
    // can still beat a rare correction and the user's preferences apply last.
    if let Some(word) = direct.first().filter(|word| word.kind == Kind::Correction) {
        let added = &mut candidates[original..];
        let best = added
            .iter()
            .map(|c| c.score)
            .fold(f32::NEG_INFINITY, f32::max);
        let penalty = (best - word.score).clamp(0., 8.);
        for c in added {
            c.score -= penalty;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Config,
        engine::dictionary::{LanguageModel, MODEL, encode},
    };

    #[test]
    fn abbreviated_pairs_match_whole_syllables_on_both_sides() -> anyhow::Result<()> {
        let cfg = Config::default();
        let entries = [
            Entry {
                text: "新闻",
                py: "xin wen",
                traditional: "新聞",
                weight: 50,
            },
            Entry {
                text: "播放",
                py: "bo fang",
                traditional: "",
                weight: 30,
            },
        ];
        let lex = Lexicon::personal(&entries, &cfg)?;
        let key = fourgram(['新', '闻', '播', '放']).unwrap();
        let mut row = key.to_le_bytes().to_vec();
        row.extend(25_u32.to_le_bytes());
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("test.qlm");
        std::fs::write(&path, encode(MODEL, std::iter::once(row)))?;
        let model = LanguageModel::open(&path)?;
        let rank = Ranker {
            config: &cfg,
            model: &model,
            personal: None,
            now: 0,
        };
        for raw in ["xwbf", "xinwenbf", "xwbofang", "xwenbof", "xinwbofang"] {
            let mut list = vec![];
            extend(&lex, &rank, raw, &[], &mut list);
            assert_eq!(list.len(), 1, "{raw}");
            assert_eq!(list[0].text, "新闻播放");
            assert_eq!(list[0].kind, Kind::Abbreviated);
            assert_eq!(list[0].end, raw.len());
            assert_eq!(&*list[0].keys[0], "新闻\txin wen");
            assert_eq!(&*list[0].keys[1], "播放\tbo fang");
        }
        // Inject an independent repair score. Only newly recovered paths
        // may be discounted. A weak correction cannot erase a strong join.
        let raw = "xinwenbf";
        let mut list = vec![];
        extend(&lex, &rank, raw, &[], &mut list);
        let original = list[0].score;
        let mut repair = list[0].clone();
        repair.kind = Kind::Correction;
        repair.score -= 4.;
        extend(&lex, &rank, raw, std::slice::from_ref(&repair), &mut list);
        assert_eq!(list[0].score, original);
        assert!(list[1].score <= repair.score);
        repair.score -= 30.;
        extend(&lex, &rank, raw, std::slice::from_ref(&repair), &mut list);
        assert!(list[2].score > repair.score);

        for raw in ["xinwenbofang", "xiwbf", "xwboFang", "x'wbf", "xwbf1"] {
            let mut list = vec![];
            extend(&lex, &rank, raw, &[], &mut list);
            assert!(list.is_empty(), "{raw}");
        }
        Ok(())
    }

    #[test]
    fn long_initial_bucket_is_filtered_by_the_spelled_syllable_first() -> anyhow::Result<()> {
        let mut entries = vec![
            Entry {
                text: "感受",
                traditional: "",
                py: "gan shou",
                weight: 100,
            };
            200
        ];
        entries.push(Entry {
            text: "歌声",
            traditional: "歌聲",
            py: "ge sheng",
            weight: 1,
        });
        let lex = Lexicon::personal(&entries, &Config::default())?;
        for raw in ["ges", "gsheng"] {
            let tail = parts(&lex, raw, true);
            assert_eq!(tail.len(), 1);
            assert_eq!(tail[0].entry.text, "歌声");
            assert_eq!(tail[0].omitted, 1);
        }
        assert!(parts(&lex, "gsh", true).is_empty());
        Ok(())
    }
}
