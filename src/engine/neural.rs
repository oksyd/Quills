//! Local contextual comparison of homophones. Each job owns its response
//! channel, which expires before the corresponding candidate list is shown.
use super::{
    decoder::{Candidate, Kind},
    dictionary::{BOS, EOS, Table},
    pinyin::is_han,
};
use anyhow::{Result, ensure};
use std::{
    collections::HashMap,
    path::Path,
    sync::mpsc::{self, Receiver, SyncSender},
};

const MAGIC: &[u8; 8] = b"QUILLSNN";
const HIDDEN: usize = 24;
const OUTPUT: usize = 3;
type Vector = [f32; HIDDEN];

// Relative position, embedding channel, influence. The two immediate
// neighbours are directional. More distant characters share a topic vector.
const CONTEXT: [(isize, usize, f32); 6] = [
    (-3, 2, 0.3),
    (-2, 2, 0.5),
    (-1, 0, 1.),
    (1, 1, 1.),
    (2, 2, 0.5),
    (3, 2, 0.3),
];

#[derive(Default)]
struct Character {
    sound: u32,
    weights: [Vector; OUTPUT + 1],
}

struct Network {
    index: HashMap<char, usize>,
    chars: Vec<Character>,
}

impl Network {
    fn open(path: &Path) -> Result<Self> {
        let table = Table::open(path, MAGIC)?;
        ensure!(
            (2..=65536).contains(&table.count),
            "{}",
            tr!("Invalid reranker vocabulary size")
        );
        let mut chars = Vec::with_capacity(table.count + 1);
        let mut index = HashMap::with_capacity(table.count);
        chars.push(Character::default());
        for i in 0..table.count {
            let row = table.get(i);
            ensure!(
                row.len() == 8 + 4 * HIDDEN * (OUTPUT + 1),
                "{}",
                tr!("Invalid reranker model format")
            );
            let value = u32::from_le_bytes(row[0..4].try_into()?);
            let Some(c) = char::from_u32(value) else {
                anyhow::bail!("{}", tr!("Invalid reranker vocabulary"))
            };
            ensure!(
                (matches!(c, BOS | EOS) || is_han(c)) && index.insert(c, chars.len()).is_none(),
                "{}",
                tr!("Invalid reranker vocabulary")
            );
            let mut item = Character {
                sound: u32::from_le_bytes(row[4..8].try_into()?),
                ..Default::default()
            };
            for (w, bytes) in item
                .weights
                .iter_mut()
                .flatten()
                .zip(row[8..].as_chunks::<4>().0)
            {
                *w = f32::from_le_bytes(*bytes);
                ensure!(
                    w.is_finite() && w.abs() < 100.,
                    "{}",
                    tr!("Invalid reranker weight")
                );
            }
            chars.push(item);
        }
        ensure!(
            index.contains_key(&BOS) && index.contains_key(&EOS),
            "{}",
            tr!("Missing sentence boundary markers")
        );
        Ok(Self { index, chars })
    }

    fn encode(&self, text: &str) -> Vec<usize> {
        let mut ids = Vec::with_capacity(text.len() / 3 + 6);
        ids.extend([0, 0, self.index[&BOS]]);
        ids.extend(
            text.chars()
                .map(|c| self.index.get(&c).copied().unwrap_or(0)),
        );
        ids.extend([self.index[&EOS], 0, 0]);
        ids
    }

    fn hidden(&self, ids: &[usize], pos: usize) -> Vector {
        let mut result = [0.; HIDDEN];
        for (offset, channel, scale) in CONTEXT {
            let id = ids[pos.wrapping_add_signed(offset)];
            for (unit, weight) in result.iter_mut().zip(&self.chars[id].weights[channel]) {
                *unit += scale * weight;
            }
        }
        result.map(f32::tanh)
    }

    // Only compare a substitution in the very same context. Do not let
    // a different segmentation or an unknown reading affect the order.
    fn compare(&self, original: &[usize], candidate: &str) -> f32 {
        let ids = self.encode(candidate);
        if original.len() != ids.len() {
            return 0.;
        }
        let mut diff = original
            .iter()
            .zip(&ids)
            .enumerate()
            .filter(|(_, (a, b))| a != b);
        let Some((pos, (&a, &b))) = diff.next() else {
            return 0.;
        };
        if diff.next().is_some()
            || self.chars[a].sound == 0
            || self.chars[a].sound != self.chars[b].sound
        {
            return 0.;
        }
        let h = self.hidden(original, pos);
        // A contextual tie-break must not overwhelm lexical preferences.
        self.margin(&h, b, a).clamp(-2., 2.) * 0.5
    }

    fn margin(&self, h: &Vector, positive: usize, negative: usize) -> f32 {
        let a = &self.chars[positive].weights[OUTPUT];
        let b = &self.chars[negative].weights[OUTPUT];
        h.iter().enumerate().map(|(i, x)| x * (a[i] - b[i])).sum()
    }
}

