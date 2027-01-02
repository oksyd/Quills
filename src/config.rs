use crate::paths::{self, AppPaths};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scheme {
    #[default]
    Full,
    Xiaohe,
    Ziranma,
    Microsoft,
    Custom,
}

impl Scheme {
    pub fn uses_semicolon(self) -> bool {
        matches!(self, Self::Microsoft | Self::Custom)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Xiaohe => "xiaohe",
            Self::Ziranma => "ziranma",
            Self::Microsoft => "microsoft",
            Self::Custom => "custom",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Chinese,
    English,
    Bypass,
}

// Match the identifier alphabet accepted by the IBus bridge.
pub(crate) fn valid_app_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 200
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppRule {
    pub mode: Option<Mode>,
    pub disable_learning: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Fuzzy {
    pub z_zh: bool,
    pub c_ch: bool,
    pub s_sh: bool,
    pub n_l: bool,
    pub an_ang: bool,
    pub en_eng: bool,
    pub in_ing: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SyncConfig {
    pub enabled: bool,
    pub url: String,
    pub preferences: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub enabled: bool,
    pub mode: Mode,
    pub language: String,
    pub dark: bool,
    /// Existing files with an explicit light/dark preference keep that choice.
    #[serde(default)]
    pub follow_system: bool,
    pub traditional: bool,
    pub chinese_punctuation: bool,
    pub full_width: bool,
    pub scheme: Scheme,
    /// Overrides, keyed by complete syllable. Unspecified keys inherit Xiaohe.
    pub keymap: BTreeMap<String, String>,
    pub fuzzy: Fuzzy,
    pub correction: bool,
    pub technical: bool,
    pub page_size: usize,
    /// Older profiles with custom page keys keep just those bindings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_keys: Option<PageKeys>,
    pub quick_select: bool,
    pub annotations: bool,
    pub completion: bool,
    pub rerank: bool,
    pub vertical: bool,
    #[serde(default)]
    pub follow_panel: bool,
    pub developer: bool,
    pub spellings: BTreeMap<String, String>,
    pub inactive_domains: Vec<String>,
    pub remember: bool,
    pub developer_preset: bool,
    pub apps: BTreeMap<String, AppRule>,
    pub learning: bool,
    pub privacy: bool,
    pub surrounding: bool,
    pub diagnostic_log: bool,
    pub shortcuts: BTreeMap<String, String>,
    pub sync: SyncConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: Mode::Chinese,
            language: crate::i18n::system_language().into(),
            dark: false,
            follow_system: true,
            traditional: false,
            chinese_punctuation: true,
            full_width: false,
            scheme: Scheme::Full,
            keymap: BTreeMap::new(),
            fuzzy: Fuzzy::default(),
            correction: true,
            technical: true,
            page_size: 5,
            page_keys: None,
            quick_select: false,
            annotations: false,
            completion: false,
            rerank: false,
            vertical: false,
            follow_panel: false,
            developer: true,
            spellings: BTreeMap::new(),
            inactive_domains: vec![],
            remember: false,
            developer_preset: false,
            apps: BTreeMap::new(),
            learning: true,
            privacy: false,
            surrounding: false,
            diagnostic_log: false,
            shortcuts: BTreeMap::from([("mode".into(), "Shift".into())]),
            sync: SyncConfig::default(),
        }
    }
}

impl Config {
    pub(crate) fn requires_resource_reload(&self, previous: &Self) -> bool {
        self.scheme != previous.scheme
            || self.keymap != previous.keymap
            || self.completion != previous.completion
            || self.rerank != previous.rerank
    }

