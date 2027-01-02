//! Search names and aliases in both languages, independent of the display
//! language. The index never includes user words, app names or credentials.
use super::{Page, SearchHit, SettingsWindow, State};
use slint::{ComponentHandle, ModelRc, VecModel};

struct Entry {
    page: Page,
    target: &'static str,
    titles: [&'static str; 2],
    aliases: [&'static str; 2],
}

macro_rules! entry {
    ($page:ident, $key:literal, $title:tt, $aliases:tt $(,)?) => {
        Entry {
            page: Page::$page,
            target: $key,
            titles: [$title, zh!($title)],
            aliases: [$aliases, zh!($aliases)],
        }
    };
}

const INDEX: &[Entry] = &[
    entry!(
        General,
        "mode",
        "Initial mode",
        "english chinese default start"
    ),
    entry!(
        General,
        "script",
        "Output script",
        "simplified traditional conversion"
    ),
    entry!(
        General,
        "conversion",
        "Pinyin conversion",
        "on off enable engine"
    ),
    entry!(
        General,
        "appearance",
        "Appearance",
        "dark light system theme color"
    ),
    entry!(
        General,
        "language",
        "Display language",
        "english chinese locale interface"
    ),
    entry!(
        Input,
        "scheme",
        "Pinyin scheme",
        "full double quanpin shuangpin xiaohe microsoft ziranma custom keys"
    ),
    entry!(
        Input,
        "punctuation",
        "Punctuation",
        "english chinese comma period marks"
    ),
    entry!(Input, "width", "Character width", "full half width"),
    entry!(Input, "count", "Candidates per page", "count size number"),
    entry!(
        Input,
        "layout",
        "Layout",
        "candidate horizontal vertical row column"
    ),
    entry!(
        Input,
        "paging",
        "Extra paging keys",
        "page up down pageup pagedown pgup pgdn brackets minus equals -= [] ,."
    ),
    entry!(
        Input,
        "quick",
        "Quick selection",
        "candidates second third semicolon apostrophe"
    ),
    entry!(
        Input,
        "style",
        "Quills candidate style",
        "gnome shell extension silver theme top bar indicator quill"
    ),
    entry!(
        Input,
        "correction",
        "Correct typing mistakes",
        "correction typo spelling"
    ),
    entry!(
        Input,
        "completion",
        "Suggest completions",
        "autocomplete predictions"
    ),
    entry!(
        Input,
        "technical",
        "Recognize web addresses and paths",
        "url email version technical code"
    ),
    entry!(
        Input,
        "annotations",
        "Show annotations",
        "candidates hints correction reading"
    ),
    entry!(
        Input,
        "ranking",
        "Smart ranking · Experimental",
        "neural model rerank"
    ),
    entry!(Input, "fuzzy", "Fuzzy Pinyin", "zh ch sh ang eng ing"),
    entry!(
        Input,
        "shortcuts",
        "Shortcuts",
        "hotkey shift switch key binding page up down plain text enter"
    ),
    entry!(
        Apps,
        "remember",
        "Remember mode per application",
        "apps per app mode"
    ),
    entry!(
        Apps,
        "coding",
        "English for coding",
        "developer programmer code"
    ),
    entry!(
        Apps,
        "rules",
        "Application rules",
        "apps preferences exceptions learning bypass"
    ),
    entry!(
        Dictionaries,
        "words",
        "My words",
        "dictionary hidden user personal ranking pin"
    ),
    entry!(
        Dictionaries,
        "phrases",
        "Phrases",
        "shortcuts triggers move order"
    ),
    entry!(
        Dictionaries,
        "extensions",
        "Extensions",
        "dictionary domains spelling developer"
    ),
    entry!(
        Dictionaries,
        "transfer",
        "Import & export",
        "dictionary rime undo tsv jsonl transfer"
    ),
    entry!(
        Privacy,
        "privacy",
        "Private mode",
        "privacy incognito history"
    ),
    entry!(
        Privacy,
        "learning",
        "Learn frequently used words",
        "learning frequency personalization"
    ),
    entry!(
        Privacy,
        "context",
        "Use preceding text for suggestions",
        "context surrounding"
    ),
    entry!(
        Privacy,
        "local",
        "Local data",
        "backup restore clear delete log"
    ),
    entry!(
        Privacy,
        "sync",
        "Sync across devices",
        "webdav server password conflicts"
    ),
    entry!(
        About,
        "updates",
        "Check for updates",
        "version release install download"
    ),
    entry!(About, "auto", "Automatic updates", "auto download github"),
    entry!(About, "proxy", "HTTP proxy", "updates network"),
    entry!(About, "source", "Input source", "ibus keyboard setup"),
    entry!(
        About,
        "diagnostics",
        "Diagnostics",
        "doctor report troubleshooting errors"
    ),
    entry!(
        About,
        "credits",
        "Data sources and licenses",
        "attribution credits copyright"
    ),
];

fn matches(query: &str, english: bool, full_pinyin: bool) -> Vec<SearchHit> {
    // A user can type an English key name next to Chinese without a space.
    let mut lower = String::with_capacity(query.len());
    for c in query.chars() {
        if lower.ends_with(|prev: char| prev.is_ascii() != c.is_ascii()) {
            lower.push(' ');
        }
        lower.push(c.to_ascii_lowercase());
    }
    let terms: Vec<_> = lower.split_whitespace().collect();
    let mut hits = vec![];
    for item in INDEX {
        if !full_pinyin && matches!(item.target, "fuzzy" | "correction") {
            continue;
        }
        if terms.is_empty()
            && !matches!(
                item.target,
                "scheme" | "paging" | "shortcuts" | "words" | "proxy"
            )
        {
            continue;
        }
        let titles = item.titles.join(" ").to_lowercase();
        let aliases = item.aliases.join(" ");
        if terms
            .iter()
            .all(|term| titles.contains(term) || aliases.contains(term))
        {
            let rank = terms.iter().filter(|&&term| !titles.contains(term)).count();
            hits.push((
                rank,
                SearchHit {
                    page: item.page as i32,
                    target: item.target.into(),
                    title: item.titles[usize::from(!english)].into(),
                },
            ));
        }
    }
    hits.sort_by_key(|(rank, _)| *rank);
    hits.into_iter().map(|(_, hit)| hit).collect()
}

pub(super) fn install(window: &SettingsWindow) {
    let state = window.global::<State>();
    state.on_find_settings(|query, english, full| {
        ModelRc::new(VecModel::from(matches(&query, english, full)))
    });
    let weak = window.as_weak();
    state.on_reveal(move |y| {
        if let Some(window) = weak.upgrade() {
            window.invoke_reveal_setting(y);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_is_bilingual_and_respects_scheme_availability() {
        for (query, target) in [
            ("  HTTP   代理 ", "proxy"),
            ("HTTP代理", "proxy"),
            ("默认输入模式", "mode"),
            ("Shift切换", "shortcuts"),
            ("PageUp", "paging"),
            ("[]", "paging"),
            ("shuangpin", "scheme"),
            ("深色", "appearance"),
            ("顶栏", "style"),
            ("top bar", "style"),
            ("SHIFT", "shortcuts"),
            ("快捷短语", "phrases"),
            ("extra paging", "paging"),
            ("WebDAV", "sync"),
            ("分号", "quick"),
            ("智能排序", "ranking"),
        ] {
            for english in [true, false] {
                assert_eq!(matches(query, english, true)[0].target, target, "{query}");
            }
        }
        assert!(matches("模糊音", true, false).is_empty());
        assert!(matches("not-a-setting", true, true).is_empty());
        for (index, item) in INDEX.iter().enumerate() {
            assert!(!INDEX[..index].iter().any(|x| x.target == item.target));
            for title in item.titles {
                assert_eq!(
                    matches(title, false, true)[0].target,
                    item.target,
                    "{title}"
                );
            }
        }
    }
}