#[cfg(feature = "tools")]
pub fn train(lines: &[String], readings: &std::collections::BTreeMap<String, String>) -> Vec<u8> {
    use std::collections::BTreeMap;
    let mut counts = BTreeMap::<char, usize>::new();
    for c in lines
        .iter()
        .flat_map(|line| line.chars())
        .filter(|c| is_han(*c))
    {
        *counts.entry(c).or_default() += 1;
    }
    let mut seed = 0x3193_5705_u32;
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    let mut network = Network {
        index: HashMap::new(),
        chars: vec![Character::default()],
    };
    let mut groups = BTreeMap::new();
    let mut pool = vec![Vec::new()];
    counts.insert(BOS, 0);
    counts.insert(EOS, 0);
    let mut alphabet = Vec::new();
    for (c, count) in counts {
        if count < 4 && !matches!(c, BOS | EOS) {
            continue;
        }
        let id = network.chars.len();
        let sound = readings.get(&c.to_string()).map_or(0, |reading| {
            let sound = *groups.entry(reading).or_insert_with(|| {
                pool.push(Vec::new());
                pool.len() - 1
            });
            pool[sound].extend(std::iter::repeat_n(id, count));
            sound as u32
        });
        let weights = std::array::from_fn(|_| {
            std::array::from_fn(|_| (random() as f32 / u32::MAX as f32 - 0.5) * 0.1)
        });
        network.index.insert(c, id);
        network.chars.push(Character { sound, weights });
        alphabet.push(c);
    }
    let spans: Vec<_> = lines
        .iter()
        .flat_map(|line| line.split(|c| !is_han(c)))
        .filter(|s| s.len() >= 6)
        .map(|text| network.encode(text))
        .collect();
    // Pairwise logistic training. Draw negatives from the same reading
    // with their natural frequency to avoid re-learning unigram priors.
    for rate in [0.08, 0.06, 0.04, 0.03, 0.025, 0.02, 0.015, 0.01] {
        for ids in &spans {
            for pos in 3..ids.len() - 3 {
                let yes = ids[pos];
                let alternatives = &pool[network.chars[yes].sound as usize];
                if alternatives.is_empty() {
                    continue;
                }
                let no = alternatives[random() as usize % alternatives.len()];
                if no == yes {
                    continue;
                }
                let h = network.hidden(ids, pos);
                let step = rate / (1. + network.margin(&h, yes, no).exp());
                let mut gradient = [0.; HIDDEN];
                for (i, &x) in h.iter().enumerate() {
                    gradient[i] = step
                        * (1. - x * x)
                        * (network.chars[yes].weights[OUTPUT][i]
                            - network.chars[no].weights[OUTPUT][i]);
                    network.chars[yes].weights[OUTPUT][i] += step * x;
                    network.chars[no].weights[OUTPUT][i] -= step * x;
                }
                for (offset, ch, scale) in CONTEXT {
                    let id = ids[pos.wrapping_add_signed(offset)];
                    if id == 0 {
                        continue;
                    }
                    for (weight, g) in network.chars[id].weights[ch].iter_mut().zip(&gradient) {
                        *weight += scale * g;
                    }
                }
            }
        }
    }
    super::dictionary::encode(
        MAGIC,
        alphabet.iter().map(|&c| {
            let item = &network.chars[network.index[&c]];
            let mut row = (c as u32).to_le_bytes().to_vec();
            row.extend(item.sound.to_le_bytes());
            row.extend(item.weights.iter().flatten().flat_map(|w| w.to_le_bytes()));
            row
        }),
    )
}

type Response = Vec<(usize, f32)>;
struct Job {
    spans: Vec<(usize, String)>,
    reply: SyncSender<Response>,
}
pub struct Reranker(SyncSender<Job>);

#[cfg(feature = "tools")]
pub mod metrics {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SUBMITTED: AtomicUsize = AtomicUsize::new(0);
    static READY: AtomicUsize = AtomicUsize::new(0);
    pub fn submitted() {
        SUBMITTED.fetch_add(1, Ordering::Relaxed);
    }
    pub fn ready() {
        READY.fetch_add(1, Ordering::Relaxed);
    }
    pub fn counts() -> (usize, usize) {
        (
            SUBMITTED.load(Ordering::Relaxed),
            READY.load(Ordering::Relaxed),
        )
    }
}

// The optional model was trained on conversations. Require a first- or
// second-person reference or a conversational particle before using it.
pub(super) fn conversational(text: &str) -> bool {
    text.contains([
        '我', '你', '您', '咱', '吗', '呢', '吧', '啊', '呀', '啦', '嘛', '呗', '哦',
    ])
}