    pub fn effective_page_keys(&self) -> PageKeys {
        self.page_keys
            .unwrap_or_else(|| PageKeys::default_for(&self.shortcuts))
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            (3..=9).contains(&self.page_size),
            "{}",
            tr!("page_size must be between 3 and 9")
        );
        ensure!(
            matches!(self.language.as_str(), "zh" | "en"),
            "{}",
            tr!("language must be zh or en")
        );
        ensure!(
            self.mode != Mode::Bypass,
            "{}",
            tr!("The default mode must be chinese or english")
        );
        validate_shortcuts(&self.shortcuts)?;
        ensure!(
            self.effective_page_keys()
                .conflict(&self.shortcuts)
                .is_none(),
            "{}",
            tr!("Extra paging keys conflict with a page shortcut")
        );
        for id in self.apps.keys() {
            ensure!(
                !id.trim().is_empty() && id.len() <= 200 && !id.contains(char::is_control),
                "{}",
                tr!("Invalid application ID in apps")
            );
        }
        for (code, word) in &self.spellings {
            ensure!(
                !code.is_empty()
                    && code
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                    && !word.is_empty()
                    && word.len() <= 256
                    && !word.contains(char::is_control),
                "{}",
                tr!("Invalid entry in spellings")
            );
        }
        let mut codes = BTreeMap::new();
        for (syllable, code) in &self.keymap {
            ensure!(
                syllable.bytes().all(|c| c.is_ascii_lowercase())
                    && (1..=6).contains(&syllable.len())
                    && code.len() == 2
                    && code.as_bytes()[0].is_ascii_lowercase()
                    && code.bytes().all(|c| c.is_ascii_lowercase() || c == b';'),
                "{}",
                tr!("Invalid syllable or double-pinyin code in keymap")
            );
            if let Some(old) = codes.insert(code, syllable) {
                bail!(
                    "{}",
                    tf!("{} and {} share the same code in keymap", old, syllable)
                );
            }
            ensure!(
                crate::engine::pinyin::SYLLABLES
                    .split_whitespace()
                    .any(|s| s == syllable),
                "{}",
                tf!("Unsupported syllable in keymap: {}", syllable)
            );
        }
        if !codes.is_empty() {
            let default = Self {
                scheme: Scheme::Xiaohe,
                ..Self::default()
            };
            for syllable in crate::engine::pinyin::SYLLABLES.split_whitespace() {
                if self.keymap.contains_key(syllable) {
                    continue;
                }
                let code = crate::engine::pinyin::double(syllable, &default);
                if let Some(old) = codes.get(&code) {
                    bail!(
                        "{}",
                        tf!(
                            "Code {} is already assigned to {} by default. Remap both {} and {} in keymap",
                            code,
                            syllable,
                            old,
                            syllable
                        )
                    );
                }
            }
        }
        if self.sync.enabled || !self.sync.url.is_empty() {
            ensure!(
                self.sync.url.starts_with("https://")
                    && !self.sync.url.contains(['@', '?', '#'])
                    && self.sync.url[8..]
                        .split_once('/')
                        .is_some_and(|(host, path)| !host.is_empty() && !path.is_empty())
                    && !self.sync.url.ends_with('/')
                    && !self.sync.url.contains(char::is_whitespace),
                "{}",
                tr!("sync.url must be an HTTPS file URL without credentials or query parameters")
            );
        }
        Ok(())
    }

