//! Pure input state and immutable linguistic resources. No bus, GUI or SQL handles.
mod collocations;
pub mod decoder;
pub mod dictionary;
pub mod fluency;
pub mod learning;
pub mod neural;
pub mod pinyin;
mod ranking;
pub mod session;
mod technical;

use crate::config::Config;
use anyhow::Result;
use dictionary::{LanguageModel, Lexicon};
use std::{path::Path, sync::Arc};

pub struct Resources {
    pub base: Lexicon,
    pub developer: Option<Lexicon>,
    pub domains: Vec<(String, Lexicon)>,
    pub model: Arc<LanguageModel>,
    pub reranker: Option<neural::Reranker>,
}

impl Resources {
    pub fn load(root: &Path, config: &Config) -> Result<Self> {
        let dict = root.join("dictionaries");
        let model = Arc::new(LanguageModel::open(&root.join("models/zh.qlm")).unwrap_or_default());
        let reranker = if config.rerank {
            neural::Reranker::open(&root.join("models/zh.qnn")).ok()
        } else {
            None
        };
        let mut base = Lexicon::open(&dict.join("base.qd"), config)?;
        if config.completion {
            base.index_completions();
        }
        Ok(Self {
            base,
            developer: Lexicon::developer(&dict.join("developer.qd"), config).ok(),
            domains: vec![],
            model,
            reranker,
        })
    }
}

#[derive(Clone)]
pub struct Snapshot {
    pub config: Arc<Config>,
    pub resources: Option<Arc<Resources>>,
    pub personal: Arc<learning::Personal>,
    pub revision: u64,
}

impl Snapshot {
    pub fn new(cfg: Config, resources: Option<Resources>) -> Self {
        Self {
            config: Arc::new(cfg),
            resources: resources.map(Arc::new),
            personal: Arc::default(),
            revision: 0,
        }
    }
}

#[cfg(test)]
pub fn fixture() -> Snapshot {
    static RES: std::sync::OnceLock<Snapshot> = std::sync::OnceLock::new();
    RES.get_or_init(|| {
        let cfg = Config::default();
        let res = Resources::load(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("resources")
                .as_path(),
            &cfg,
        )
        .unwrap();
        Snapshot::new(cfg, Some(res))
    })
    .clone()
}
