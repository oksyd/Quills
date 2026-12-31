//! Display language for the current process, independent of the input mode.
use std::sync::{
    LazyLock,
    atomic::{AtomicBool, Ordering},
};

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
    #[cfg(test)]
    if let Some(english) = OVERRIDE.get() {
        return english;
    }
    ENGLISH.load(Ordering::Relaxed)
}

#[cfg(test)]
thread_local! {
    static OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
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