    pub fn parse(s: &str) -> Result<Self> {
        let c: Self = toml::from_str(s).map_err(|err| {
            let line = err.span().map_or(1, |span| {
                s.as_bytes()[..span.start.min(s.len())]
                    .iter()
                    .filter(|&&c| c == b'\n')
                    .count()
                    + 1
            });
            let key = s
                .lines()
                .nth(line - 1)
                .and_then(|l| l.split_once('='))
                .map(|(k, _)| k.trim())
                .filter(|k| k.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
                .unwrap_or("TOML");
            anyhow::anyhow!(
                "{}",
                tf!("Invalid config.toml entry on line {} for {}", line, key)
            )
        })?;
        c.validate()?;
        Ok(c)
    }

    pub fn load(paths: &AppPaths) -> (Self, Option<String>) {
        let warning = match fs::read_to_string(paths.config()) {
            Ok(s) => match Self::parse(&s) {
                Ok(c) => return (c, None),
                Err(e) => e.to_string(),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Self::default(), None),
            Err(e) => tf!("Cannot read config.toml: {}", e),
        };
        let fallback = fs::read_to_string(paths.config_dir.join("last-good.toml"))
            .ok()
            .and_then(|s| Self::parse(&s).ok());
        (fallback.unwrap_or_default(), Some(warning))
    }

    pub fn save(&self, p: &AppPaths) -> Result<()> {
        self.validate()?;
        paths::create_dir(&p.config_dir)?;
        let text = toml::to_string_pretty(self)?;
        Self::parse(&text)?;
        if let Ok(old) = fs::read(p.config())
            && std::str::from_utf8(&old)
                .ok()
                .and_then(|s| Self::parse(s).ok())
                .is_none()
        {
            paths::atomic_write(
                &p.config_dir
                    .join(format!("invalid-{}.toml", uuid::Uuid::new_v4())),
                &old,
                false,
            )?;
        }
        paths::atomic_write(&p.config(), text.as_bytes(), true)?;
        paths::atomic_write(&p.config_dir.join("last-good.toml"), text.as_bytes(), true)
    }

    pub fn app_rule(&self, app: Option<&str>, remembered: Option<Mode>) -> AppRule {
        let Some(id) = app else {
            return AppRule::default();
        };
        let mut rule = self.apps.get(id).cloned().unwrap_or_default();
        if rule.mode.is_none() && self.remember {
            rule.mode = remembered.filter(|mode| *mode != Mode::Bypass);
        }
        if rule.mode.is_none() && self.developer_preset {
            rule.mode = match id.to_ascii_lowercase().as_str() {
                "gnome-terminal"
                | "gnome-terminal-server"
                | "org.gnome.terminal"
                | "org.gnome.ptyxis"
                | "ptyxis"
                | "lxterminal"
                | "code"
                | "com.visualstudio.code"
                | "zed"
                | "dev.zed.zed"
                | "idea"
                | "kitty"
                | "konsole" => Some(Mode::English),
                "chromium"
                | "google-chrome"
                | "firefox"
                | "org.mozilla.firefox"
                | "wechat"
                | "telegram-desktop" => Some(Mode::Chinese),
                _ => None,
            };
        }
        rule
    }
}

pub const SHORTCUT_ACTIONS: [&str; 7] = [
    "mode",
    "traditional",
    "punctuation",
    "full_width",
    "privacy",
    "page_up",
    "page_down",
];

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ShortcutKey {
    Shift,
    Char(char),
    PageUp,
    PageDown,
}

/// PgUp/PgDn predate configurable paging. An absent binding must retain its
/// old meaning, whereas clearing one explicitly must survive a restart.
pub fn binding<'a>(map: &'a BTreeMap<String, String>, action: &str) -> Option<&'a str> {
    match map.get(action).map(String::as_str) {
        Some("Off") => None,
        None if action == "page_up" => Some("PageUp"),
        None if action == "page_down" => Some("PageDown"),
        other => other,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageKeys {
    MinusEquals,
    Brackets,
    CommaPeriod,
    Off,
}

impl PageKeys {
    pub fn default_for(shortcuts: &BTreeMap<String, String>) -> Self {
        if shortcuts.contains_key("page_up") || shortcuts.contains_key("page_down") {
            Self::Off
        } else {
            Self::MinusEquals
        }
    }

    pub fn pair(self) -> Option<(char, char)> {
        match self {
            Self::MinusEquals => Some(('-', '=')),
            Self::Brackets => Some(('[', ']')),
            Self::CommaPeriod => Some((',', '.')),
            Self::Off => None,
        }
    }

    pub fn conflict(self, shortcuts: &BTreeMap<String, String>) -> Option<char> {
        let (prev, next) = self.pair()?;
        [("page_up", next), ("page_down", prev)]
            .into_iter()
            .find_map(|(action, key)| {
                (binding(shortcuts, action).and_then(shortcut) == Some((0, ShortcutKey::Char(key))))
                    .then_some(key)
            })
    }
}

pub fn validate_shortcuts(map: &BTreeMap<String, String>) -> Result<()> {
    ensure!(
        map.keys()
            .all(|name| SHORTCUT_ACTIONS.contains(&name.as_str())),
        "{}",
        tr!("Unknown action in shortcuts")
    );
    let mut seen = BTreeMap::new();
    for name in SHORTCUT_ACTIONS {
        let Some(value) = binding(map, name) else {
            continue;
        };
        let (mods, key) = shortcut(value).context(tr!("Invalid key in shortcuts"))?;
        let paging = matches!(name, "page_up" | "page_down");
        ensure!(
            match key {
                ShortcutKey::Shift => !paging,
                ShortcutKey::PageUp | ShortcutKey::PageDown => paging,
                ShortcutKey::Char(' ') => mods != 0,
                ShortcutKey::Char(c) => {
                    mods & !1 != 0 || (paging && mods == 0 && "-=,.[]".contains(c))
                }
            },
            "{}",
            tr!(
                "Use Shift or a key combination. Page shortcuts can also use PageUp, PageDown or punctuation keys"
            )
        );
        if let Some(old) = seen.insert((mods, key), name) {
            bail!("{}", tf!("{} and {} use the same shortcut", old, name));
        }
    }
    Ok(())
}

pub fn shortcut(value: &str) -> Option<(u8, ShortcutKey)> {
    if value.eq_ignore_ascii_case("shift") {
        return Some((0, ShortcutKey::Shift));
    }
    let mut mods = 0;
    let mut items = value.split('+').peekable();
    while let Some(item) = items.next() {
        if items.peek().is_none() {
            let key = if item.eq_ignore_ascii_case("space") {
                ShortcutKey::Char(' ')
            } else if item.eq_ignore_ascii_case("pageup") {
                ShortcutKey::PageUp
            } else if item.eq_ignore_ascii_case("pagedown") {
                ShortcutKey::PageDown
            } else if item.eq_ignore_ascii_case("comma") {
                ShortcutKey::Char(',')
            } else if item.eq_ignore_ascii_case("plus") {
                ShortcutKey::Char('+')
            } else if item.len() == 1 && item.as_bytes()[0].is_ascii_graphic() && item != "," {
                ShortcutKey::Char((item.as_bytes()[0] as char).to_ascii_lowercase())
            } else {
                return None;
            };
            return Some((mods, key));
        }
        let flag = match item.to_ascii_lowercase().as_str() {
            "shift" => 1,
            "ctrl" => 2,
            "alt" => 4,
            "super" => 8,
            _ => return None,
        };
        if mods & flag != 0 {
            return None;
        }
        mods |= flag;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn new_installs_use_five_horizontal_candidates_and_the_system_theme() {
        let new = Config::default();
        assert_eq!(new.page_size, 5);
        assert!(!new.follow_panel && !new.vertical && new.follow_system);
    }

    #[test]
    fn saved_layout_and_theme_choices_are_preserved() {
        let system = Config::parse("follow_panel = true\nvertical = true").unwrap();
        assert!(system.follow_panel && system.vertical);
        let vertical = Config::parse("vertical = true").unwrap();
        assert!(!vertical.follow_panel && vertical.vertical);
        let old = Config::parse("vertical = false\ndark = true").unwrap();
        assert!(!old.follow_panel && !old.follow_system);
        assert!(!old.vertical && old.dark);
    }

    #[test]
    fn display_language_is_independent_of_input_mode() {
        let defaults = Config::default();
        assert_eq!(defaults.language, crate::i18n::system_language());
        assert_eq!(defaults.mode, Mode::Chinese);
        let chinese_ui = Config::parse("language = 'zh'\nmode = 'english'").unwrap();
        assert_eq!(chinese_ui.mode, Mode::English);
        let saved = toml::to_string(&chinese_ui).unwrap();
        assert_eq!(Config::parse(&saved).unwrap().language, "zh");
        assert_eq!(
            Config::parse("mode = 'english'").unwrap().language,
            defaults.language
        );
        assert_eq!(
            Config::parse("language = 'en'").unwrap().mode,
            Mode::Chinese
        );
        assert!(Config::parse("language = 'unsupported'").is_err());
    }

    #[test]
    fn configurable_paging_and_legacy_bindings() {
        let c = Config::parse("[shortcuts]\nmode='Shift'\nfull_width='Shift+Space'").unwrap();
        assert_eq!(binding(&c.shortcuts, "page_up"), Some("PageUp"));
        assert_ne!(shortcut("Shift"), shortcut("Shift+Space"));
        for invalid in [
            "page_up='PageDown'",
            "page_down='Shift'",
            "full_width='Shift+A'",
            "mode='-'",
            "privacy='Ctrl+Alt+K'\npage_up='Alt+Ctrl+k'",
        ] {
            assert!(Config::parse(&format!("[shortcuts]\n{invalid}")).is_err());
        }
        let c = Config::parse("[shortcuts]\npage_up='Off'\npage_down='='").unwrap();
        assert_eq!(binding(&c.shortcuts, "page_up"), None);
        assert_eq!(binding(&c.shortcuts, "page_down"), Some("="));
        assert_eq!(Config::parse(&toml::to_string(&c).unwrap()).unwrap(), c);
    }

    #[test]
    fn extra_page_keys_preserve_custom_shortcuts_and_reject_reversed_bindings() {
        let legacy = Config::parse("[shortcuts]\npage_up='Off'").unwrap();
        assert_eq!(legacy.effective_page_keys(), PageKeys::Off);
        let custom =
            Config::parse("page_keys='brackets'\n[shortcuts]\npage_up='Ctrl+]'\npage_down='Off'")
                .unwrap();
        assert_eq!(custom.effective_page_keys(), PageKeys::Brackets);
        assert_eq!(
            Config::parse(&toml::to_string(&custom).unwrap()).unwrap(),
            custom
        );
        for (keys, binding) in [
            ("brackets", "page_up=']'"),
            ("brackets", "page_down='['"),
            ("minus_equals", "page_up='='"),
            ("comma_period", "page_down='Comma'"),
        ] {
            assert!(Config::parse(&format!("page_keys='{keys}'\n[shortcuts]\n{binding}")).is_err());
        }
    }

    #[test]
    fn conflicts_and_ranges() {
        assert!(Config::parse("page_size = 2").is_err());
        assert!(
            Config::parse("page_size = 'sensitive'")
                .unwrap_err()
                .to_string()
                .contains("page_size")
        );
        assert!(Config::parse("[shortcuts]\nmode='Ctrl+Alt+X'\nprivacy='alt+ctrl+x'").is_err());
        assert!(Config::parse("[keymap]\nni='ni'\nli='ni'").is_err());
        assert!(Config::parse("[keymap]\nni='li'").is_err());
        assert!(Config::parse("[keymap]\nni='li'\nli='ni'").is_ok());
        assert!(Config::parse("[keymap]\nabcdef='zz'").is_err());
        assert!(Config::parse("[sync]\nurl='https://user:secret@example.org/test'").is_err());
        assert_eq!(
            Config::parse(&toml::to_string(&Config::default()).unwrap()).unwrap(),
            Config::default()
        );
    }
}
