//! Models for the dictionary editors. Keep display labels separate from the
//! values that go into the service request or the user's configuration.
use super::{
    Config, Dictionary, DomainRow, EntryChange, EntryDraft, EntryRow, Reply, SettingsWindow, State,
    Ui, preferences, scheme,
};
use crate::{
    engine::{
        learning::{Preference, word_key},
        pinyin,
    },
    i18n::excerpt,
    storage::{Phrase, Pref, Record, Request, Rows, Word},
};
use anyhow::{Context, Result, ensure};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{collections::BTreeMap, path::Path, rc::Rc};

pub(super) fn install(window: &SettingsWindow, ui: Rc<Ui>) {
    let dictionary = window.global::<Dictionary>();
    let controller = ui.clone();
    dictionary.on_search(move || {
        if let Some(window) = controller.window.upgrade() {
            search(&controller, &window.global::<Dictionary>());
        }
    });
    let controller = ui.clone();
    dictionary.on_move_phrase(move |index, up| {
        let Some(window) = controller.window.upgrade() else {
            return;
        };
        let d = window.global::<Dictionary>();
        if d.get_tab() != 1 || d.get_current().editing || d.get_searching() {
            return;
        }
        let rows = d.get_results();
        let neighbor = index + if up { -1 } else { 1 };
        let (Some(item), Some(other)) = (
            rows.row_data(index as usize),
            rows.row_data(neighbor as usize),
        ) else {
            return;
        };
        if item.reading != other.reading {
            return;
        }
        let generation = d.get_search_generation();
        d.set_searching(true);
        controller.request(
            Request::MovePhrase {
                id: item.key.to_string(),
                neighbor: other.key.to_string(),
                up,
            },
            move |window, result| {
                let d = window.global::<Dictionary>();
                if d.get_search_generation() != generation {
                    return;
                }
                if let Err(error) = result {
                    window
                        .global::<State>()
                        .set_notice(error.to_string().into());
                }
                d.invoke_search();
            },
        );
    });
    let controller = ui.clone();
    dictionary.on_suggest_reading(move |word| {
        let word = word.to_string();
        let path = controller.paths.resource_dir.join("dictionaries/base.qd");
        let weak = controller.window.clone();
        controller.rt.spawn_blocking(move || {
            let Ok(options) = crate::engine::dictionary::readings(&path, &word) else {
                return;
            };
            let _ = weak.upgrade_in_event_loop(move |window| {
                let d = window.global::<Dictionary>();
                let mut draft = d.get_current();
                if d.get_tab() != 0
                    || !draft.editing
                    || draft.busy
                    || !draft.entry.key.is_empty()
                    || draft.entry.word != word.as_str()
                {
                    return;
                }
                if !draft.manual_reading
                    && !options.iter().any(|py| draft.entry.reading == py.as_str())
                    && let Some(first) = options.first()
                {
                    draft.entry.reading = first.as_str().into();
                    d.set_current(draft);
                }
                d.set_readings(ModelRc::new(VecModel::from(
                    options.into_iter().map(Into::into).collect::<Vec<_>>(),
                )));
            });
        });
    });
    let controller = ui.clone();
    dictionary.on_restore_hidden(move |mut entry| {
        if entry.preference != 2 || !entry.key.starts_with("c:") {
            return;
        }
        entry.preference = 3;
        let Ok(request) = entry_request(&entry, EntryChange::Ranking) else {
            return;
        };
        controller.request(request, move |window, reply| {
            let d = window.global::<Dictionary>();
            if d.get_tab() != 0 || d.get_current().editing || !d.get_hidden_only() {
                return;
            }
            if let Err(error) = reply {
                window
                    .global::<State>()
                    .set_notice(error.to_string().into());
            } else {
                d.invoke_search();
            }
        });
    });
    dictionary.on_write(move |change| {
        let Some(window) = ui.window.upgrade() else {
            return;
        };
        let d = window.global::<Dictionary>();
        let tab = d.get_tab();
        let mut draft = d.get_current();
        if tab >= 2 || !draft.editing || draft.busy {
            return;
        }
        let request = match entry_request(&draft.entry, change) {
            Ok(request) => request,
            Err(error) => {
                draft.error = error.to_string().into();
                d.set_current(draft);
                return;
            }
        };
        window.global::<State>().set_notice("".into());
        window.global::<State>().set_confirm("".into());
        let entry = draft.entry.clone();
        draft.error = Default::default();
        draft.busy = true;
        d.set_current(draft);
        let close = change != EntryChange::Ranking || entry.key.starts_with("c:");
        // Each tab allows one outstanding mutation. Resolve it against the
        // original editor even if the user navigates to another tab or page.
        ui.request(request, move |window, reply| {
            let d = window.global::<Dictionary>();
            let mut draft = d.invoke_draft(tab);
            if !finish_write(&mut draft, &entry, close, &reply) {
                return;
            }
            d.invoke_restore(tab, draft);
            let s = window.global::<State>();
            if d.get_tab() == tab
                && s.get_page() == 3
                && let Ok(reply) = reply
            {
                s.set_notice(reply.message.into());
            }
        });
    });
}

