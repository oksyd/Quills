use crate::{
    config::Config,
    engine::{
        Resources,
        learning::{Preference, word_key},
        pinyin,
    },
    paths::AppPaths,
    platform,
    storage::{Phrase, Pref, Record, Request, Rows, Scope, Word},
};
use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand, ValueEnum};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Parser)]
#[command(
    name = "quills",
    version = concat!(env!("CARGO_PKG_VERSION"), " (dictionary v1, model v4, SQLite v1)"),
    about = "Quills · Offline Pinyin input method for IBus"
)]
pub struct Args {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Start the input method and local management service
    #[cfg(target_os = "linux")]
    Service,
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    UpdateCheck,
    /// Show directory locations and their sources without creating files
    Paths,
    /// Run read-only diagnostics
    Doctor,
    /// Open Settings
    #[cfg(target_os = "linux")]
    Settings,
    /// Show service status
    Status,
    /// Show the current configuration or apply a TOML file
    Config { file: Option<PathBuf> },
    /// Manage dictionaries, phrase shortcuts and candidate preferences
    Dict {
        #[command(subcommand)]
        command: Dict,
    },
    /// Back up live data to a new file
    Backup {
        file: PathBuf,
        #[arg(long, value_enum, default_value = "all")]
        scope: Scope,
    },
    /// Preview a restore or confirm it with --apply
    Restore {
        file: PathBuf,
        #[arg(long)]
        apply: bool,
    },
    /// Clear the selected local data and preserve existing backups
    Clear {
        #[arg(value_enum)]
        scope: Scope,
        #[arg(long)]
        apply: bool,
    },
    /// Manage encrypted sync (disabled by default)
    #[cfg(target_os = "linux")]
    Sync {
        #[command(subcommand)]
        command: Option<crate::sync::SyncCommand>,
    },
    /// Process corpora, compile dictionaries, train models and evaluate results
    #[cfg(feature = "tools")]
    Tools {
        #[command(subcommand)]
        command: crate::tools::Tools,
    },
}

#[derive(Clone, ValueEnum)]
pub enum PrefAction {
    Pin,
    Demote,
    Hide,
    Restore,
}

#[derive(Subcommand)]
pub enum Dict {
    /// List installed dictionaries and their status
    List,
    /// Preview Quills or Rime entries, or save valid entries with --apply
    Import {
        file: PathBuf,
        /// Read Quills JSON Lines or a Rime custom phrase table
        #[arg(long)]
        phrases: bool,
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        overwrite: bool,
    },
    /// Export personal words to UTF-8 TSV or phrases to JSON Lines
    Export {
        file: PathBuf,
        #[arg(long)]
        phrases: bool,
        #[arg(long)]
        overwrite: bool,
    },
    /// Search words, phrases and candidate preferences
    Search {
        #[arg(default_value = "")]
        query: String,
    },
    /// Add a word or edit an existing one by ID
    Add {
        text: String,
        py: String,
        #[arg(long, default_value_t = 1000)]
        weight: u32,
        #[arg(long, default_value = "")]
        note: String,
        #[arg(long)]
        id: Option<String>,
    },
    /// Add a phrase shortcut or edit an existing one by ID
    Phrase {
        code: String,
        text: String,
        #[arg(long, default_value_t = 0)]
        rank: u32,
        #[arg(long)]
        id: Option<String>,
    },
    /// Pin, demote, hide or restore a candidate for a specific input
    Prefer {
        input: String,
        text: String,
        py: String,
        action: PrefAction,
        #[arg(long, default_value = "full")]
        scheme: String,
        #[arg(long, default_value_t = 0)]
        order: u16,
    },
    /// Delete a personal entry by ID with --apply
    Delete {
        id: String,
        #[arg(long)]
        apply: bool,
    },
    /// Install a compiled domain dictionary
    Install { name: String, file: PathBuf },
    /// Remove a domain dictionary by name with --apply
    Remove {
        name: String,
        #[arg(long)]
        apply: bool,
    },
}

fn absolute(path: PathBuf) -> Result<PathBuf> {
    Ok(std::path::absolute(path)?)
}

