use crate::config::{Config, Fuzzy, Scheme};

// The editable double-pinyin layout is defined for standard Mandarin.
// Rare dictionary-only spellings remain accessible in full pinyin.
pub const SYLLABLES: &str = "
a ai an ang ao e ei en eng er o ou
ba bai ban bang bao bei ben beng bi bian biao bie bin bing bo bu
pa pai pan pang pao pei pen peng pi pian piao pie pin ping po pou pu
ma mai man mang mao me mei men meng mi mian miao mie min ming miu mo mou mu
fa fan fang fei fen feng fo fou fu
da dai dan dang dao de dei den deng di dia dian diao die ding diu dong dou du duan dui dun duo
ta tai tan tang tao te teng ti tian tiao tie ting tong tou tu tuan tui tun tuo
na nai nan nang nao ne nei nen neng ni nian niang niao nie nin ning niu nong nou nu nuan nuo nv nve
la lai lan lang lao le lei leng li lia lian liang liao lie lin ling liu lo long lou lu luan lun luo lv lve
ga gai gan gang gao ge gei gen geng gong gou gu gua guai guan guang gui gun guo
ka kai kan kang kao ke ken keng kong kou ku kua kuai kuan kuang kui kun kuo
ha hai han hang hao he hei hen heng hong hou hu hua huai huan huang hui hun huo
ji jia jian jiang jiao jie jin jing jiong jiu ju juan jue jun
qi qia qian qiang qiao qie qin qing qiong qiu qu quan que qun
xi xia xian xiang xiao xie xin xing xiong xiu xu xuan xue xun
zha zhai zhan zhang zhao zhe zhei zhen zheng zhi zhong zhou zhu zhua zhuai zhuan zhuang zhui zhun zhuo
cha chai chan chang chao che chen cheng chi chong chou chu chua chuai chuan chuang chui chun chuo
sha shai shan shang shao she shei shen sheng shi shou shu shua shuai shuan shuang shui shun shuo
ran rang rao re ren reng ri rong rou ru rua ruan rui run ruo
za zai zan zang zao ze zei zen zeng zi zong zou zu zuan zui zun zuo
ca cai can cang cao ce cen ceng ci cong cou cu cuan cui cun cuo
sa sai san sang sao se sen seng si song sou su suan sui sun suo
ya yan yang yao ye yi yin ying yo yong you yu yuan yue yun
wa wai wan wang wei wen weng wo wu";

pub fn is_han(c: char) -> bool {
    matches!(c,'\u{3400}'..='\u{9fff}'|'\u{20000}'..='\u{323af}')
}

