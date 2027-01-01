//! Present keyboard choices without exposing the on-disk config syntax.
use super::{Keyboard, SettingsWindow, ShortcutBinding, State, pairs, parse_pairs, scheme};
use crate::{
    config::{self, Config, PageKeys, SHORTCUT_ACTIONS, Scheme},
    engine::pinyin,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, platform::Key};
use std::collections::{BTreeMap, BTreeSet};

type Map = BTreeMap<String, String>;

fn strings(items: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        items
            .into_iter()
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    ))
}

pub(super) fn page_keys(index: i32) -> PageKeys {
    match index {
        0 => PageKeys::MinusEquals,
        1 => PageKeys::Brackets,
        2 => PageKeys::CommaPeriod,
        _ => PageKeys::Off,
    }
}

fn bindings(map: &Map) -> [ShortcutBinding; SHORTCUT_ACTIONS.len()] {
    let defaults = Config::default().shortcuts;
    SHORTCUT_ACTIONS.map(|name| {
        let label = config::binding(map, name)
            .unwrap_or_default()
            .replace("Comma", ",")
            .replace("Plus", "+");
        ShortcutBinding {
            label: label.into(),
            modified: map.get(name) != defaults.get(name),
        }
    })
}

pub(super) fn install(window: &SettingsWindow) {
    let keyboard = window.global::<Keyboard>();
    keyboard.on_bindings(|text| {
        let map = parse_pairs(text).unwrap_or_default();
        ModelRc::new(VecModel::from(Vec::from(bindings(&map))))
    });
    keyboard.on_paging_conflict(|text, index| {
        let map = parse_pairs(text).unwrap_or_default();
        page_keys(index)
            .conflict(&map)
            .map(|key| key.to_string().into())
            .unwrap_or_default()
    });
    let weak = window.as_weak();
    keyboard.on_assign(move |index, key, mods| {
        let Some(window) = weak.upgrade() else {
            return -1;
        };
        let state = window.global::<State>();
        let Ok(mut map) = parse_pairs(state.get_shortcuts()) else {
            return -1;
        };
        match assign(&mut map, index as usize, key.as_str(), mods as u8) {
            Ok(()) => {
                if page_keys(state.get_page_keys()).conflict(&map).is_some() {
                    return -2;
                }
                state.set_shortcuts(pairs(&map));
                0
            }
            Err(reason) => reason,
        }
    });

    keyboard.on_keycaps(|layout| strings(keycaps(scheme(layout))));
    keyboard.on_overrides(|text| strings(parse_pairs(text).unwrap_or_default().into_keys()));
    keyboard.on_lookup(|text, syllable| {
        let cfg = custom(text);
        lookup(&cfg, &syllable).unwrap_or_default().into()
    });
    keyboard.on_owner(|text, code| owner(&custom(text), &code).unwrap_or_default().into());
    let weak = window.as_weak();
    keyboard.on_remap(move |syllable, code, swap| {
        let Some(window) = weak.upgrade() else {
            return false;
        };
        let state = window.global::<State>();
        let mut cfg = custom(state.get_keymap());
        if !remap(&mut cfg, &syllable, &code, swap) {
            return false;
        }
        state.set_keymap(pairs(&cfg.keymap));
        true
    });
}

// A positive error points to the conflicting row. Keep the old binding until
// the entire replacement validates, including any inherited paging defaults.
fn assign(map: &mut Map, index: usize, key: &str, mods: u8) -> Result<(), i32> {
    let action = *SHORTCUT_ACTIONS.get(index).ok_or(-1)?;
    let mut draft = map.clone();
    let value = match key {
        "Reset" => Config::default().shortcuts.remove(action),
        "Off" if action.starts_with("page_") => Some("Off".to_owned()),
        "Off" => None,
        _ => Some(record(key, mods).ok_or(-1)?),
    };
    if let Some(value) = value {
        draft.insert(action.to_owned(), value);
    } else {
        draft.remove(action);
    }
    if let Some(binding) = config::binding(&draft, action).and_then(config::shortcut) {
        for (i, name) in SHORTCUT_ACTIONS.into_iter().enumerate() {
            if i != index
                && config::binding(&draft, name).and_then(config::shortcut) == Some(binding)
            {
                return Err(i as i32 + 1);
            }
        }
    }
    config::validate_shortcuts(&draft).map_err(|_| -1)?;
    *map = draft;
    Ok(())
}

fn record(text: &str, mods: u8) -> Option<String> {
    let mut chars = text.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    if c == char::from(Key::Shift) || c == char::from(Key::ShiftR) {
        return Some("Shift".into());
    }
    let mut chord = String::new();
    for (flag, name) in [(2, "Ctrl+"), (4, "Alt+"), (1, "Shift+"), (8, "Super+")] {
        if mods & flag != 0 {
            chord.push_str(name);
        }
    }
    match c {
        ' ' => chord.push_str("Space"),
        ',' => chord.push_str("Comma"),
        '+' => chord.push_str("Plus"),
        c if c == char::from(Key::PageUp) => chord.push_str("PageUp"),
        c if c == char::from(Key::PageDown) => chord.push_str("PageDown"),
        c if c.is_ascii_graphic() => chord.push(c.to_ascii_uppercase()),
        _ => return None,
    }
    Some(chord)
}

