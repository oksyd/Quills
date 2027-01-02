//! Keep technical spans byte-for-byte intact while converting surrounding Pinyin.
use super::{
    Snapshot,
    decoder::{Candidate, Decoder, Kind, last_two},
    pinyin::is_han,
    ranking::across_name,
};
use crate::config::Scheme;
use std::ops::Range;

pub(super) fn clause_mark(c: char) -> Option<&'static str> {
    Some(match c {
        ',' => "，",
        '!' => "！",
        '?' => "？",
        ';' => "；",
        _ => return None,
    })
}

fn named(code: &str, snap: &Snapshot, private: bool) -> bool {
    snap.config.developer
        && ((!private && snap.config.spellings.contains_key(code))
            || snap
                .resources
                .as_ref()
                .and_then(|r| r.developer.as_ref())
                .is_some_and(|d| d.codes.contains_key(code)))
}

/// A digit can start the numeric part of an account before the @ is typed.
/// Give full readings and explicit phrases precedence over the heuristic.
pub(super) fn account_stem(raw: &str, first: Option<&Candidate>) -> bool {
    if raw.len() < 3
        || !raw.bytes().all(|b| b.is_ascii_lowercase())
        || first.is_some_and(|c| c.end == raw.len() && c.kind == Kind::Exact)
    {
        return false;
    }
    // No full Pinyin syllable starts with i, u or v. Other strong signals
    // are mailbox roles and letters decoded entirely as unrelated initials
    // with a standalone vowel. Short initialisms retain numeric selection.
    raw.starts_with(['i', 'u', 'v'])
        || matches!(
            raw,
            "account"
                | "admin"
                | "contact"
                | "demo"
                | "dev"
                | "guest"
                | "hello"
                | "help"
                | "login"
                | "mail"
                | "service"
                | "support"
                | "test"
        )
        || (raw.len() >= 4
            && raw.contains(['a', 'e', 'o'])
            && first.is_some_and(|c| c.kind == Kind::Abbreviated && c.keys.len() == raw.len()))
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
    // The caller reserves complete readings such as "mei nv" for selection.
    let prefix = head.strip_suffix(['v', 'V'])?;
    (prefix.is_empty()
        || (snap.config.scheme == Scheme::Full
            && prefix.len() >= 3
            && prefix.bytes().all(|b| b.is_ascii_lowercase())))
    .then_some(prefix.len()..head.len())
}

pub(super) fn follows_name(
    raw: &str,
    mark: char,
    snap: &Snapshot,
    private: bool,
    first: Option<&Candidate>,
) -> bool {
    if (raw.ends_with("nv") || raw.ends_with("lv"))
        && first.is_some_and(|c| c.kind == Kind::Exact && c.end == raw.len())
    {
        return false;
    }
    raw.bytes().any(|b| b.is_ascii_uppercase())
        || name(raw, mark.encode_utf8(&mut [0; 4]), snap, private).is_some()
}

// After a version, a tied reading from the developer lexicon is more likely
// than an unrelated homophone. Never replace a partial or pinned first pick.
pub(super) fn continue_clause(candidates: &mut [Candidate], len: usize, snap: &Snapshot) {
    let Some(lex) = snap
        .resources
        .as_ref()
        .and_then(|res| res.developer.as_ref())
    else {
        return;
    };
    let Some(first) = candidates.first() else {
        return;
    };
    if !snap.config.developer || first.end != len || first.kind != Kind::Exact {
        return;
    }
    if let Some(i) = candidates.iter().take(snap.config.page_size).position(|c| {
        if c.end != len || c.kind != Kind::Exact || c.score + 9. <= first.score {
            return false;
        }
        // A heteronym can split a term into single characters. Compare the
        // rendered pair in dictionary form even if its readings differ.
        c.technical_terms(lex) > 0
            || c.keys.windows(2).any(|pair| {
                let Some((a, _)) = pair[0].split_once('\t') else {
                    return false;
                };
                let Some((b, _)) = pair[1].split_once('\t') else {
                    return false;
                };
                a.chars().count() == 1
                    && b.chars().count() == 1
                    && lex.cues.contains(&format!("{a}{b}"))
            })
    }) {
        candidates[..=i].rotate_right(1);
    }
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
    if !version || (start == 0 && found.is_none()) {
        return Some((before, none));
    }
    let rest = after_version(&raw[found.map_or(mark, |r| r.end)..]);
    // A standalone version is still plain text until a complete reading
    // follows a separator. Keep comma-separated numbers and query values.
    let rest = match rest.strip_prefix(|c| clause_mark(c).is_some()) {
        Some(code) if snap.config.chinese_punctuation && start == 0 => code,
        _ if matches!(head, "v" | "V") => return Some((before, none)),
        _ => rest,
    };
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
    prefix: Option<(String, bool, Vec<String>)>,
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
        let enumeration = snap.config.chinese_punctuation
            && literal.starts_with('\\')
            && raw.len() <= 128
            && raw.bytes().all(|c| c.is_ascii_lowercase() || c == b'\\');
        let boundary = literal.chars().next_back().and_then(clause_mark);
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
                        && (!enumeration || c.keys.len() == 1)
                        // Avoid converting arbitrary comma-separated tokens
                        // that only happen to match isolated characters.
                        && (boundary.is_none() || preceding.is_none() || c.keys.iter().any(|key| {
                            key.split_once('\t').is_some_and(|(word, _)| word.chars().nth(1).is_some())
                        }))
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
                if preceding.is_some() && boundary.is_some() {
                    continue_clause(&mut candidates, code.len(), snap);
                }
            }
            candidates.into_iter().map(|c| c.text).collect::<Vec<_>>()
        };
        if self
            .prefix
            .as_ref()
            .is_none_or(|(raw, list, _)| raw != prefix || *list != enumeration)
        {
            if self.prefix.is_some() {
                self.decoder.reset();
            }
            let left = readings(&mut self.decoder, prefix, None);
            self.decoder.reset();
            self.prefix = Some((prefix.into(), enumeration, left));
        }
        let left = &self.prefix.as_ref().unwrap().2;
        // A bare backslash can also separate a Chinese enumeration. Require
        // complete multi-character readings on both sides and always offer
        // the spelling. A drive, extension, digit or directory prefix wins.
        if enumeration && let Some(first) = left.first().filter(|s| s.chars().count() >= 2) {
            let mut list = first.clone();
            for part in literal[1..].split('\\') {
                if part.len() < 2 {
                    return (vec![], true);
                }
                let options = readings(&mut self.decoder, part, Some(""));
                let Some(word) = options.first().filter(|s| s.chars().count() >= 2) else {
                    return (vec![], true);
                };
                list.push('、');
                list.push_str(word);
            }
            return (
                vec![
                    Candidate::mixed(&list, "", "", raw.len()),
                    Candidate::literal(raw, raw.len()),
                ],
                true,
            );
        }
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
        let localized;
        let literal = if convert
            && snap.config.chinese_punctuation
            && let Some(mark) = boundary
        {
            localized = format!("{}{mark}", &literal[..literal.len() - 1]);
            &localized
        } else {
            literal
        };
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
