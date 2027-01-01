use super::dictionary::Lexicon;
use crate::config::Scheme;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc};

pub fn word_key(text: &str, py: &str) -> String {
    format!("{text}\t{py}")
}

pub fn preference_key(scheme: &str, input: &str, key: &str) -> String {
    format!("{scheme}\t{input}\t{key}")
}

#[derive(Debug, Default, Copy, Clone, Serialize, Deserialize, PartialEq)]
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
    Rank(RankChange),
    Forget(String),
}

// Snapshots can stay alive for the entire composition in several windows.
// A confirmation copies only the buckets containing the selected words.
const BUCKETS: usize = 128;

#[derive(Clone)]
pub struct StatIndex([Arc<HashMap<String, Stat>>; BUCKETS]);

impl Default for StatIndex {
    fn default() -> Self {
        Self(std::array::from_fn(|_| Arc::default()))
    }
}

impl StatIndex {
    fn bucket(key: &str) -> usize {
        crc32fast::hash(key.as_bytes()) as usize % BUCKETS
    }
    pub fn get(&self, key: &str) -> Option<&Stat> {
        self.0[Self::bucket(key)].get(key)
    }
    pub fn set(&mut self, key: String, stat: Stat) {
        Arc::make_mut(&mut self.0[Self::bucket(&key)]).insert(key, stat);
    }
    /// New confirmations can arrive while the writer deletes an old count.
    /// Keep those events and their timestamp in the live snapshot.
    pub fn forget(&mut self, key: &str, count: u64) {
        let bucket = Arc::make_mut(&mut self.0[Self::bucket(key)]);
        if let Some(stat) = bucket.get_mut(key) {
            stat.count = stat.count.saturating_sub(count);
            if stat.count == 0 {
                bucket.remove(key);
            }
        }
    }
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.0.iter().map(|b| b.len()).sum()
    }
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|b| b.is_empty())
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
    pub fn learn(&mut self, keys: &[String], now: u64) {
        for key in keys {
            let mut stat = self.stats.get(key).copied().unwrap_or_default();
            stat.count = stat.count.saturating_add(1);
            stat.last = stat.last.max(now);
            self.stats.set(key.clone(), stat);
        }
    }
}
