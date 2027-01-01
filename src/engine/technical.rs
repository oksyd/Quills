//! Keep technical spans byte-for-byte intact while converting surrounding Pinyin.
use super::{
    Snapshot,
    decoder::{Candidate, Decoder, Kind, last_two},
    pinyin::is_han,
    ranking::across_name,
};
use crate::config::Scheme;
use std::ops::Range;

fn named(code: &str, snap: &Snapshot, private: bool) -> bool {
    snap.config.developer
        && ((!private && snap.config.spellings.contains_key(code))
            || snap
                .resources
                .as_ref()
                .and_then(|r| r.developer.as_ref())
                .is_some_and(|d| d.codes.contains_key(code)))
}

// Find the longest name at a boundary. Short suffixes of ordinary Pinyin
// must not steal a number key. Explicit case and consonant clusters are
// strong enough evidence even when a name is short.
fn name(head: &str, tail: &str, snap: &Snapshot, private: bool) -> Option<Range<usize>> {
    let lower = head.to_ascii_lowercase();
    if snap.config.developer {
        for start in 0..head.len() {
            let code = &lower[start..];
            if (start == 0
                || code.len() >= 4
                || head.as_bytes()[start].is_ascii_uppercase()
                || (code.len() >= 3 && !code.contains(['a', 'e', 'i', 'o', 'u'])))
                && named(code, snap, private)
            {
                return Some(start..head.len());
            }
        }
    }
    let digit = tail.chars().next().filter(char::is_ascii_digit)?;
    // A digit can be inside an alias. Reserve it as soon as it is typed,
    // and include the rest of the name once it matches (k8s, x86).
    if snap.config.developer {
        let builtin = snap.resources.as_ref().and_then(|r| r.developer.as_ref());
        let custom = (!private).then_some(&snap.config.spellings);
        let matched = builtin
            .into_iter()
            .flat_map(|d| d.codes.keys())
            .chain(custom.into_iter().flat_map(|s| s.keys()))
            .filter_map(|code| {
                let (stem, rest) = code.split_once(digit)?;
                let before = lower.strip_suffix(stem)?;
                if stem.is_empty() || (stem.len() == 1 && (1..3).contains(&before.len())) {
                    return None;
                }
                let len = if tail[1..]
                    .get(..rest.len())
                    .is_some_and(|s| s.eq_ignore_ascii_case(rest))
                {
                    rest.len()
                } else {
                    0
                };
                Some(before.len()..head.len() + 1 + len)
            })
            .max_by_key(|r| r.len());
        if matched.is_some() {
            return matched;
        }
    }
    // A bare v signals a version, except in the Pinyin spellings nv and lv.
    let prefix = head.strip_suffix(['v', 'V'])?;
    (prefix.is_empty()
        || (snap.config.scheme == Scheme::Full
            && prefix.len() >= 3
            && prefix.bytes().all(|b| b.is_ascii_lowercase())
            && !head.ends_with("nv")
            && !head.ends_with("lv")))
    .then_some(prefix.len()..head.len())
}

pub(super) fn follows_name(raw: &str, mark: char, snap: &Snapshot, private: bool) -> bool {
    raw.bytes().any(|b| b.is_ascii_uppercase())
        || name(raw, mark.encode_utf8(&mut [0; 4]), snap, private).is_some()
}

pub(super) fn protocol_start(head: &str) -> Option<usize> {
    ["https", "http", "ftp", "ssh"]
        .into_iter()
        .find_map(|scheme| {
            let at = head.len().checked_sub(scheme.len())?;
            head[at..].eq_ignore_ascii_case(scheme).then_some(at)
        })
}

// Keep release tags and product variants with the version. Only a complete
// reading after this point can be converted.
fn after_version(tail: &str) -> &str {
    let mut rest = tail.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
    if let Some(next) = rest.strip_prefix('o')
        && !next.starts_with('u')
    {
        rest = next;
    }
    for tag in [
        "alpha", "beta", "rc", "preview", "nightly", "dev", "lts", "pro", "max", "ultra", "plus",
        "mini",
    ] {
        if let Some((prefix, next)) = rest.split_at_checked(tag.len())
            && prefix.eq_ignore_ascii_case(tag)
        {
            rest = next;
        }
    }
    rest
}

/// The two ranges eligible for conversion. The text between them and
/// anything after the second range stay literal, including punctuation.
fn conversion_ranges(
    raw: &str,
    snap: &Snapshot,
    private: bool,
) -> Option<(Range<usize>, Range<usize>)> {
    if !snap.config.technical {
        return None;
    }
    let mark = raw.find(|c: char| c.is_ascii_digit() || "/@\\:._+?=-#~".contains(c))?;
    let none = raw.len()..raw.len();
    if mark >= 128 || mark == 0 {
        return Some((0..0, none));
    }
    let (head, tail) = raw.split_at(mark);
    let version = tail.as_bytes()[0].is_ascii_digit();
    if version && raw.len() <= 128 && named(raw, snap, private) {
        return None;
    }
    // A mailbox may contain mixed case, dots, plus tags and numbers.
    if tail.contains('@') && !tail.starts_with("://") {
        return Some((0..0, none));
    }
    let upper = head.find(|c: char| c.is_ascii_uppercase());
    match tail.as_bytes()[0] {
        b':' => return Some((0..protocol_start(head).unwrap_or(0), none)),
        b'/' | b'\\' => return Some((0..upper.unwrap_or(mark), none)),
        _ => {}
    }
    let found = name(head, tail, snap, private);
    let start = found.as_ref().map(|r| r.start).or(upper).unwrap_or(0);
    let before = 0..start;
    if !version || matches!(head, "v" | "V") || (start == 0 && found.is_none()) {
        return Some((before, none));
    }
    let rest = after_version(&raw[found.map_or(mark, |r| r.end)..]);
    // A second version can follow a connector, as in a comparison or an
    // upgrade. Do not split arbitrary identifiers containing more digits.
    let code = if let Some(at) = rest.find(|c: char| c.is_ascii_digit()) {
        let (text, number) = rest.split_at(at);
        if let Some(product) = name(text, number, snap, private) {
            &text[..product.start]
        } else if text.ends_with("dao") {
            text
        } else {
            ""
        }
    } else {
        rest
    };
    let offset = raw.len() - rest.len();
    if (2..=128).contains(&code.len()) && code.bytes().all(|c| c.is_ascii_lowercase()) {
        Some((before, offset..offset + code.len()))
    } else {
        Some((before, none))
    }
}

