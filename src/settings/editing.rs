//! Single-flight configuration writes. Editing during a save is allowed, but
//! the next write always starts from the latest complete editor state.
use super::{Dictionary, State, Ui, read};
use crate::storage::Request;
use anyhow::{Result, bail};
use slint::ComponentHandle;

impl Ui {
    pub(super) fn save(&self, s: &State, event: &str) -> Result<()> {
        self.refresh_language(s)?;
        match event {
            "close" | "discard-drafts" => {
                if event == "discard-drafts" && s.get_confirm() != event {
                    return Ok(());
                }
                if s.get_save_failed() {
                    return Ok(());
                }
                if let Some(window) = self.window.upgrade() {
                    let dictionary = window.global::<Dictionary>();
                    let drafts = [dictionary.invoke_draft(0), dictionary.invoke_draft(1)];
                    if drafts.iter().any(|draft| draft.busy) {
                        bail!(tr!("Wait for dictionary changes to finish before closing."));
                    }
                    if event == "close"
                        && drafts
                            .iter()
                            .any(|draft| draft.editing && draft.entry != draft.original)
                    {
                        s.set_confirm("discard-drafts".into());
                        return Ok(());
                    }
                }
                s.set_confirm("".into());
                s.set_closing(true);
            }
            "saved" | "save-failed" => {
                s.set_saving(false);
                let Some(sent) = self.pending.take() else {
                    return Ok(());
                };
                if event == "save-failed" {
                    s.set_closing(false);
                    s.set_save_failed(true);
                    // Never display a failed protection request as active.
                    let last = self.saved.borrow();
                    if sent.privacy != last.privacy && s.get_privacy() == sent.privacy {
                        s.set_privacy(last.privacy);
                        s.set_notice(tr!("Privacy setting unchanged. Save failed.").into());
                    } else if !last.privacy && !sent.privacy && s.get_privacy() {
                        // A protection request may have arrived during the failed write.
                        drop(last);
                        return self.save(s, "autosave");
                    }
                    return Ok(());
                }
                self.saved.replace(sent);
            }
            _ => {}
        }
        let last = self.saved.borrow();
        let edited = read(s, self.draft.borrow().clone());
        let mut cfg = match edited {
            Ok(cfg) => {
                if event == "autosave"
                    && matches!(s.get_confirm().as_str(), "reset" | "discard-drafts")
                {
                    s.set_confirm("".into());
                    s.set_notice("".into());
                }
                s.set_save_failed(false);
                self.draft.replace(cfg.clone());
                cfg
            }
            Err(error) => {
                s.set_save_failed(true);
                s.set_save_error(error.to_string().into());
                s.set_closing(false);
                // A malformed editor must not block additional protection.
                if !s.get_privacy() || last.privacy {
                    return Ok(());
                }
                let mut protected = last.clone();
                protected.privacy = true;
                protected
            }
        };
        if self.pending.borrow().is_some() {
            return Ok(());
        }
        if *last == cfg {
            if s.get_closing()
                && let Some(w) = self.window.upgrade()
            {
                w.hide()?;
            }
            return Ok(());
        }
        // Apply privacy independently of potentially expensive dictionary loads.
        if cfg.privacy && !last.privacy {
            cfg = last.clone();
            cfg.privacy = true;
        }
        if cfg.privacy != last.privacy || !cfg.enabled {
            self.practice.replace(None);
            s.set_composed("".into());
            s.set_preedit_prefix("".into());
            s.set_choices(Default::default());
        }
        if cfg.mode != last.mode || self.practice.borrow().is_none() {
            s.set_practice_english(s.get_english());
        }
        s.set_saving(true);
        self.pending.replace(Some(cfg.clone()));
        self.send(Request::Configure(Box::new(cfg)), "save");
        Ok(())
    }

    pub(super) fn browse(&self, s: &State, kind: &str) -> Result<()> {
        if s.get_browsing() {
            return Ok(());
        }
        let (title, name) = match kind {
            "diagnostic" => (tr!("Export diagnostics"), "quills-report.txt"),
            "backup" => (tr!("Back up to"), "quills-backup"),
            "export" => (tr!("Export words"), "quills-words.tsv"),
            "restore" => (tr!("Open backup"), ""),
            "install" => (tr!("Choose dictionary"), ""),
            "import" => (tr!("Import words"), ""),
            _ => bail!(tr!("Unknown file operation")),
        };
        let mut cmd = tokio::process::Command::new("/usr/bin/zenity");
        // GTK parses command-line text in the locale's character set. A
        // minimal login session may otherwise reject a Chinese window title.
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .into_iter()
            .filter_map(|key| std::env::var(key).ok())
            .find(|value| !value.is_empty());
        if matches!(locale.as_deref(), None | Some("C" | "POSIX")) {
            cmd.env("LC_ALL", "C.UTF-8");
        }
        // Keep GTK's own controls in the same language as the dialog title.
        cmd.env("LANGUAGE", if s.get_en() { "en" } else { "zh_SG:zh_CN:zh" });
        cmd.kill_on_drop(true);
        cmd.args(["--file-selection", "--title", title]);
        if !name.is_empty() {
            cmd.args(["--save", "--filename", name]);
        }
        let page = s.get_page();
        let Some(window) = self.window.upgrade() else {
            return Ok(());
        };
        let tab = window.global::<Dictionary>().get_tab();
        let weak = self.window.clone();
        s.set_browsing(true);
        self.rt.spawn(async move {
            let output = cmd.output().await;
            let _ = weak.upgrade_in_event_loop(move |w| {
                let state = w.global::<State>();
                state.set_browsing(false);
                if state.get_page() != page || w.global::<Dictionary>().get_tab() != tab {
                    return;
                }
                if let Ok(out) = output {
                    if out.status.code() == Some(1) {
                        return;
                    }
                    if out.status.success()
                        && let Ok(value) = String::from_utf8(out.stdout)
                    {
                        state.set_file(value.trim_end_matches('\n').into());
                        return;
                    }
                }
                state.set_notice(tr!("File chooser unavailable. Enter the full path.").into());
            });
        });
        Ok(())
    }
}
