//! Display language for the current process, independent of the input mode.
use std::sync::{
    LazyLock,
    atomic::{AtomicBool, Ordering},
};
use unicode_segmentation::UnicodeSegmentation;

static ENGLISH: LazyLock<AtomicBool> = LazyLock::new(|| AtomicBool::new(system_language() == "en"));

pub fn system_language() -> &'static str {
    static LANGUAGE: LazyLock<&str> = LazyLock::new(|| {
        // Use the primary desktop language, including the first choice in LANGUAGE.
        let locale = ["LC_ALL", "LC_MESSAGES", "LANGUAGE", "LANG"]
            .into_iter()
            .filter_map(|key| std::env::var(key).ok())
            .find(|value| !value.is_empty())
            .unwrap_or_default();
        let primary = locale
            .split(['_', '-', '.', '@', ':'])
            .next()
            .unwrap_or_default();
        if primary.eq_ignore_ascii_case("zh") {
            "zh"
        } else {
            "en"
        }
    });
    *LANGUAGE
}

pub fn set_english(english: bool) {
    ENGLISH.store(english, Ordering::Relaxed);
}

pub fn is_english() -> bool {
    if let Some(english) = OVERRIDE.get() {
        return english;
    }
    ENGLISH.load(Ordering::Relaxed)
}

/// One-line labels are display-only. Preserve the user's original text for insertion.
pub fn inline_text(text: &str) -> String {
    if text.contains(['\r', '\n', '\u{2028}', '\u{2029}']) {
        text.replace("\r\n", "\n")
            .replace(['\r', '\n', '\u{2028}', '\u{2029}'], " ↵ ")
    } else {
        text.to_owned()
    }
}

pub fn excerpt(text: &str, limit: usize) -> String {
    let Some((end, _)) = text.grapheme_indices(true).nth(limit) else {
        return inline_text(text);
    };
    let mut label = inline_text(&text[..end]);
    label.push('…');
    label
}

#[test]
fn excerpts_preserve_graphemes_and_mark_omissions() {
    assert_eq!(excerpt("e\u{301}👩‍💻字", 2), "e\u{301}👩‍💻…");
    assert_eq!(excerpt("a\r\nb", 3), "a ↵ b");
    assert_eq!(excerpt("a\u{2028}b\u{2029}c", 4), "a ↵ b ↵ …");
}

thread_local! {
    static OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

// Scope a synchronous operation to its caller's language. A failed settings
// write must not switch the language of the rest of the running service.
pub fn with_english<T>(english: bool, f: impl FnOnce() -> T) -> T {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            OVERRIDE.set(self.0);
        }
    }
    let _reset = Reset(OVERRIDE.replace(Some(english)));
    f()
}

include!(concat!(env!("OUT_DIR"), "/zh.rs"));

macro_rules! tr {
    ($message:tt $(,)?) => {
        if $crate::i18n::is_english() {
            $message
        } else {
            zh!($message)
        }
    };
}

macro_rules! tf {
    ($message:tt, $($args:tt)*) => {
        if $crate::i18n::is_english() {
            format!($message, $($args)*)
        } else {
            format!(zh!($message), $($args)*)
        }
    };
}
