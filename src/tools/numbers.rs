//! Spoken forms for supplemental corpus counts only. Keep the original
//! spelling for input, evaluation and duplicate detection.
use std::borrow::Cow;

const DIGITS: [char; 10] = ['零', '一', '二', '三', '四', '五', '六', '七', '八', '九'];

fn spell(out: &mut String, digits: &[u8]) {
    for b in digits {
        out.push(DIGITS[(b - b'0') as usize]);
    }
}

fn cardinal(out: &mut String, digits: &[u8]) {
    const SMALL: [&str; 4] = ["", "十", "百", "千"];
    const LARGE: [&str; 4] = ["", "万", "亿", "万亿"];
    let mut first = true;
    let mut gap = false;
    for (power, group) in digits.rchunks(4).enumerate().rev() {
        if group.iter().all(|&b| b == b'0') {
            gap = true;
            continue;
        }
        // A missing group or missing leading places require exactly one
        // zero. Trailing zeros within a group are silent.
        for (i, &b) in group.iter().enumerate() {
            if b == b'0' {
                gap = true;
                continue;
            }
            if gap && !first {
                out.push('零');
            }
            let place = group.len() - i - 1;
            if !(first && place == 1 && b == b'1') {
                out.push(DIGITS[(b - b'0') as usize]);
            }
            out.push_str(SMALL[place]);
            first = false;
            gap = false;
        }
        out.push_str(LARGE[power]);
        gap = false;
    }
    if first {
        out.push('零');
    }
}

fn year(digits: &[u8], after: &str) -> bool {
    if digits.len() != 4 || !(digits.starts_with(b"19") || digits.starts_with(b"20")) {
        return false;
    }
    let after = after.trim_start();
    if after.starts_with(['年', '版', '届', '级']) {
        return true;
    }
    // The year marker may be shared by both ends of a range.
    after
        .strip_prefix(['至', '-', '—', '–', '~', '～'])
        .is_some_and(|s| {
            let s = s.trim_start();
            s.get(..4)
                .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
                && s[4..].trim_start().starts_with('年')
        })
}

fn atom(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"_./:@?&#=\\+-~%,".contains(&b)
}

fn digit_end(bytes: &[u8], mut at: usize) -> usize {
    while bytes.get(at).is_some_and(u8::is_ascii_digit) {
        at += 1;
    }
    at
}

pub(super) fn spoken(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    let mut out = String::new();
    let mut copied = 0;
    let mut cursor = 0;
    while let Some(offset) = bytes[cursor..].iter().position(u8::is_ascii_digit) {
        let mut at = cursor + offset;
        let mut start = at;
        while start > cursor && atom(bytes[start - 1]) {
            start -= 1;
        }
        cursor = at;
        while cursor < bytes.len() && atom(bytes[cursor]) {
            cursor += 1;
        }
        let token = &bytes[start..cursor];
        let before = input[..start].trim_end_matches([' ', '：', '（', '(']);
        // Reject the entire identifier so a path component, query value
        // or the final component of a dotted version cannot leak through.
        if token
            .iter()
            .any(|&b| b.is_ascii_alphabetic() || b"_/@?#&=\\".contains(&b))
            || token
                .windows(2)
                .filter(|w| w[0] == b'.' && w[1].is_ascii_digit())
                .nth(1)
                .is_some()
            || before.ends_with("版本")
            || before.ends_with("版本号")
        {
            continue;
        }
        let phone = ["电话", "手机", "热线", "拨打", "致电", "号码", "传真"]
            .iter()
            .any(|s| before.ends_with(s))
            || (token.starts_with(b"0") && token.contains(&b'-'))
            || (token.len() == 13 && token[0] == b'1' && token[3] == b'-' && token[8] == b'-');
        while at < cursor {
            if !bytes[at].is_ascii_digit() {
                at += 1;
                continue;
            }
            let mut end = digit_end(bytes, at);
            let mut whole = [0; 16];
            let mut len = end - at;
            if len > whole.len() {
                at = end;
                continue;
            }
            whole[..len].copy_from_slice(&bytes[at..end]);
            if len <= 3 {
                while len + 3 <= whole.len()
                    && bytes.get(end) == Some(&b',')
                    && digit_end(bytes, end + 1) == end + 4
                {
                    whole[len..len + 3].copy_from_slice(&bytes[end + 1..end + 4]);
                    len += 3;
                    end += 4;
                }
            }
            let digits = &whole[..len];
            let decimal =
                bytes.get(end) == Some(&b'.') && bytes.get(end + 1).is_some_and(u8::is_ascii_digit);
            let fraction = if decimal {
                let first = end + 1;
                end = digit_end(bytes, first);
                &bytes[first..end]
            } else {
                &[][..]
            };
            let percent = input[end..].strip_prefix(['%', '％']);
            if copied == 0 {
                out.reserve(input.len());
            }
            out.push_str(&input[copied..at]);
            if let Some(rest) = percent {
                out.push_str("百分之");
                end = input.len() - rest.len();
            }
            if phone
                || (len > 1 && digits[0] == b'0')
                || (!decimal
                    && percent.is_none()
                    && (year(digits, &input[end..])
                        || matches!(digits, [b'1', b'3'..=b'9', ..] if len == 11)))
            {
                spell(&mut out, digits);
            } else {
                cardinal(&mut out, digits);
            }
            if decimal {
                out.push('点');
                spell(&mut out, fraction);
            }
            copied = end;
            at = end;
        }
        cursor = cursor.max(copied);
    }
    if copied == 0 {
        return Cow::Borrowed(input);
    }
    out.push_str(&input[copied..]);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_groups_and_zeros() {
        for (raw, expected) in [
            ("第10位和第13位", "第十位和第十三位"),
            ("从0到110", "从零到一百一十"),
            ("1010个", "一千零一十个"),
            ("10,010人", "一万零一十人"),
            ("100000001", "一亿零一"),
            ("1000100010001元", "一万亿零一亿零一万零一元"),
            ("15.04亿元", "十五点零四亿元"),
            (
                "增长12.50%，下降0.3％",
                "增长百分之十二点五零，下降百分之零点三",
            ),
        ] {
            assert_eq!(spoken(raw), expected);
        }
    }

    #[test]
    fn context_distinguishes_years_phones_and_quantities() {
        for (raw, expected) in [
            ("1998至2001年", "一九九八至二零零一年"),
            ("2024年有2024人", "二零二四年有二千零二十四人"),
            ("电话：12345678", "电话：一二三四五六七八"),
            ("拨打65-12345678", "拨打六五-一二三四五六七八"),
            ("编号13000000000", "编号一三零零零零零零零零零"),
        ] {
            assert_eq!(spoken(raw), expected);
        }
    }

    #[test]
    fn preserves_technical_tokens_without_allocating() {
        for input in [
            "没有阿拉伯数字",
            "https://example.org/a/12?q=456#7",
            "OpenAI42 build_23 v2.3.1 203.0.113.8:8080",
            "版本号1.23，另有1.2.3",
        ] {
            assert!(matches!(spoken(input), Cow::Borrowed(s) if s == input));
        }
        assert_eq!(spoken("HTTP2占25%"), "HTTP2占百分之二十五");
    }
}
