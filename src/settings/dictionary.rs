//! Models for the dictionary editors. Keep display labels separate from the
//! values that go into the service request or the user's configuration.
use super::{Config, DomainRow, EntryRow, Reply, State};
use anyhow::{Result, ensure};
use slint::{Model, ModelRc, VecModel};
use std::{collections::BTreeMap, path::Path};

pub(super) fn fill(s: &State, cfg: &Config) {
    set_spellings(s, &cfg.spellings);
    set_active(s, cfg);
}

pub(super) fn set_active(s: &State, cfg: &Config) {
    let rows = s
        .get_domain_rows()
        .iter()
        .map(|mut row| {
            row.active = !cfg.inactive_domains.iter().any(|n| n == row.name.as_str());
            row
        })
        .collect::<Vec<_>>();
    s.set_domain_rows(ModelRc::new(VecModel::from(rows)));
}

pub(super) fn show_domains(s: &State, reply: &Reply) -> Result<()> {
    ensure!(
        !reply.body.is_empty(),
        tr!("Restart the Quills service to load extensions.")
    );
    let domains: Vec<(String, usize, bool)> = reply.data()?;
    let rows = domains
        .into_iter()
        .map(|(name, size, active)| DomainRow {
            name: name.into(),
            size: size as i32,
            active,
        })
        .collect::<Vec<_>>();
    s.set_domain_rows(ModelRc::new(VecModel::from(rows)));
    Ok(())
}

// Updates explicitly target a selected row. New installs derive a readable
// name from the basename, and the UI shows it before confirming replacement.
fn install_name(path: &Path) -> String {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let mut name = String::new();
    for ch in stem.chars() {
        let ch = if ch.is_alphanumeric() || ch == '_' {
            ch
        } else {
            '-'
        };
        if name.len() + ch.len_utf8() > 64 {
            break;
        }
        name.push(ch);
    }
    if !name.chars().any(char::is_alphanumeric) {
        return "dictionary".into();
    }
    if !crate::service::valid_domain_name(&name) {
        name.push_str("-custom");
    }
    name
}

pub(super) fn prepare_install(s: &State) -> Result<()> {
    let file = s.get_file();
    let path = Path::new(file.as_str());
    ensure!(
        path.is_absolute() && path.is_file(),
        tr!("Choose a dictionary file first.")
    );
    if s.get_domain().is_empty() {
        s.set_domain(install_name(path).into());
    }
    Ok(())
}

fn set_spellings(s: &State, map: &BTreeMap<String, String>) {
    let rows = map
        .iter()
        .map(|(code, text)| EntryRow {
            reading: code.as_str().into(),
            word: text.as_str().into(),
            ..Default::default()
        })
        .collect::<Vec<_>>();
    s.set_spelling_rows(ModelRc::new(VecModel::from(rows)));
}

pub(super) fn spellings(s: &State) -> BTreeMap<String, String> {
    s.get_spelling_rows()
        .iter()
        .map(|row| (row.reading.to_string(), row.word.to_string()))
        .collect()
}

pub(super) fn edit_spelling(s: &State, action: &str) -> Result<()> {
    let mut map = spellings(s);
    let code = s.get_spelling_code().trim().to_ascii_lowercase();
    if action == "spelling-remove" {
        map.remove(&code);
    } else {
        let word = s.get_spelling_text().trim().to_owned();
        ensure!(
            !code.is_empty()
                && code
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()),
            tr!("Use only letters and digits in the input.")
        );
        ensure!(
            !word.is_empty() && word.len() <= 256 && !word.contains(char::is_control),
            tr!("The preferred spelling is missing or too long.")
        );
        map.insert(code, word);
    }
    set_spellings(s, &map);
    s.set_spelling_code("".into());
    s.set_spelling_text("".into());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{Phrase, Rows, Word};

    #[test]
    fn word_and_phrase_search_results_stay_separate() {
        let rows = || Rows {
            words: vec![Word {
                id: "1".into(),
                text: "银翎".into(),
                py: "yin ling".into(),
                weight: 987,
                note: "note".into(),
            }],
            phrases: vec![Phrase {
                id: "2".into(),
                code: "yl".into(),
                text: "银翎\n输入法".into(),
                rank: 321,
            }],
            ..Default::default()
        };
        let words = crate::i18n::with_english(false, || super::super::result_rows(rows(), false));
        assert_eq!(words.len(), 1);
        assert_eq!(words[0].key.as_str(), "w:1");
        assert_eq!(words[0].weight.as_str(), "987");
        assert!(!words[0].label.contains("987"));
        let phrases = crate::i18n::with_english(true, || super::super::result_rows(rows(), true));
        assert_eq!(phrases.len(), 1);
        assert_eq!(phrases[0].key.as_str(), "p:2");
        assert_eq!(phrases[0].word.as_str(), "银翎\n输入法");
        assert!(!phrases[0].label.contains('\n'));
    }

    #[test]
    fn extension_names_come_from_the_file_not_its_parent() {
        assert_eq!(install_name(Path::new("/tmp/我的文件/医学.qd")), "医学");
        assert_eq!(install_name(Path::new("base.qd")), "base-custom");
        assert_eq!(install_name(Path::new("game v2.qd")), "game-v2");
        let long = "文字".repeat(48);
        assert!(crate::service::valid_domain_name(&install_name(Path::new(
            &long
        ))));
    }
}