fn finish_write(
    draft: &mut EntryDraft,
    submitted: &EntryRow,
    close: bool,
    reply: &Result<Reply>,
) -> bool {
    if !draft.editing || !draft.busy || draft.entry != *submitted {
        return false;
    }
    draft.busy = false;
    match reply {
        Err(error) => draft.error = error.to_string().into(),
        Ok(_) if close => {
            *draft = EntryDraft {
                query: draft.query.clone(),
                ..Default::default()
            };
        }
        Ok(_) => {
            // Applying a ranking leaves the word open, including any edits
            // that weren't part of the ranking request.
            draft.original.input = submitted.input.clone();
            draft.original.scheme = submitted.scheme;
            draft.original.preference = submitted.preference;
            draft.error = Default::default();
        }
    }
    true
}

fn entry_request(entry: &EntryRow, action: EntryChange) -> Result<Request> {
    // UI creation is insert-only. An empty ID requests a CLI upsert, which
    // would overwrite an existing word's weight and note without review.
    let id = |prefix| {
        if entry.key.is_empty() {
            uuid::Uuid::new_v4().to_string()
        } else {
            entry.key.trim_start_matches(prefix).to_owned()
        }
    };
    let weight = || {
        entry
            .weight
            .parse::<u32>()
            .context(tr!("Weight or rank must be a non-negative integer"))
    };
    Ok(match action {
        EntryChange::Word => Request::Save(Record::Word(Word {
            id: id("w:"),
            text: entry.word.to_string(),
            py: entry.reading.to_string(),
            weight: weight()?,
            note: entry.note.to_string(),
        })),
        EntryChange::Phrase => Request::Save(Record::Phrase(Phrase {
            id: id("p:"),
            text: entry.word.to_string(),
            code: entry.reading.to_string(),
            rank: weight()?,
        })),
        EntryChange::Ranking => Request::Save(Record::Pref(Pref {
            input: entry.input.to_string(),
            scheme: scheme(entry.scheme).name().into(),
            key: word_key(&entry.word, &pinyin::reading(&entry.word, &entry.reading)),
            state: match entry.preference {
                0 => Preference::Pin(0),
                1 => Preference::Demote,
                2 => Preference::Hide,
                _ => Preference::Normal,
            },
        })),
        EntryChange::Remove => Request::Delete {
            id: entry.key.to_string(),
        },
    })
}

fn search(ui: &Ui, d: &Dictionary) {
    use crate::storage::SearchSection;
    let tab = d.get_tab();
    let current = d.get_current();
    if tab >= 2 || current.editing {
        return;
    }
    let section = if tab == 1 {
        SearchSection::Phrases
    } else if d.get_hidden_only() {
        SearchSection::Hidden
    } else {
        SearchSection::Words
    };
    // An edited query clears its results immediately. A move only refreshes
    // the affected rows, preserving the list viewport and keyboard focus.
    let keep_position = tab == 1 && d.get_results().row_count() > 0;
    if keep_position {
        d.set_search_generation(d.get_search_generation().wrapping_add(1));
    } else {
        d.invoke_clear_search();
    }
    let generation = d.get_search_generation();
    let query = current.query;
    d.set_searching(true);
    ui.request(
        Request::Search {
            query: query.to_string(),
            section: Some(section),
        },
        move |window, reply| {
            let d = window.global::<Dictionary>();
            if d.get_search_generation() != generation {
                return;
            }
            d.set_searching(false);
            // Typing invalidates the previous request before the debounce fires.
            let current = d.get_current();
            if window.global::<State>().get_page() != 3
                || d.get_tab() != tab
                || current.editing
                || current.query != query
            {
                return;
            }
            match reply.and_then(|r| r.data()) {
                Ok(rows) => {
                    let (entries, truncated) = result_rows(rows, tab == 1);
                    d.set_truncated(truncated);
                    let visible = d.get_results();
                    if keep_position && visible.row_count() == entries.len() {
                        for (i, entry) in entries.into_iter().enumerate() {
                            if visible.row_data(i).as_ref() != Some(&entry) {
                                visible.set_row_data(i, entry);
                            }
                        }
                    } else {
                        d.set_results(ModelRc::new(VecModel::from(entries)));
                    }
                }
                Err(error) => {
                    d.set_results(ModelRc::default());
                    d.set_search_error(error.to_string().into());
                }
            }
        },
    );
}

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

