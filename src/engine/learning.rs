use super::{dictionary::Lexicon, pinyin};
use crate::config::{Config, Scheme};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc};

pub fn word_key(text: &str, py: &str) -> String {
    format!("{text}\t{py}")
}

// Only these counters can create a searchable word. A deleted manual word
// must never come back just because its ordinary usage counter survived.
pub(crate) const JOINED: &str = "joined\t";

pub(super) fn joined_key(key: &str) -> String {
    format!("{JOINED}{key}")
}

fn joined_codes(key: &str, cfg: &Config) -> Option<Vec<String>> {
    let (word, py) = key.strip_prefix(JOINED)?.split_once('\t')?;
    let n = word.chars().count();
    if !(2..=4).contains(&n) || !word.chars().all(pinyin::is_han) || py.split(' ').count() != n {
        return None;
    }
    // At most 16 full/initial combinations, computed once per new word.
    let mut codes = vec![String::new()];
    for syl in py.split(' ') {
        if !(1..=6).contains(&syl.len()) || !syl.bytes().all(|b| b.is_ascii_lowercase()) {
            return None;
        }
        let spelling = pinyin::double(syl, cfg);
        let count = codes.len();
        for i in 0..count {
            if cfg.scheme == Scheme::Full && syl.len() > 1 {
                codes.push(format!("{}{}", codes[i], &syl[..1]));
            }
            codes[i].push_str(&spelling);
        }
    }
    codes.sort_unstable();
    codes.dedup();
    Some(codes)
}

pub fn preference_key(scheme: &str, input: &str, key: &str) -> String {
    format!("{scheme}\t{input}\t{key}")
}

#[derive(Debug, Default, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Stat {
    pub count: u64,
    pub last: u64,
}

impl Stat {
    pub fn bonus(self, now: u64) -> f32 {
        let age = now.saturating_sub(self.last) as f32 / 86400.0;
        (self.count as f32).ln_1p().min(5.) * (1.0 + 5.0 / (1.0 + age / 14.0))
    }
}

#[derive(Debug, Default, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Preference {
    #[default]
    Normal,
    Pin(u16),
    Demote,
    Hide,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RankChange {
    pub scheme: Scheme,
    pub input: String,
    pub key: String,
    pub before: Preference,
    pub after: Preference,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CandidateEdit {
    AddWord { text: String, py: String },
    Rank(RankChange),
    Forget(String),
    RestoreWord(String, Stat),
}

// Snapshots can stay alive for the entire composition in several windows.
// A confirmation copies only the buckets containing the selected words.
const BUCKETS: usize = 128;

#[derive(Clone)]
pub struct StatIndex {
    entries: [Arc<HashMap<String, Stat>>; BUCKETS],
    joined: Arc<HashMap<String, Vec<Arc<str>>>>,
}

impl Default for StatIndex {
    fn default() -> Self {
        Self {
            entries: std::array::from_fn(|_| Arc::default()),
            joined: Arc::default(),
        }
    }
}

impl StatIndex {
    fn bucket(key: &str) -> usize {
        crc32fast::hash(key.as_bytes()) as usize % BUCKETS
    }
    pub fn get(&self, key: &str) -> Option<&Stat> {
        self.entries[Self::bucket(key)].get(key)
    }
    pub fn set(&mut self, key: String, stat: Stat, cfg: &Config) {
        if key.starts_with(JOINED) && self.get(&key).is_none() {
            self.index_word(&key, cfg);
        }
        Arc::make_mut(&mut self.entries[Self::bucket(&key)]).insert(key, stat);
    }
    fn index_word(&mut self, key: &str, cfg: &Config) {
        if let Some(codes) = joined_codes(key, cfg) {
            let index = Arc::make_mut(&mut self.joined);
            let word: Arc<str> = key[JOINED.len()..].into();
            for code in codes {
                index.entry(code).or_default().push(word.clone());
            }
        }
    }
    pub fn reindex(&mut self, cfg: &Config) {
        if self.joined.is_empty() {
            return;
        }
        self.joined = Arc::default();
        for bucket in self.entries.clone() {
            for key in bucket.keys().filter(|k| k.starts_with(JOINED)) {
                self.index_word(key, cfg);
            }
        }
    }
    pub(super) fn words(&self, code: &str) -> impl Iterator<Item = (&Arc<str>, Stat)> {
        self.joined
            .get(code)
            .into_iter()
            .flatten()
            .filter_map(|word| Some((word, *self.get(&joined_key(word))?)))
    }
    pub(super) fn usage_key(&self, key: &str) -> String {
        if !self.joined.is_empty() {
            let joined = joined_key(key);
            if self.get(&joined).is_some() {
                return joined;
            }
        }
        key.into()
    }
    /// New confirmations can arrive while the writer deletes an old count.
    /// Keep those events and their timestamp in the live snapshot.
    pub fn forget(&mut self, key: &str, count: u64) {
        let bucket = Arc::make_mut(&mut self.entries[Self::bucket(key)]);
        if let Some(stat) = bucket.get_mut(key) {
            stat.count = stat.count.saturating_sub(count);
            if stat.count == 0 {
                bucket.remove(key);
                if let Some(word) = key.strip_prefix(JOINED) {
                    Arc::make_mut(&mut self.joined).retain(|_, words| {
                        words.retain(|w| w.as_ref() != word);
                        !words.is_empty()
                    });
                }
            }
        }
    }
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.iter().map(|b| b.len()).sum()
    }
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.entries.iter().all(|b| b.is_empty())
    }
}

#[cfg(test)]
impl std::ops::Index<&str> for StatIndex {
    type Output = Stat;
    fn index(&self, key: &str) -> &Stat {
        self.get(key).unwrap()
    }
}

#[derive(Default, Clone)]
pub struct Personal {
    pub words: Arc<Lexicon>,
    /// Trigger codes are literal, independent of the active pinyin scheme.
    pub phrases: Arc<HashMap<String, Vec<String>>>,
    pub stats: StatIndex,
    pub prefs: Arc<HashMap<String, Preference>>,
    pub generation: u64,
}

impl Personal {
    pub fn learn(&mut self, keys: &[String], now: u64, cfg: &Config) {
        for key in keys {
            let mut stat = self.stats.get(key).copied().unwrap_or_default();
            stat.count = stat.count.saturating_add(1);
            stat.last = stat.last.max(now);
            self.stats.set(key.clone(), stat, cfg);
        }
    }
}

#[cfg(test)]
#[test]
fn learned_spellings_follow_the_scheme_without_reviving_deleted_entries() {
    let mut cfg = Config::default();
    let mut data = Personal::default();
    let word = "joined\t星芽\txing ya";
    data.learn(
        &[
            word.into(),
            "星语\txing yu".into(),
            "joined\t星\txing".into(),
        ],
        1,
        &cfg,
    );
    assert_eq!(data.stats.words("xy").count(), 1);
    assert_eq!(data.stats.words("xing").count(), 0);
    let old = data.stats.clone();
    cfg.scheme = Scheme::Xiaohe;
    data.stats.reindex(&cfg);
    let code = pinyin::double("xing", &cfg) + &pinyin::double("ya", &cfg);
    assert_eq!(data.stats.words(&code).count(), 1);
    assert_eq!(data.stats.words("xy").count(), 0);
    data.learn(&[word.into()], 2, &cfg);
    data.stats.forget(word, 1);
    assert_eq!(
        data.stats.words(&code).next().unwrap().1,
        Stat { count: 1, last: 2 }
    );
    data.stats.forget(word, 1);
    assert_eq!(data.stats.words(&code).count(), 0);
    assert_eq!(old.words("xy").count(), 1);
}