pub fn normalize(py: &str) -> String {
    py.to_lowercase()
        .replace("u:", "v")
        .replace('ü', "v")
        .split(|c: char| c == '\'' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn valid_syllable(code: &str) -> bool {
    use std::{collections::HashSet, sync::LazyLock};
    static VALID: LazyLock<HashSet<&str>> =
        LazyLock::new(|| SYLLABLES.split_whitespace().collect());
    VALID.contains(code)
}

/// Fill missing syllable boundaries in user readings. A Han word supplies
/// the desired syllable count, so "tian" can mean "tian" for 天 and "ti an"
/// for 提案. Preserve explicitly separated or nonstandard readings as given.
pub fn reading(text: &str, py: &str) -> String {
    let code = normalize(py);
    let n = text.chars().filter(|&c| is_han(c)).count();
    if code.len() > 128
        || !code.is_ascii()
        || n >= u128::BITS as usize
        || n <= code.split(' ').count()
        || n > code.len()
    {
        return code;
    }
    // Bit k at position i means the suffix starting at byte i admits k
    // syllables. The bounded DP avoids backtracking on ambiguous long words.
    let edges = |start: usize| {
        let code = &code;
        (start + 1..=(start + 6).min(code.len()))
            .rev()
            .filter_map(move |end| {
                let syl = &code[start..end];
                let next = end + usize::from(code.as_bytes().get(end) == Some(&b' '));
                valid_syllable(syl).then_some((syl, next))
            })
    };
    let mut counts = [0u128; 129];
    counts[code.len()] = 1;
    for start in (0..code.len()).rev() {
        for (_, next) in edges(start) {
            counts[start] |= counts[next] << 1;
        }
    }
    if counts[0] & (1 << n) == 0 {
        return code;
    }
    let mut start = 0;
    let mut parts = Vec::with_capacity(n);
    for left in (0..n).rev() {
        let (syllable, next) = edges(start)
            .find(|(_, next)| counts[*next] & (1 << left) != 0)
            .expect("reachable syllable count");
        parts.push(syllable);
        start = next;
    }
    parts.join(" ")
}

pub fn double(syl: &str, cfg: &Config) -> String {
    if cfg.scheme == Scheme::Full {
        return syl.into();
    }
    if cfg.scheme == Scheme::Custom
        && let Some(key) = cfg.keymap.get(syl)
    {
        return key.clone();
    }
    let ms = cfg.scheme == Scheme::Microsoft;
    let xh = matches!(cfg.scheme, Scheme::Xiaohe | Scheme::Custom);
    let Some(first) = syl.chars().next() else {
        return String::new();
    };
    let (initial, rime) = match syl {
        s if s.starts_with("zh") => ('v', &s[2..]),
        s if s.starts_with("ch") => ('i', &s[2..]),
        s if s.starts_with("sh") => ('u', &s[2..]),
        _ if matches!(first, 'a' | 'e' | 'o') => {
            if !ms && syl.len() == 2 {
                return syl.into();
            }
            (if ms { 'o' } else { first }, syl)
        }
        _ => (first, &syl[first.len_utf8()..]),
    };
    let key = match rime {
        "iu" => 'q',
        "ei" if xh => 'w',
        "ia" | "ua" if xh => 'x',
        "ia" | "ua" => 'w',
        "uan" => 'r',
        "ue" | "ve" => 't',
        "un" => 'y',
        "uo" => 'o',
        "ie" if xh => 'p',
        "ie" => 'x',
        "ai" if xh => 'd',
        "ai" => 'l',
        "en" => 'f',
        "eng" => 'g',
        "ang" => 'h',
        "an" => 'j',
        "ing" if ms => ';',
        "ing" if xh => 'k',
        "ing" => 'y',
        "uai" if xh => 'k',
        "uai" => 'y',
        "iang" | "uang" if xh => 'l',
        "iang" | "uang" => 'd',
        "ou" if xh => 'z',
        "ou" => 'b',
        "ao" if xh => 'c',
        "ao" => 'k',
        "ong" | "iong" => 's',
        "ui" => 'v',
        "in" if xh => 'b',
        "in" => 'n',
        "iao" if xh => 'n',
        "iao" => 'c',
        "ian" => 'm',
        "ei" => 'z',
        "er" => 'r',
        "v" if ms => 'y',
        _ => rime.chars().next().unwrap_or(first),
    };
    let key = if !xh && rime == "un" { 'p' } else { key };
    format!("{initial}{key}")
}

/// Generate only enabled fuzzy variants. A boundary is never moved or removed.
pub fn fuzzy_variants(s: &str, f: &Fuzzy) -> Vec<String> {
    let mut out = Vec::new();
    for (active, short, long) in [
        (f.z_zh, "z", "zh"),
        (f.c_ch, "c", "ch"),
        (f.s_sh, "s", "sh"),
        (f.n_l, "n", "l"),
        (f.an_ang, "an", "ang"),
        (f.en_eng, "en", "eng"),
        (f.in_ing, "in", "ing"),
    ] {
        if !active {
            continue;
        }
        for (i, _) in s.match_indices(short) {
            let mut v = s.to_owned();
            if s[i..].starts_with(long) {
                v.replace_range(i..i + long.len(), short);
            } else {
                v.replace_range(i..i + short.len(), long);
            }
            out.push(v);
        }
        if short == "n" {
            for (i, _) in s.match_indices('l') {
                let mut v = s.to_owned();
                v.replace_range(i..i + 1, "n");
                out.push(v);
            }
        }
    }
    out
}

/// Inserting or dropping h after a sibilant, or g after n, may leave
/// another legal spelling. Only consider them as one-key corrections.
pub(super) fn close_spelling(a: &str, b: &str) -> bool {
    if a.len().abs_diff(b.len()) != 1 {
        return false;
    }
    let (short, long) = if a.len() < b.len() { (a, b) } else { (b, a) };
    let i = short
        .bytes()
        .zip(long.bytes())
        .take_while(|(x, y)| x == y)
        .count();
    if i == 0 || long.as_bytes()[i + 1..] != short.as_bytes()[i..] {
        return false;
    }
    match &long.as_bytes()[i - 1..=i] {
        b"zh" | b"ch" | b"sh" => true,
        b"ng" if i > 1 => matches!(long.as_bytes()[i - 2], b'a' | b'e' | b'i' | b'o'),
        _ => false,
    }
}

/// Enumerate distinct one-edit spellings and their penalties. The caller can
/// pass just the suffix after an exact path. Never edit an explicit boundary.
pub fn corrections(s: &str, visit: impl FnMut(&str, f32)) {
    if s.len() >= 4 {
        edits(s, visit);
    }
}

pub(super) fn edits(s: &str, mut visit: impl FnMut(&str, f32)) {
    const REPEAT: f32 = 5.;
    const EDIT: f32 = 15.;
    const WIDE: f32 = 20.;

    // Allow a 24-key word with one extra keystroke.
    if !(2..=25).contains(&s.len()) || !s.bytes().all(|c| c.is_ascii_lowercase()) {
        return;
    }
    let mut v = String::with_capacity(s.len() + 1);
    v.push_str(s);
    for i in 0..=s.len() {
        let previous = s[..i].bytes().next_back();
        // Inserting the same letter anywhere in a run produces one spelling.
        for c in b'a'..=b'z' {
            if previous == Some(c) {
                continue;
            }
            v.insert(i, c as char);
            visit(&v, EDIT);
            v.remove(i);
        }
        if i == s.len() {
            break;
        }
        let ch = v.remove(i);
        let next = s.as_bytes().get(i + 1).copied();
        if previous != Some(ch as u8) {
            visit(&v, if next == Some(ch as u8) { REPEAT } else { EDIT });
        }
        // QWERTY neighbours, then same-row misses two keys away. Keep
        // wider substitutions out of the shortest accepted inputs.
        let (neighbors, wider) = match ch {
            'q' => ("wa", "e"),
            'w' => ("qeas", "r"),
            'e' => ("wrsd", "qt"),
            'r' => ("etdf", "wy"),
            't' => ("ryfg", "eu"),
            'y' => ("tugh", "ri"),
            'u' => ("yihj", "to"),
            'i' => ("uojk", "yp"),
            'o' => ("ipkl", "u"),
            'p' => ("ol", "i"),
            'a' => ("qwsz", "d"),
            's' => ("weadzx", "f"),
            'd' => ("ersfxc", "ag"),
            'f' => ("rtdgcv", "sh"),
            'g' => ("tyfhvb", "dj"),
            'h' => ("yugjbn", "fk"),
            'j' => ("uihknm", "gl"),
            'k' => ("iojlm", "h"),
            'l' => ("opk", "j"),
            'z' => ("asx", "c"),
            'x' => ("zcsd", "v"),
            'c' => ("xvdf", "zb"),
            'v' => ("cbfg", "xn"),
            'b' => ("vngh", "cm"),
            'n' => ("bmhj", "v"),
            'm' => ("njk", "b"),
            _ => unreachable!(),
        };
        let wider = if s.len() >= 5 { wider } else { "" };
        for (keys, cost) in [(neighbors, EDIT), (wider, WIDE)] {
            for other in keys.chars() {
                v.insert(i, other);
                visit(&v, cost);
                v.remove(i);
            }
        }
        if next.is_some_and(|c| c != ch as u8) {
            v.insert(i + 1, ch);
            visit(&v, EDIT);
            v.remove(i + 1);
        }
        v.insert(i, ch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn edits(input: &str) -> HashMap<String, f32> {
        let mut result = HashMap::new();
        corrections(input, |code, cost| {
            assert_ne!(code, input);
            assert!(result.insert(code.to_owned(), cost).is_none(), "{code}");
        });
        result
    }

    #[test]
    fn similar_syllables_still_require_a_single_matching_edit() {
        for (a, b) in [
            ("mingtian", "mintian"),
            ("kaishi", "kaisi"),
            ("baocun", "baochun"),
        ] {
            assert!(close_spelling(a, b) && close_spelling(b, a));
        }
        for (a, b) in [
            ("women", "wmen"),
            ("ning", "nan"),
            ("ng", "n"),
            ("gang", "gang"),
        ] {
            assert!(!close_spelling(a, b));
        }
    }

    #[test]
    fn one_edit_covers_insertions_deletions_and_swaps_once() {
        for raw in ["tian", "miiing", "tiianqi", "xinjiapogang"] {
            let got = edits(raw);
            for i in 0..=raw.len() {
                for ch in 'a'..='z' {
                    let mut expected = raw.to_owned();
                    expected.insert(i, ch);
                    assert_eq!(got[&expected], 15.);
                }
                if i == raw.len() {
                    break;
                }
                let mut expected = raw.to_owned();
                let removed = expected.remove(i);
                let repeat = expected[..i].ends_with(removed) || expected[i..].starts_with(removed);
                assert_eq!(got[&expected], if repeat { 5. } else { 15. });
                if i < expected.len() && !expected[i..].starts_with(removed) {
                    expected.insert(i + 1, removed);
                    assert_eq!(got[&expected], 15.);
                }
            }
        }
    }

    #[test]
    fn keyboard_edits_follow_staggered_rows_in_both_directions() {
        let rows = ["qwertyuiop", "asdfghjkl", "zxcvbnm"];
        for (r, row) in rows.iter().enumerate() {
            for (i, key) in row.chars().enumerate() {
                let got = edits(&format!("ming{key}"));
                for (s, other_row) in rows.iter().enumerate() {
                    for (j, other) in other_row.chars().enumerate() {
                        let cost = match (r.abs_diff(s), (2 * i + r).abs_diff(2 * j + s)) {
                            (0, 2) | (1, 1) => Some(15.),
                            (0, 4) => Some(20.),
                            _ => None,
                        };
                        assert_eq!(got.get(&format!("ming{other}")).copied(), cost);
                    }
                }
            }
        }
    }

    #[test]
    fn corrections_respect_short_codes_boundaries_and_case() {
        for input in ["", "nh", "hao", "ti'an", "niHao", "k8ss", "lüse", "a.b.c"] {
            assert!(edits(input).is_empty());
        }
        assert!(!edits("tian").contains_key("tiav"));
        assert!(edits(&"a".repeat(25)).contains_key(&"a".repeat(24)));
        assert!(edits(&"a".repeat(26)).is_empty());
    }

    #[test]
    fn manual_readings_preserve_boundaries_and_disambiguate_by_word_length() {
        assert_eq!(reading("银翎", "YINLING"), "yin ling");
        assert_eq!(reading("提案", "tian"), "ti an");
        assert_eq!(reading("天", "tian"), "tian");
        assert_eq!(reading("提案", "ti'an"), "ti an");
        assert_eq!(reading("提案人", "ti'anren"), "ti an ren");
        assert_eq!(reading("热奶", "re'nai"), "re nai");
        assert_eq!(reading("绿灯", "LÜDENG"), "lv deng");
        assert_eq!(reading("超长", &"a".repeat(129)), "a".repeat(129));
    }
    #[test]
    fn schemes() {
        for (scheme, hao, jing, an) in [
            (Scheme::Xiaohe, "hc", "jk", "an"),
            (Scheme::Ziranma, "hk", "jy", "an"),
            (Scheme::Microsoft, "hk", "j;", "oj"),
        ] {
            let c = Config {
                scheme,
                ..Default::default()
            };
            assert_eq!(double("ni", &c), "ni");
            assert_eq!(double("hao", &c), hao);
            assert_eq!(double("jing", &c), jing);
            assert_eq!(double("an", &c), an);
        }
    }
}