fn result_rows(rows: Rows, phrases: bool) -> (Vec<EntryRow>, bool) {
    const LIMIT: usize = crate::storage::SearchSection::PAGE_SIZE;
    if phrases {
        let truncated = rows.phrases.len() > LIMIT;
        let entries = rows
            .phrases
            .into_iter()
            .take(LIMIT)
            .map(|p| EntryRow {
                label: format!("{}    ·    {}", excerpt(&p.code, 15), excerpt(&p.text, 44)).into(),
                key: format!("p:{}", p.id).into(),
                word: p.text.into(),
                reading: p.code.into(),
                weight: p.rank.to_string().into(),
                ..Default::default()
            })
            .collect();
        return (entries, truncated);
    }
    // Older services return all three types. Share the same page budget even
    // when the response contains more than the extra row used as a probe.
    let truncated = rows.words.len() + rows.preferences.len() > LIMIT;
    let word_limit = (LIMIT / 2).max(LIMIT.saturating_sub(rows.preferences.len()));
    let mut out = vec![];
    for w in rows.words.into_iter().take(word_limit) {
        out.push(EntryRow {
            label: format!("{}    ·    {}", excerpt(&w.text, 18), excerpt(&w.py, 24)).into(),
            key: format!("w:{}", w.id).into(),
            word: w.text.into(),
            reading: w.py.into(),
            note: w.note.into(),
            weight: w.weight.to_string().into(),
            ..Default::default()
        });
    }
    for p in rows.preferences.into_iter().take(LIMIT - out.len()) {
        if let Some((text, py)) = p.key.split_once('\t') {
            let (preference, tag) = preferences::preference_label(&p.state);
            out.push(EntryRow {
                label: tag.into(),
                key: Record::Pref(p.clone()).id().into(),
                word: text.into(),
                reading: py.into(),
                weight: "1000".into(),
                input: p.input.into(),
                preference,
                scheme: (0..5).find(|i| scheme(*i).name() == p.scheme).unwrap_or(0),
                ..Default::default()
            });
        }
    }
    (out, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending_word() -> EntryDraft {
        EntryDraft {
            entry: EntryRow {
                key: "w:1".into(),
                word: "羽毛".into(),
                reading: "yu mao".into(),
                weight: "1000".into(),
                ..Default::default()
            },
            query: "yu".into(),
            editing: true,
            busy: true,
            ..Default::default()
        }
    }

    #[test]
    fn duplicate_creation_keeps_the_original_entry() -> Result<()> {
        use crate::{paths, storage::database::Database};

        let dir = tempfile::tempdir()?;
        let mut db = Database::open(&paths::fixture(dir.path()))?;
        let cfg = Config::default();
        let mut entry = pending_word().entry;
        entry.key = Default::default();
        entry.note = "Keep this note".into();
        entry.weight = "4321".into();
        db.execute(entry_request(&entry, EntryChange::Word)?, &cfg)?;
        entry.note = Default::default();
        entry.weight = "1000".into();
        let error = db
            .execute(entry_request(&entry, EntryChange::Word)?, &cfg)
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            tr!("This entry already exists. Edit it from the list.")
        );
        let rows = crate::storage::database::read_rows(&db.conn, "")?;
        assert_eq!(rows.words.len(), 1);
        assert_eq!(rows.words[0].note, "Keep this note");
        assert_eq!(rows.words[0].weight, 4321);
        Ok(())
    }

    #[test]
    fn old_save_and_delete_replies_cannot_close_another_edit() {
        let mut draft = pending_word();
        let old = draft.entry.clone();
        draft.entry.note = "Revised".into();
        let save = Ok(Reply::message("Saved"));
        assert!(!finish_write(&mut draft, &old, true, &save));
        assert_eq!(draft.entry.note, "Revised");
        draft.entry.key = "w:2".into();
        let deleted = Ok(Reply::message("Deleted"));
        assert!(!finish_write(&mut draft, &old, true, &deleted));
        assert!(draft.busy && draft.editing);
        assert_eq!(draft.entry.key, "w:2");
    }

    #[test]
    fn applying_a_ranking_marks_only_the_ranking_as_saved() {
        let mut draft = pending_word();
        draft.original = draft.entry.clone();
        draft.entry.input = "ym".into();
        draft.entry.preference = 1;
        draft.entry.note = "Unsaved".into();
        let entry = draft.entry.clone();
        let saved = Ok(Reply::message("Saved"));
        assert!(finish_write(&mut draft, &entry, false, &saved));
        assert!(draft.editing && !draft.busy);
        assert_ne!(draft.entry, draft.original);
        draft.entry.note = Default::default();
        assert_eq!(draft.entry, draft.original);
    }

    #[test]
    fn failed_write_keeps_the_draft_and_success_returns_to_the_same_query() {
        let mut draft = pending_word();
        let entry = draft.entry.clone();
        let failed = Err(anyhow::anyhow!("Unavailable"));
        assert!(finish_write(&mut draft, &entry, true, &failed));
        assert!(draft.editing && !draft.busy);
        assert_eq!(draft.error, "Unavailable");
        assert_eq!(draft.entry, entry);
        draft.busy = true;
        let saved = Ok(Reply::message("Saved"));
        assert!(finish_write(&mut draft, &entry, true, &saved));
        assert!(!draft.editing && !draft.busy);
        assert!(draft.error.is_empty());
        assert_eq!(draft.entry, EntryRow::default());
        assert_eq!(draft.query, "yu");
    }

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
        let (words, truncated) = crate::i18n::with_english(false, || result_rows(rows(), false));
        assert!(!truncated);
        assert_eq!(words.len(), 1);
        assert_eq!(words[0].key.as_str(), "w:1");
        assert_eq!(words[0].weight.as_str(), "987");
        assert!(!words[0].label.contains("987"));
        let Request::Save(Record::Word(word)) =
            entry_request(&words[0], EntryChange::Word).unwrap()
        else {
            panic!("Expected a word");
        };
        assert_eq!(word, rows().words[0]);
        let (phrases, truncated) = crate::i18n::with_english(true, || result_rows(rows(), true));
        assert!(!truncated);
        assert_eq!(phrases.len(), 1);
        assert_eq!(phrases[0].key.as_str(), "p:2");
        assert_eq!(phrases[0].word.as_str(), "银翎\n输入法");
        assert!(!phrases[0].label.contains('\n'));
        let Request::Save(Record::Phrase(phrase)) =
            entry_request(&phrases[0], EntryChange::Phrase).unwrap()
        else {
            panic!("Expected a phrase");
        };
        assert_eq!(phrase, rows().phrases[0]);
    }

    #[test]
    fn search_only_marks_hidden_matches_and_preserves_ranking_ids() {
        let word = Word {
            id: "1".into(),
            text: "羽毛".into(),
            py: "yu mao".into(),
            weight: 1000,
            note: String::new(),
        };
        let ranking = Pref {
            scheme: "full".into(),
            input: "yumao".into(),
            key: "羽毛\tyu mao".into(),
            state: Preference::Demote,
        };
        let key = Record::Pref(ranking.clone()).id();
        for (words, rankings, shown_rankings, more) in [
            (60, 40, 40, false),
            (100, 1, 1, true),
            (50, 51, 50, true),
            (150, 150, 50, true),
            (1, 100, 99, true),
        ] {
            let rows = Rows {
                words: vec![word.clone(); words],
                preferences: vec![ranking.clone(); rankings],
                ..Default::default()
            };
            let (entries, truncated) = result_rows(rows, false);
            assert_eq!(entries.len(), 100);
            assert_eq!(truncated, more);
            assert_eq!(
                entries.iter().filter(|r| r.key == key).count(),
                shown_rankings
            );
        }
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