impl Dict {
    fn request(self) -> Result<Request> {
        Ok(match self {
            Self::List => Request::List,
            Self::Import {
                file,
                apply,
                overwrite,
                phrases,
            } => Request::import(absolute(file)?, apply, overwrite, phrases),
            Self::Export {
                file,
                overwrite,
                phrases,
            } => Request::export(absolute(file)?, overwrite, phrases),
            Self::Search { query } => Request::Search {
                query,
                section: None,
            },
            Self::Add {
                text,
                py,
                weight,
                note,
                id,
            } => Request::Save(Record::Word(Word {
                text,
                py,
                weight,
                note,
                id: id.unwrap_or_default().trim_start_matches("w:").to_owned(),
            })),
            Self::Phrase {
                code,
                text,
                rank,
                id,
            } => Request::Save(Record::Phrase(Phrase {
                code,
                text,
                rank,
                id: id.unwrap_or_default().trim_start_matches("p:").to_owned(),
            })),
            Self::Prefer {
                input,
                text,
                py,
                action,
                scheme,
                order,
            } => Request::Save(Record::Pref(Pref {
                input,
                scheme,
                key: word_key(&text, &pinyin::reading(&text, &py)),
                state: match action {
                    PrefAction::Pin => Preference::Pin(order),
                    PrefAction::Demote => Preference::Demote,
                    PrefAction::Hide => Preference::Hide,
                    PrefAction::Restore => Preference::Normal,
                },
            })),
            Self::Delete { id, apply } => {
                ensure!(
                    apply,
                    "{}",
                    tr!("Use --apply to confirm deletion of the local entry")
                );
                Request::Delete { id }
            }
            Self::Install { name, file } => Request::InstallDomain {
                name,
                file: absolute(file)?,
            },
            Self::Remove { name, apply } => {
                ensure!(
                    apply,
                    "{}",
                    tr!("Use --apply to confirm removal of the domain dictionary")
                );
                Request::RemoveDomain { name }
            }
        })
    }
}

pub async fn run(command: Command, paths: AppPaths) -> Result<()> {
    let req = match command {
        Command::Paths => {
            println!("{}", paths.describe());
            return Ok(());
        }
        Command::Doctor => {
            println!("{}", doctor(&paths).await);
            return Ok(());
        }
        Command::Status => Request::Status,
        Command::Config { file: None } => {
            let (cfg, warning) = Config::load(&paths);
            if let Some(warning) = warning {
                eprintln!("{warning}");
            }
            print!("{}", toml::to_string_pretty(&cfg)?);
            return Ok(());
        }
        Command::Config { file: Some(file) } => Request::Configure(Box::new(Config::parse(
            &fs::read_to_string(file).context(tr!("Cannot read the configuration file"))?,
        )?)),
        #[cfg(target_os = "linux")]
        Command::Service => return platform::serve(paths).await,
        #[cfg(target_os = "linux")]
        Command::UpdateCheck => return crate::updates::background(&paths).await,
        #[cfg(target_os = "linux")]
        Command::Settings => unreachable!(),
        Command::Dict { command } => command.request()?,
        Command::Backup { file, scope } => Request::Backup {
            file: absolute(file)?,
            scope,
        },
        Command::Restore { file, apply } => Request::Restore {
            file: absolute(file)?,
            apply,
        },
        Command::Clear { scope, apply } => {
            if !apply {
                let label = match scope {
                    Scope::All => tr!("All personal data"),
                    Scope::Words => tr!("Words and phrases"),
                    Scope::Preferences => tr!("Candidate preferences"),
                    Scope::Learning => tr!("Learning history"),
                    Scope::Config => tr!("Configuration"),
                };
                println!(
                    "{}",
                    tf!(
                        "Local data to clear: {}. Backups and remote copies are not deleted directly. Sync propagates deletions when enabled. Use --apply to confirm.",
                        label
                    )
                );
                return Ok(());
            }
            if scope == Scope::Config {
                bail!(
                    "{}",
                    tr!("Use Settings to restore the default configuration")
                );
            }
            Request::Clear { scope }
        }
        #[cfg(target_os = "linux")]
        Command::Sync { command } => return crate::sync::run(command, &paths).await,
        #[cfg(feature = "tools")]
        Command::Tools { command } => return crate::tools::run(command, &paths),
    };
    let search = matches!(req, Request::Search { .. });
    let show_body = !matches!(
        req,
        Request::List
            | Request::Status
            | Request::Restore { .. }
            | Request::Import { .. }
            | Request::ImportPhrases { .. }
    );
    let preview = matches!(
        req,
        Request::Restore { apply: false, .. }
            | Request::Import { apply: false, .. }
            | Request::ImportPhrases { apply: false, .. }
    );
    let result = platform::request(&paths, req).await?;
    let suffix = if preview {
        tr!(". Preview only. Use --apply to confirm.")
    } else {
        ""
    };
    println!("{}{suffix}", result.message);
    if search {
        let rows: Rows = result.data()?;
        for w in rows.words {
            println!("w:{}\t{}\t{}\t{}\t{}", w.id, w.text, w.py, w.weight, w.note);
        }
        for p in rows.phrases {
            println!("p:{}\t{}\t{}\t{}", p.id, p.code, p.rank, p.text);
        }
        for p in rows.preferences {
            println!("{}\t{}\t{}\t{:?}", p.scheme, p.input, p.key, p.state);
        }
    } else if show_body && !result.body.is_empty() {
        println!("{}", result.body);
    }
    Ok(())
}