// Derive the diagram from the actual encoder so a layout change cannot leave
// the reference out of sync. Zero-initial syllables have their own examples.
fn keycaps(layout: Scheme) -> Vec<String> {
    let cfg = Config {
        scheme: layout,
        ..Config::default()
    };
    let mut labels = BTreeMap::<char, BTreeSet<&str>>::new();
    for syllable in pinyin::SYLLABLES.split_whitespace() {
        if syllable.starts_with(['a', 'e', 'o']) {
            continue;
        }
        let initial = if syllable.as_bytes().get(1) == Some(&b'h') {
            2
        } else {
            1
        };
        let rime = &syllable[initial..];
        if let Some(key) = pinyin::double(syllable, &cfg).chars().nth(1) {
            labels
                .entry(key)
                .or_default()
                .insert(if rime == "v" { "ü" } else { rime });
        }
    }
    "qwertyuiopasdfghjkl;zxcvbnm"
        .chars()
        .map(|key| {
            labels
                .remove(&key)
                .unwrap_or_default()
                .into_iter()
                .collect::<Vec<_>>()
                .join("  ")
        })
        .collect()
}

fn custom(text: SharedString) -> Config {
    Config {
        scheme: Scheme::Custom,
        keymap: parse_pairs(text).unwrap_or_default(),
        ..Config::default()
    }
}

fn lookup(cfg: &Config, syllable: &str) -> Option<String> {
    let syllable = pinyin::normalize(syllable.trim());
    pinyin::SYLLABLES
        .split_whitespace()
        .any(|s| s == syllable)
        .then(|| pinyin::double(&syllable, cfg))
}

fn owner(cfg: &Config, code: &str) -> Option<&'static str> {
    let code = code.trim().to_ascii_lowercase();
    if code.len() != 2 {
        return None;
    }
    pinyin::SYLLABLES
        .split_whitespace()
        .find(|s| pinyin::double(s, cfg) == code)
}

fn override_code(cfg: &mut Config, syllable: String, code: String) {
    cfg.keymap.remove(&syllable);
    if code != pinyin::double(&syllable, cfg) {
        cfg.keymap.insert(syllable, code);
    }
}

fn remap(cfg: &mut Config, syllable: &str, code: &str, swap: bool) -> bool {
    let syllable = pinyin::normalize(syllable.trim());
    let Some(previous) = lookup(cfg, &syllable) else {
        return false;
    };
    let mut draft = cfg.clone();
    let code = if code.is_empty() {
        draft.keymap.remove(&syllable);
        pinyin::double(&syllable, &draft)
    } else {
        code.trim().to_ascii_lowercase()
    };
    if let Some(other) = owner(cfg, &code).filter(|s| *s != syllable) {
        if !swap {
            return false;
        }
        override_code(&mut draft, other.into(), previous);
    }
    override_code(&mut draft, syllable, code);
    if draft.validate().is_err() {
        return false;
    }
    *cfg = draft;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paging_labels_follow_explicit_assignments_and_resets() {
        let mut map = Config::default().shortcuts;
        let defaults = bindings(&map);
        assert_eq!(defaults[5].label, "PageUp");
        assert_eq!(defaults[6].label, "PageDown");
        assign(&mut map, 5, "=", 0).unwrap();
        let changed = bindings(&map);
        assert_eq!(changed[5].label, "=");
        assert_eq!(changed[6].label, "PageDown");
        assert!(changed[5].modified && !changed[6].modified);
        assign(&mut map, 5, "Off", 0).unwrap();
        assert_eq!(bindings(&map)[5].label, "");
        assert_eq!(bindings(&map)[6].label, "PageDown");
        assign(&mut map, 5, "Reset", 0).unwrap();
        assert_eq!(bindings(&map), defaults);
    }

    #[test]
    fn recording_and_reverting_never_overwrite_another_shortcut() {
        let mut map = Config::default().shortcuts;
        let shift = char::from(Key::Shift).to_string();
        assert_eq!(assign(&mut map, 1, &shift, 0), Err(1));
        assign(&mut map, 0, "Off", 0).unwrap();
        assign(&mut map, 1, &shift, 0).unwrap();
        assert_eq!(assign(&mut map, 0, "Reset", 0), Err(2));
        assign(&mut map, 1, "Reset", 0).unwrap();
        assign(&mut map, 0, "Reset", 0).unwrap();
        assign(&mut map, 2, ",", 2).unwrap();
        assign(&mut map, 3, " ", 1).unwrap();
        assign(&mut map, 4, "p", 6).unwrap();
        assign(&mut map, 5, "-", 0).unwrap();
        assign(&mut map, 6, "=", 0).unwrap();
        assert_eq!(parse_pairs(pairs(&map)).unwrap(), map);
        assert_eq!(map["full_width"], "Shift+Space");
        assert_eq!(map["privacy"], "Ctrl+Alt+P");
        assert_eq!(map["punctuation"], "Ctrl+Comma");
        assert!(assign(&mut map, 4, "A", 1).is_err());
        assert_eq!(map["privacy"], "Ctrl+Alt+P");
        assign(&mut map, 5, "Off", 0).unwrap();
        assert_eq!(config::binding(&map, "page_up"), None);
        assign(&mut map, 5, "Reset", 0).unwrap();
        assert_eq!(config::binding(&map, "page_up"), Some("PageUp"));
    }

    #[test]
    fn keymap_matches_encoder_and_supports_atomic_swaps() {
        assert!(keycaps(Scheme::Xiaohe)[17].contains("ing"));
        assert!(keycaps(Scheme::Microsoft)[19].contains("ing"));
        let mut cfg = custom(SharedString::default());
        assert!(!remap(&mut cfg, "ni", "li", false));
        assert!(!remap(&mut cfg, "BAD", "!!", false));
        assert!(cfg.keymap.is_empty());
        assert!(remap(&mut cfg, "ni", "li", true));
        assert_eq!(cfg.keymap["ni"], "li");
        assert_eq!(cfg.keymap["li"], "ni");
        assert!(remap(&mut cfg, "li", "", true));
        assert!(cfg.keymap.is_empty());
    }
}