impl Reranker {
    pub fn open(path: &Path) -> Result<Self> {
        let network = Network::open(path)?;
        let (tx, rx) = mpsc::sync_channel::<Job>(1);
        std::thread::Builder::new()
            .name("quills-rerank".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let original = network.encode(&job.spans[0].1);
                    let scores = job
                        .spans
                        .into_iter()
                        .map(|(i, text)| (i, network.compare(&original, &text)))
                        .collect();
                    let _ = job.reply.try_send(scores);
                }
            })?;
        Ok(Self(tx))
    }

    pub fn submit(&self, items: &[Candidate]) -> Option<Receiver<Response>> {
        let top = items.first()?;
        if top.kind != Kind::Exact
            || top.score >= 200.
            || !(3..=64).contains(&top.text.chars().count())
            || !top.text.chars().all(is_han)
        {
            return None;
        }
        let spans: Vec<_> = items
            .iter()
            .take(12)
            .enumerate()
            .filter(|(i, c)| {
                *i == 0
                    || (c.kind == Kind::Exact
                        && c.score < 200.
                        && c.text.chars().all(is_han)
                        && c.text.chars().count() == top.text.chars().count()
                        && {
                            // Context alone cannot identify the referent of ta.
                            let mut diff =
                                c.text.chars().zip(top.text.chars()).filter(|(a, b)| a != b);
                            diff.next().is_some_and(|(a, b)| {
                                !"他她它".contains(a) && !"他她它".contains(b)
                            }) && diff.next().is_none()
                        })
            })
            .map(|(i, c)| (i, c.text.clone()))
            .collect();
        if spans.len() < 2 {
            return None;
        }
        let (send, receive) = mpsc::sync_channel(1);
        self.0.try_send(Job { spans, reply: send }).ok()?;
        #[cfg(feature = "tools")]
        metrics::submitted();
        Some(receive)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Config, engine::Resources};
    use std::fs;

    #[test]
    fn dialogue_gate_preserves_ambiguous_pronouns() {
        assert!(conversational("你今天有时间吗"));
        assert!(!conversational("经济增长速度放缓"));
        let (tx, rx) = mpsc::sync_channel(1);
        let net = Reranker(tx);
        let items = ["我看到他了", "我看到她了", "我看到它了", "我看倒他了"].map(|s| Candidate {
            text: s.into(),
            end: 15,
            kind: Kind::Exact,
            keys: vec![],
            score: 0.,
            topics: 0,
            composition_cost: 0.,
            fluency: None,
        });
        assert!(net.submit(&items[..3]).is_none());
        let _pending = net.submit(&items).unwrap();
        assert_eq!(rx.recv().unwrap().spans.len(), 2);
    }

    #[test]
    fn corrupt_or_disabled_model_leaves_base_available() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        assert!(
            crate::engine::fixture()
                .resources
                .unwrap()
                .reranker
                .is_none()
        );
        let tmp = tempfile::tempdir().unwrap();
        for sub in ["dictionaries", "models"] {
            fs::create_dir(tmp.path().join(sub)).unwrap();
        }
        let base = "dictionaries/base.qd";
        fs::copy(root.join(base), tmp.path().join(base)).unwrap();
        let nn = "models/zh.qnn";
        assert!(Network::open(&root.join(nn)).is_ok());
        let mut bytes = fs::read(root.join(nn)).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(tmp.path().join(nn), bytes).unwrap();
        let cfg = Config {
            rerank: true,
            ..Config::default()
        };
        let res = Resources::load(tmp.path(), &cfg).unwrap();
        assert!(res.reranker.is_none());
        assert!(res.base.codes.contains_key("nihao"));
    }

    #[test]
    fn contextual_comparison_only_scores_an_alternative_reading_match() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let net = Network::open(&root.join("models/zh.qnn")).unwrap();
        let original = net.encode("他来了");
        assert_eq!(net.compare(&original, "他来"), 0.);
        assert_eq!(net.compare(&original, "我来了"), 0.);
        assert_eq!(net.compare(&original, "她走了"), 0.);
        let change = net.compare(&original, "她来了");
        assert!(change.abs() > 0. && change.abs() <= 1.);
        assert_eq!(change, -net.compare(&net.encode("她来了"), "他来了"));
    }
    #[test]
    fn busy_and_expired_requests_cannot_change_published_results() {
        let (tx, rx) = mpsc::sync_channel(1);
        let net = Reranker(tx);
        let items = ["第一种", "第二种", "第三种"].map(|s| Candidate {
            text: s.into(),
            end: 5,
            kind: Kind::Exact,
            keys: vec![],
            score: 0.,
            topics: 0,
            composition_cost: 0.,
            fluency: None,
        });
        let old = net.submit(&items).unwrap();
        assert!(net.submit(&items).is_none());
        assert!(old.try_recv().is_err());
        drop(old);
        let job = rx.recv().unwrap();
        let current = net.submit(&items).unwrap();
        assert!(job.reply.try_send(vec![(1, 1.)]).is_err());
        assert!(current.try_recv().is_err());
        assert!(rx.recv().unwrap().reply.try_send(vec![(2, 1.)]).is_ok());
        assert_eq!(current.try_recv().unwrap(), vec![(2, 1.)]);
    }
}