pub async fn doctor(paths: &AppPaths) -> String {
    let (cfg, warning) = Config::load(paths);
    let mut lines = vec![tf!(
        "Quills {} · Data format v1 · Supports up to LM v4",
        env!("CARGO_PKG_VERSION")
    )];
    #[cfg(target_os = "linux")]
    {
        let registration = platform::check_ibus().await;
        lines.push(
            match registration {
                Some(true) => tr!("IBus connected. Quills engine registered."),
                Some(false) => tr!("IBus connected. Quills is not registered. Sign in again."),
                None => tr!("IBus unavailable. Check your desktop session and input framework."),
            }
            .into(),
        );
        let component = paths
            .resource_dir
            .parent()
            .unwrap_or(Path::new("/usr/share"))
            .join("ibus/component/quills.xml");
        let present = fs::read_to_string(component)
            .is_ok_and(|xml| xml.contains("<name>quills</name>") && xml.contains("quills service"));
        if present {
            lines.push(
                tr!("IBus component installed. Sign in again if Quills is missing from your input sources.")
                .into(),
            );
        } else if registration != Some(true) {
            lines.push(
                tr!("IBus component missing. Install the Quills DEB package and sign in again.")
                    .into(),
            );
        }
        if ["GTK_IM_MODULE", "QT_IM_MODULE", "XMODIFIERS"]
            .iter()
            .any(|k| std::env::var(k).is_ok_and(|s| s.contains("fcitx")))
        {
            lines.push(tr!("Fcitx detected. Quills requires IBus. Switching may affect other input sources.").into());
        }
    }
    lines.push(warning.unwrap_or_else(|| {
        if paths.config().exists() {
            tr!("Configuration OK").into()
        } else {
            tr!("Using default settings").into()
        }
    }));
    let model_available = match Resources::load(&paths.resource_dir, &cfg) {
        Ok(r) => {
            let developer = if r.developer.is_some() {
                tr!("OK")
            } else {
                tr!("missing or damaged")
            };
            lines.push(tf!(
                "Base dictionary OK, {} entries · Developer dictionary {}",
                r.base.len(),
                developer
            ));
            if cfg.rerank && r.reranker.is_none() {
                lines.push(tr!("Reranker unavailable. Using base ranking.").into());
            }
            r.model.available()
        }
        Err(_) => {
            lines.push(
                tr!("Base dictionary missing or damaged. Keystrokes pass through unchanged. Reinstall the package.")
                .into(),
            );
            crate::engine::dictionary::LanguageModel::open(
                &paths.resource_dir.join("models/zh.qlm"),
            )
            .is_ok_and(|model| model.available())
        }
    };
    if !model_available {
        lines.push(tr!("Language model unavailable. Check models/zh.qlm.").into());
    }
    let data = match paths.data_dir.metadata() {
        Ok(m) if !m.is_dir() || m.permissions().readonly() => {
            tr!("Data directory is not writable")
        }
        Ok(_) if crate::storage::database::local_dir(&paths.data_dir).is_err() => {
            tr!("The data directory does not support WAL. Move your data to a local disk.")
        }
        Ok(_) if paths.database().try_exists().unwrap_or(true) => {
            // Reading the fixed header avoids opening SQLite or creating any
            // SHM / WAL files. Never infer schema version from an active WAL.
            use std::io::Read;
            let path = paths.database();
            let mut header = [0; 16];
            if path.is_symlink()
                || !path.is_file()
                || fs::File::open(path)
                    .and_then(|mut file| file.read_exact(&mut header))
                    .is_err()
                || &header != b"SQLite format 3\0"
            {
                tr!("Database unreadable or header damaged. Check backups.")
            } else {
                tr!("Personal database present")
            }
        }
        Ok(_) => tr!("Database not yet initialized"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            tr!("Data directory will be created on first use")
        }
        Err(_) => tr!("Data directory unreadable"),
    };
    lines.push(data.into());
    if paths.runtime_dir.is_none() {
        lines.push(
            tr!("No safe session directory. Using a private temporary directory as needed.").into(),
        );
    }
    lines.join("\n")
}