/// Decode a prefix only once and reuse the incremental decoder for the
/// editable suffix. A long URL should cost no more to extend than a short one.
#[derive(Default)]
pub(super) struct Composer {
    decoder: Decoder,
    prefix: Option<(String, Vec<String>)>,
}

impl Composer {
    pub(super) fn reset(&mut self) {
        self.decoder.reset();
        self.prefix = None;
    }

    pub(super) fn decode(
        &mut self,
        raw: &str,
        context: &str,
        snap: &Snapshot,
        private: bool,
        now: u64,
    ) -> (Vec<Candidate>, bool) {
        let Some((before, after)) = conversion_ranges(raw, snap, private) else {
            if self.prefix.is_some() {
                self.reset();
            }
            return (self.decoder.decode(raw, context, snap, private, now), false);
        };

        let literal = &raw[before.end..after.start];
        let prefix = &raw[before];
        let suffix = &raw[after.clone()];
        let trailing = &raw[after.end..];
        // An abbreviation or typo in a path is weak evidence for conversion.
        let readings = |decoder: &mut Decoder, code: &str, preceding: Option<&str>| {
            let explicit = code.bytes().any(|b| b.is_ascii_uppercase());
            let mut candidates = decoder
                .decode(
                    code,
                    if preceding.is_some() { "" } else { context },
                    snap,
                    private,
                    now,
                )
                .into_iter()
                .filter(|c| {
                    c.end == code.len()
                        && c.kind == Kind::Exact
                        && (c.text.chars().all(is_han) || (explicit && c.text.contains(is_han)))
                })
                .take(9)
                .collect::<Vec<_>>();
            if snap.config.developer
                && let Some(lex) = snap.resources.as_ref().and_then(|r| r.developer.as_ref())
            {
                for c in &mut candidates {
                    if c.technical_terms(lex) > 0 {
                        c.score += 5.;
                    }
                    c.score += if let Some(previous) = preceding {
                        across_name(last_two(previous), &c.text, 0.)
                    } else {
                        across_name(last_two(&c.text), "", 0.)
                    };
                }
                candidates.sort_by(|a, b| b.score.total_cmp(&a.score));
            }
            candidates.into_iter().map(|c| c.text).collect::<Vec<_>>()
        };
        if self.prefix.as_ref().is_none_or(|(raw, _)| raw != prefix) {
            if self.prefix.is_some() {
                self.decoder.reset();
            }
            let left = readings(&mut self.decoder, prefix, None);
            self.decoder.reset();
            self.prefix = Some((prefix.into(), left));
        }
        let left = &self.prefix.as_ref().unwrap().1;
        // Relative paths can start with valid syllables (data, foo, bin).
        // Require a verb or preposition before interpreting a slash as a boundary.
        if !prefix.is_empty()
            && left.first().is_none_or(|candidate| {
                literal.starts_with(['/', '\\'])
                    && !candidate
                        .ends_with(|c| "在到从從于於是为為用看开開读讀入写寫改删刪".contains(c))
            })
        {
            return (vec![], true);
        }
        let first = left.first().map_or("", String::as_str);
        let mut right = if suffix.is_empty() {
            vec![]
        } else {
            readings(&mut self.decoder, suffix, Some(first))
        };
        let convert = right.first().is_some_and(|c| {
            c.chars().count() >= 2
                || (!trailing.is_empty()
                    && matches!(c.as_str(), "和" | "或" | "到" | "与" | "與" | "跟"))
                || (!left.is_empty()
                    && matches!(
                        c.as_str(),
                        "上" | "里" | "裡" | "中" | "的" | "下" | "后" | "後" | "前" | "版"
                    ))
        });
        if left.is_empty() && !convert {
            return (vec![], true);
        }
        // Vary one side at a time to keep both sets of alternatives reachable.
        let last = if convert {
            for text in &mut right {
                text.push_str(trailing);
            }
            &right[0]
        } else {
            &raw[after.start..]
        };
        let mut choices = vec![Candidate::mixed(first, literal, last, raw.len())];
        if convert {
            choices.extend(
                right
                    .iter()
                    .skip(1)
                    .map(|item| Candidate::mixed(first, literal, item, raw.len())),
            );
        }
        choices.extend(
            left.iter()
                .skip(1)
                .map(|item| Candidate::mixed(item, literal, last, raw.len())),
        );
        (choices, true)
    }
}
