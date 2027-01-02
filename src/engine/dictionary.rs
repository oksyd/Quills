use anyhow::{Context, Result, ensure};
use memmap2::Mmap;
use std::{collections::HashMap, fs::File, ops::Deref, path::Path};

use super::pinyin;
use crate::config::{Config, Scheme};

pub const VERSION: u32 = 1;
const HEADER: usize = 24;
pub const LEXICON: &[u8; 8] = b"QUILLSQD";
pub const MODEL: &[u8; 8] = b"QUILLSLM";
pub const BLOCK_MODEL: &[u8; 8] = b"QUILLSG2";
pub const PACKED_MODEL: &[u8; 8] = b"QUILLSG3";
const DELTA_MODEL: &[u8; 8] = b"QUILLSG4";
const BLOCK_SIZE: usize = 16;
const MAX_FILE: usize = 256 << 20;
const MAX_RECORDS: usize = 2_000_000;
const SUFFIX: u32 = 0x00ff_ffff;
const LARGE: u16 = 1 << 15;
pub const BOS: char = '\u{2}';
pub const EOS: char = '\u{3}';

fn u32_at(data: &[u8], p: usize) -> u32 {
    u32::from_le_bytes(data[p..p + 4].try_into().unwrap())
}

fn table_crc(bytes: &[u8]) -> u32 {
    let mut crc = crc32fast::Hasher::new();
    if &bytes[..8] == DELTA_MODEL {
        crc.update(&bytes[..20]);
    }
    crc.update(&bytes[HEADER..]);
    crc.finalize()
}

enum Data {
    Mapped(Mmap),
    Owned(Vec<u8>),
}

impl Deref for Data {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Self::Mapped(m) => m,
            Self::Owned(b) => b,
        }
    }
}

/// File layout: magic, format, record count, total size, CRC, absolute
/// offsets (including an end sentinel), then variable length records.
pub(super) struct Table {
    data: Data,
    pub(super) count: usize,
}

impl Table {
    pub(super) fn open(path: &Path, magic: &[u8; 8]) -> Result<Self> {
        let file = File::open(path).with_context(|| tf!("Cannot read {}", path.display()))?;
        ensure!(
            file.metadata()?.len() <= MAX_FILE as u64,
            "{}",
            tr!("Resource file is too large")
        );
        // SAFETY: installed resources are immutable. Upgrades always publish
        // a new inode by rename, never truncate a live mapping.
        let map = unsafe { Mmap::map(&file)? };
        Self::verify(Data::Mapped(map), magic)
    }
    fn verify(data: Data, magic: &[u8; 8]) -> Result<Self> {
        ensure!(
            data.len() >= HEADER
                && (&data[..8] == magic
                    || (magic == MODEL
                        && [BLOCK_MODEL, PACKED_MODEL, DELTA_MODEL]
                            .iter()
                            .any(|&format| &data[..8] == format)))
                && u32_at(&data, 8) == VERSION,
            "{}",
            tr!("Unknown resource format")
        );
        let count = u32_at(&data, 12) as usize;
        ensure!(
            count <= MAX_RECORDS
                && HEADER + (count + 1) * 4 <= data.len()
                && u32_at(&data, 16) as usize == data.len(),
            "{}",
            tr!("Invalid resource length")
        );
        ensure!(
            table_crc(&data) == u32_at(&data, 20),
            "{}",
            tr!("Resource checksum mismatch")
        );
        let mut end = HEADER + (count + 1) * 4;
        for i in 0..=count {
            let offset = u32_at(&data, HEADER + i * 4) as usize;
            ensure!(
                offset >= end && offset <= data.len() && (i != 0 || offset == end),
                "{}",
                tr!("Invalid resource offset")
            );
            end = offset;
        }
        ensure!(end == data.len(), "{}", tr!("Truncated resource"));
        Ok(Self { data, count })
    }
    pub(super) fn get(&self, i: usize) -> &[u8] {
        let p = HEADER + i * 4;
        &self.data[u32_at(&self.data, p) as usize..u32_at(&self.data, p + 4) as usize]
    }
}

pub fn encode(magic: &[u8; 8], records: impl ExactSizeIterator<Item = Vec<u8>>) -> Vec<u8> {
    let count = records.len();
    let mut out = vec![0; HEADER + (count + 1) * 4];
    out[..8].copy_from_slice(magic);
    out[8..12].copy_from_slice(&VERSION.to_le_bytes());
    out[12..16].copy_from_slice(&(count as u32).to_le_bytes());
    for (i, record) in records.chain(std::iter::once(Vec::new())).enumerate() {
        let offset = (out.len() as u32).to_le_bytes();
        out[HEADER + i * 4..HEADER + i * 4 + 4].copy_from_slice(&offset);
        out.extend(record);
    }
    let len = out.len() as u32;
    out[16..20].copy_from_slice(&len.to_le_bytes());
    let checksum = table_crc(&out);
    out[20..24].copy_from_slice(&checksum.to_le_bytes());
    out
}

/// A G3 block starts with a 40-bit key prefix and a 24-bit row count.
/// Each sorted row stores a 24-bit suffix and a 16-bit count or tagged
/// index into the block's trailing u32 counts. All fields are little endian.
#[cfg(all(test, feature = "tools"))]
fn pack_counts_v3(rows: &std::collections::BTreeMap<u64, u32>) -> Result<Vec<u8>> {
    ensure!(rows.len() <= MAX_FILE / 5, "{}", tr!("Model is too large"));
    if let Some(unit) = rows.get(&0) {
        ensure!((1..=65536).contains(unit), "{}", tr!("Invalid count scale"));
    }
    // Only retain block lengths across passes. The second pass emits one
    // block at a time, without copying the entire n-gram map into a vector.
    let mut lengths = Vec::<u32>::new();
    let mut previous = None;
    let mut large = 0;
    let mut size = HEADER + 4 + rows.len() * 5;
    for (&key, &count) in rows {
        if previous != Some(key >> 24) {
            ensure!(
                lengths.len() < MAX_RECORDS,
                "{}",
                tr!("Too many model blocks")
            );
            lengths.push(0);
            previous = Some(key >> 24);
            large = 0;
            size += 12; // absolute offset and block header
        }
        let length = lengths
            .last_mut()
            .with_context(|| tr!("Missing model block"))?;
        *length += 1;
        ensure!(*length <= SUFFIX, "{}", tr!("Model block is too long"));
        if count >= u32::from(LARGE) {
            large += 1;
            ensure!(
                large <= u32::from(LARGE),
                "{}",
                tr!("Too many large counts in the model block")
            );
            size += 4;
        }
    }
    ensure!(size <= MAX_FILE, "{}", tr!("Model is too large"));
    let mut iter = rows.iter();
    let blocks = lengths.into_iter().map(|length| {
        let end = 8 + length as usize * 5;
        let mut block = vec![0; end];
        block[5..8].copy_from_slice(&length.to_le_bytes()[..3]);
        for (i, (&key, &count)) in iter.by_ref().take(length as usize).enumerate() {
            let bytes = key.to_le_bytes();
            if i == 0 {
                block[..5].copy_from_slice(&bytes[3..]);
            }
            let code = if count < u32::from(LARGE) {
                count as u16
            } else {
                let index = (block.len() - end) / 4;
                block.extend_from_slice(&count.to_le_bytes());
                LARGE | index as u16
            };
            let pos = 8 + i * 5;
            block[pos..pos + 3].copy_from_slice(&bytes[..3]);
            block[pos + 3..pos + 5].copy_from_slice(&code.to_le_bytes());
        }
        block
    });
    Ok(encode(PACKED_MODEL, blocks))
}

// G4 records are small runs of increasing keys within a single index
// bucket. Store an absolute first key for binary search, then the first
// count and alternating key differences and counts as unsigned LEB128.
// Counts and keys remain exact, including non-BMP words and metadata.
#[cfg(feature = "tools")]
pub fn pack_counts(rows: &std::collections::BTreeMap<u64, u32>) -> Result<Vec<u8>> {
    fn push(out: &mut Vec<u8>, mut value: u64) {
        while value >= 128 {
            out.push(value as u8 | 128);
            value >>= 7;
        }
        out.push(value as u8);
    }
    if let Some(unit) = rows.get(&0) {
        ensure!((1..=65536).contains(unit), "{}", tr!("Invalid count scale"));
    }
    let mut lengths = Vec::<u8>::new();
    let mut previous = None;
    let mut previous_key = 0;
    let width = |n: u64| (64 - n.leading_zeros()).max(1).div_ceil(7) as usize;
    let mut size = HEADER + 4;
    for (&key, &value) in rows {
        let bucket = LanguageModel::bucket(key);
        if previous != Some(bucket) || lengths.last() == Some(&(BLOCK_SIZE as u8)) {
            ensure!(
                lengths.len() < MAX_RECORDS,
                "{}",
                tr!("Too many model blocks")
            );
            lengths.push(0);
            previous = Some(bucket);
            size += 12;
        } else {
            size += width(key - previous_key);
        }
        previous_key = key;
        size += width(value.into());
        ensure!(size <= MAX_FILE, "{}", tr!("Model is too large"));
        *lengths.last_mut().unwrap() += 1;
    }
    let mut entries = rows.iter();
    let data = encode(
        DELTA_MODEL,
        lengths.into_iter().map(|len| {
            let len = usize::from(len);
            let (&first, &n) = entries.next().unwrap();
            let mut block = Vec::with_capacity(8 + len * 5);
            block.extend_from_slice(&first.to_le_bytes());
            push(&mut block, n.into());
            let mut last = first;
            for (&key, &value) in entries.by_ref().take(len - 1) {
                push(&mut block, key - last);
                push(&mut block, value.into());
                last = key;
            }
            block
        }),
    );
    debug_assert_eq!(data.len(), size);
    Ok(data)
}

#[inline]
fn number(bytes: &mut &[u8]) -> Option<u64> {
    let (&head, rest) = bytes.split_first()?;
    *bytes = rest;
    if head < 128 {
        return Some(head.into());
    }
    let mut n = u64::from(head & 127);
    for shift in (7..64).step_by(7) {
        let (&next, rest) = bytes.split_first()?;
        *bytes = rest;
        if shift == 63 && next > 1 {
            return None;
        }
        n |= u64::from(next & 127) << shift;
        if next < 128 {
            return (next != 0).then_some(n);
        }
    }
    None
}

fn validate_run(
    first: u64,
    mut data: &[u8],
    mut observe: impl FnMut(u64, u32) -> Result<()>,
) -> Result<u64> {
    let mut key = first;
    for _ in 0..BLOCK_SIZE {
        let n = number(&mut data)
            .and_then(|v| v.try_into().ok())
            .with_context(|| tr!("Invalid model count"))?;
        observe(key, n)?;
        if data.is_empty() {
            return Ok(key);
        }
        let step = number(&mut data).with_context(|| tr!("Truncated model key"))?;
        key = key
            .checked_add(step)
            .with_context(|| tr!("Model key overflow"))?;
        ensure!(
            step != 0 && LanguageModel::bucket(first) == LanguageModel::bucket(key),
            "{}",
            tr!("Invalid model block index")
        );
    }
    anyhow::bail!("{}", tr!("Model block is too long"))
}

#[derive(Debug, Copy, Clone)]
pub struct Entry<'a> {
    pub text: &'a str,
    pub traditional: &'a str,
    pub py: &'a str,
    pub weight: u32,
}

impl<'a> Entry<'a> {
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = self.weight.to_le_bytes().to_vec();
        bytes.extend_from_slice(
            format!("{}\t{}\t{}", self.py, self.text, self.traditional).as_bytes(),
        );
        bytes
    }
    fn read(bytes: &'a [u8]) -> Option<Self> {
        let mut fields = std::str::from_utf8(bytes.get(4..)?).ok()?.split('\t');
        let entry = Self {
            py: fields.next()?,
            text: fields.next()?,
            traditional: fields.next()?,
            weight: u32_at(bytes, 0),
        };
        fields.next().is_none().then_some(entry)
    }
    pub fn shown(&self, trad: bool) -> &'a str {
        if trad && !self.traditional.is_empty() {
            self.traditional
        } else {
            self.text
        }
    }
}

/// Suggest complete readings for the personal word editor. Scan the compact
/// installed table on demand, without adding a reverse index to the engine.
pub(crate) fn readings(path: &Path, word: &str) -> Result<Vec<String>> {
    if word.is_empty() || word.len() > 256 || !word.chars().all(pinyin::is_han) {
        return Ok(vec![]);
    }
    let table = Table::open(path, LEXICON)?;
    let mut parts = HashMap::<&str, Vec<(&str, u32)>>::new();
    for i in 0..table.count {
        let entry = Entry::read(table.get(i)).context(tr!("Invalid dictionary record"))?;
        for text in [entry.text, entry.traditional] {
            if !text.is_empty()
                && text.len() <= word.len()
                && word.contains(text)
                && text.chars().count() == entry.py.split(' ').count()
            {
                parts
                    .entry(text)
                    .or_default()
                    .push((entry.py, entry.weight));
            }
        }
    }
    // Prefer a whole word over a chain of characters, then use frequency.
    // Bound each prefix so a long string of polyphones cannot grow exponentially.
    let mut paths = vec![Vec::new(); word.len() + 1];
    paths[0].push((0usize, 0i64, String::new()));
    for (offset, ch) in word.char_indices() {
        let end = offset + ch.len_utf8();
        let mut next = Vec::new();
        for (start, _) in word[..end].char_indices() {
            let Some(entries) = parts.get(&word[start..end]) else {
                continue;
            };
            for (count, score, head) in &paths[start] {
                for &(py, weight) in entries {
                    let reading = if head.is_empty() {
                        py.to_owned()
                    } else {
                        format!("{head} {py}")
                    };
                    if reading.len() <= 128 {
                        next.push((count + 1, score - i64::from(weight), reading));
                    }
                }
            }
        }
        next.sort_unstable();
        for item in next {
            if paths[end].first().is_some_and(|top| top.0 < item.0) {
                break;
            }
            if !paths[end].iter().any(|v| v.2 == item.2) {
                paths[end].push(item);
                if paths[end].len() == 4 {
                    break;
                }
            }
        }
    }
    Ok(paths
        .pop()
        .unwrap()
        .into_iter()
        .map(|(_, _, py)| py)
        .collect())
}

pub const MAX_COMPLETION: usize = 12;

/// The first bytes are sufficient to seek by any supported prefix.
/// Keep the entire length for ranking, without copying the actual word.
#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct Extension {
    prefix: [u8; MAX_COMPLETION],
    len: u8,
    id: u32,
}

#[derive(Default)]
pub struct Lexicon {
    table: Option<Table>,
    extensions: Vec<Extension>,
    pub codes: HashMap<String, Vec<u32>>,
    pub initials: HashMap<String, Vec<u32>>,
    pub syllables: std::collections::BTreeSet<String>,
    pub cues: std::collections::HashSet<String>,
    pub max_code: usize,
}

impl Lexicon {
    pub fn open(path: &Path, config: &Config) -> Result<Self> {
        let table = Table::open(path, LEXICON)?;
        ensure!(table.count > 0, "{}", tr!("Empty dictionary"));
        Self::index(table, config, false)
    }
    pub fn developer(path: &Path, config: &Config) -> Result<Self> {
        let table = Table::open(path, LEXICON)?;
        ensure!(table.count > 0, "{}", tr!("Empty dictionary"));
        Self::index(table, config, true)
    }
    pub fn personal(entries: &[Entry<'_>], config: &Config) -> Result<Self> {
        let bytes = encode(LEXICON, entries.iter().map(Entry::encode));
        Self::index(Table::verify(Data::Owned(bytes), LEXICON)?, config, false)
    }
    fn index(table: Table, cfg: &Config, developer: bool) -> Result<Self> {
        let mut this = Self::default();
        let mut cache = HashMap::<&str, String>::new();
        for i in 0..table.count {
            let e = Entry::read(table.get(i)).with_context(|| tr!("Invalid dictionary record"))?;
            ensure!(
                !e.py.is_empty()
                    && e.py.len() <= 128
                    && !e.text.is_empty()
                    && e.text.len() <= 4096
                    && e.traditional.len() <= 4096
                    && !e.text.contains('\0')
                    && !e.traditional.contains('\0')
                    && e.py
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b' '),
                "{}",
                tr!("Invalid dictionary entry")
            );
            if developer && e.text.chars().all(pinyin::is_han) {
                this.cues.insert(e.text.to_owned());
                continue;
            }
            let mut code = String::with_capacity(e.py.len());
            let mut abbr = String::new();
            for syl in e.py.split(' ') {
                let first = syl
                    .chars()
                    .next()
                    .with_context(|| tr!("Invalid syllable"))?;
                if !syl.chars().all(|c| c.is_ascii_alphabetic())
                    || !e.text.chars().any(pinyin::is_han)
                {
                    code.push_str(syl);
                } else {
                    if !this.syllables.contains(syl) {
                        this.syllables.insert(syl.to_owned());
                    }
                    if cfg.scheme == Scheme::Full {
                        code.push_str(syl);
                    } else {
                        code.push_str(cache.entry(syl).or_insert_with(|| pinyin::double(syl, cfg)));
                    }
                    abbr.push(first);
                }
            }
            this.max_code = this.max_code.max(code.len());
            this.codes.entry(code).or_default().push(i as u32);
            if cfg.scheme == Scheme::Full && !abbr.is_empty() && abbr.len() < e.py.len() {
                this.initials.entry(abbr).or_default().push(i as u32);
            }
        }
        drop(cache);
        let by_weight = |id: &u32| std::cmp::Reverse(u32_at(table.get(*id as usize), 0));
        for ids in this.codes.values_mut().chain(this.initials.values_mut()) {
            ids.sort_by_key(by_weight);
        }
        this.table = Some(table);
        Ok(this)
    }
    pub fn entry(&self, id: u32) -> Entry<'_> {
        Entry::read(self.table.as_ref().unwrap().get(id as usize)).unwrap()
    }

    /// Learned compounds retain their canonical spelling in the usage table.
    /// Resolve each reading through the same dictionary as a typed character.
    pub(super) fn show_compound(&self, text: &str, py: &str, cfg: &Config) -> String {
        if !cfg.traditional {
            return text.to_owned();
        }
        let mut shown = String::with_capacity(text.len());
        for (c, syllable) in text.chars().zip(py.split(' ')) {
            let code = pinyin::double(syllable, cfg);
            let entry = self.codes.get(&code).and_then(|ids| {
                ids.iter()
                    .map(|&id| self.entry(id))
                    .find(|e| e.py == syllable && e.text.chars().eq([c]))
            });
            if let Some(e) = entry {
                shown.push_str(e.shown(true));
            } else {
                shown.push(c);
            }
        }
        shown
    }
    pub(super) fn index_completions(&mut self) {
        self.extensions = self
            .codes
            .iter()
            .filter(|(code, _)| code.len() > 2)
            .map(|(code, ids)| {
                let mut prefix = [0; MAX_COMPLETION];
                let n = code.len().min(MAX_COMPLETION);
                prefix[..n].copy_from_slice(&code.as_bytes()[..n]);
                Extension {
                    prefix,
                    len: code.len() as u8,
                    id: ids[0],
                }
            })
            .collect();
        self.extensions.sort_unstable();
    }
    pub fn completions<'a>(
        &'a self,
        raw: &'a str,
    ) -> impl Iterator<Item = (Entry<'a>, usize)> + 'a {
        let prefix = raw.as_bytes();
        let start = self
            .extensions
            .partition_point(|e| e.prefix.as_slice() < prefix);
        self.extensions[start..]
            .iter()
            .take_while(move |e| e.prefix.starts_with(prefix))
            .filter(move |e| e.len as usize > raw.len())
            .map(move |e| (self.entry(e.id), e.len as usize - raw.len()))
    }
    pub fn len(&self) -> usize {
        self.table.as_ref().map_or(0, |t| t.count)
    }
}

// The first eight bytes of every format start with its little-endian
// key prefix. Shifting off the unused bits also drops any non-key fields.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Layout {
    #[default]
    Plain,
    Blocked,
    Packed,
    Delta,
}

impl Layout {
    fn suffix_bits(self) -> u32 {
        match self {
            Self::Plain | Self::Delta => 0,
            Self::Blocked => 32,
            Self::Packed => 24,
        }
    }
    fn key(self, row: &[u8]) -> u64 {
        u64::from_le_bytes(row[..8].try_into().unwrap()) << self.suffix_bits()
    }
}

struct PackedBlock<'a> {
    rows: &'a [[u8; 5]],
    tail: &'a [u8],
}

impl<'a> PackedBlock<'a> {
    fn read(block: &'a [u8]) -> Option<Self> {
        let body = block.get(8..)?;
        let count = (u32_at(block, 4) >> 8) as usize;
        let (rows, tail) = body.split_at_checked(count * 5)?;
        Some(Self {
            rows: rows.as_chunks::<5>().0,
            tail,
        })
    }
    fn suffix(row: &[u8; 5]) -> u32 {
        u32_at(row, 0) & SUFFIX
    }
    fn code(row: &[u8; 5]) -> u16 {
        u16::from_le_bytes([row[3], row[4]])
    }
    fn validate(&self, prefix: u64, mut visit: impl FnMut(u64, u32) -> Result<()>) -> Result<()> {
        ensure!(!self.rows.is_empty(), "{}", tr!("Empty model block"));
        let mut previous = None;
        let mut next = 0;
        for row in self.rows {
            let suffix = Self::suffix(row);
            ensure!(
                previous.is_none_or(|k| k < suffix),
                "{}",
                tr!("Unsorted keys in model block")
            );
            previous = Some(suffix);
            let code = Self::code(row);
            let count = if code < LARGE {
                u32::from(code)
            } else {
                // Tail slots are consumed exactly once and in order.
                ensure!(
                    usize::from(code - LARGE) * 4 == next && next + 4 <= self.tail.len(),
                    "{}",
                    tr!("Invalid offset for a large count")
                );
                let value = u32_at(self.tail, next);
                ensure!(
                    value >= u32::from(LARGE),
                    "{}",
                    tr!("Invalid large count in model")
                );
                next += 4;
                value
            };
            visit(prefix | u64::from(suffix), count)?;
        }
        ensure!(
            next == self.tail.len(),
            "{}",
            tr!("Invalid model block tail length")
        );
        Ok(())
    }
    fn count(&self, key: u64) -> u32 {
        let suffix = key as u32 & SUFFIX;
        let Ok(i) = self.rows.binary_search_by_key(&suffix, Self::suffix) else {
            return 0;
        };
        let code = Self::code(&self.rows[i]);
        if code < LARGE {
            u32::from(code)
        } else {
            u32_at(self.tail, usize::from(code - LARGE) * 4)
        }
    }
}

/// Keep the counts in the mapping. Index just the first character of
/// each bigram/trigram so a beam expansion searches a small contiguous run.
#[derive(Default)]
pub struct LanguageModel {
    table: Option<Table>,
    layout: Layout,
    starts: Vec<u32>,
    unigrams: Vec<f32>,
    unit: f32,
    mass: f32,
}

impl LanguageModel {
    pub fn available(&self) -> bool {
        self.table.as_ref().is_some_and(|t| t.count != 0)
    }

    // Non-BMP scalars share a final bucket, retaining the on-disk sort order.
    const OTHER: usize = 1 << 16;
    fn bucket(key: u64) -> usize {
        if key >> 63 != 0 {
            return 2 * Self::OTHER + 1 + ((key >> 48) & 0x7fff) as usize;
        }
        let first = (key >> 42) as usize;
        if first == 0 {
            ((key >> 21) as usize).min(Self::OTHER)
        } else {
            Self::OTHER + first.min(Self::OTHER)
        }
    }

    pub fn open(path: &Path) -> Result<Self> {
        Self::index(Table::open(path, MODEL)?)
    }
    fn index(table: Table) -> Result<Self> {
        let layout = if &table.data[..8] == DELTA_MODEL {
            Layout::Delta
        } else if &table.data[..8] == PACKED_MODEL {
            Layout::Packed
        } else if &table.data[..8] == BLOCK_MODEL {
            Layout::Blocked
        } else {
            Layout::Plain
        };
        let mut prev = None;
        let mut starts = Vec::with_capacity(2 * Self::OTHER + 2 + (1 << 15));
        let mut unit = 1.;
        let mut unigrams = vec![0.; Self::OTHER];
        let mut total = 0_u64;
        let mut observe = |full: u64, n: u32| -> Result<()> {
            // The reserved all-NUL key stores the fixed-point denominator.
            // Plain counts written by tools train and legacy models omit it.
            if full == 0 {
                ensure!((1..=65536).contains(&n), "{}", tr!("Invalid count scale"));
                unit = 1. / n as f32;
            } else if full < 1 << 21 && !(0xe000..=0xf8ff).contains(&full) {
                total += n as u64;
                if let Some(c) = unigrams.get_mut(full as usize) {
                    *c = n as f32 * unit;
                }
            }
            Ok(())
        };
        for i in 0..table.count {
            let row = table.get(i);
            ensure!(row.len() >= 8, "{}", tr!("Invalid model length"));
            let key = layout.key(row);
            ensure!(
                prev.is_none_or(|last| last < key),
                "{}",
                tr!("Unsorted model index")
            );
            starts.resize(Self::bucket(key) + 1, i as u32);
            if layout == Layout::Delta {
                prev = Some(validate_run(key, &row[8..], &mut observe)?);
                continue;
            }
            prev = Some(key);
            if layout == Layout::Packed {
                PackedBlock::read(row)
                    .with_context(|| tr!("Truncated model block"))?
                    .validate(key, &mut observe)?;
                continue;
            }
            let blocked = layout == Layout::Blocked;
            ensure!(
                row.len() == 12 || (blocked && row.len() > 12 && row.len() % 8 == 4),
                "{}",
                tr!("Invalid model length")
            );
            let mut suffix = None;
            for value in row[4..].as_chunks::<8>().0 {
                let lo = u32_at(value, 0);
                ensure!(
                    suffix.is_none_or(|old| old < lo),
                    "{}",
                    tr!("Unsorted keys in model block")
                );
                suffix = Some(lo);
                let full = if blocked { key | u64::from(lo) } else { key };
                observe(full, u32_at(value, 4))?;
            }
        }
        starts.resize(2 * Self::OTHER + 2 + (1 << 15), table.count as u32);
        Ok(Self {
            table: Some(table),
            layout,
            starts,
            unigrams,
            unit,
            mass: total as f32 * unit,
        })
    }
    pub fn frequency(&self, c: char) -> f32 {
        self.unigrams
            .get(c as usize)
            .copied()
            .unwrap_or_else(|| self.observations(gram('\0', '\0', c)))
    }
    pub fn observations(&self, key: u64) -> f32 {
        self.scale(self.count(key))
    }
    pub(super) fn scale(&self, n: u32) -> f32 {
        n as f32 * self.unit
    }
    pub fn mass(&self) -> f32 {
        self.mass.max(1.)
    }
    // Return the run containing key, or the nearest run to its left in
    // the same bucket. The caller still needs to check the actual keys.
    fn run(&self, t: &Table, key: u64) -> Option<usize> {
        let bucket = Self::bucket(key);
        let begin = self.starts[bucket] as usize;
        let mut lo = begin;
        let mut hi = self.starts[bucket + 1] as usize;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if Layout::Delta.key(t.get(mid)) <= key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        (lo > begin).then(|| lo - 1)
    }

    // All right halves in an initials expansion share the same left
    // word. Merge the sorted suffixes with the matching runs once instead
    // of doing a separate binary search per possible word pair.
    pub(super) fn fourgram_counts(
        &self,
        prefix: u64,
        mut suffixes: &[(u64, usize)],
        out: &mut [u32],
    ) {
        out.fill(0);
        if let Some(t) = &self.table
            && self.layout == Layout::Delta
            && suffixes.len() >= 16
        {
            let start = prefix | suffixes[0].0;
            let mut i = self
                .run(t, start)
                .unwrap_or(self.starts[Self::bucket(start)] as usize);
            let end = (self.starts[Self::bucket(start) + 1] as usize).min(i + suffixes.len() / 2);
            while i < end {
                let row = t.get(i);
                let mut data = &row[8..];
                let mut k = Layout::Delta.key(row);
                loop {
                    let count = number(&mut data).unwrap() as u32;
                    while let Some(&(suffix, index)) = suffixes.first() {
                        let wanted = prefix | suffix;
                        if wanted > k {
                            break;
                        }
                        if wanted == k {
                            out[index] = count;
                        }
                        suffixes = &suffixes[1..];
                    }
                    if suffixes.is_empty() {
                        return;
                    }
                    if data.is_empty() {
                        break;
                    }
                    k += number(&mut data).unwrap();
                }
                i += 1;
            }
            if i == self.starts[Self::bucket(start) + 1] as usize {
                return;
            }
        }
        // Very common left words can have thousands of continuations.
        // Cap the scan and use indexed probes for any remaining requests.
        for &(suffix, index) in suffixes {
            out[index] = self.count(prefix | suffix);
        }
    }
    pub fn count(&self, key: u64) -> u32 {
        let Some(t) = &self.table else { return 0 };
        if self.layout == Layout::Delta {
            let Some(i) = self.run(t, key) else { return 0 };
            let row = t.get(i);
            let mut k = Layout::Delta.key(row);
            let mut data = &row[8..];
            // All values and additions were checked in validate_run.
            loop {
                let n = number(&mut data).unwrap();
                if k == key {
                    return n as u32;
                }
                if data.is_empty() {
                    return 0;
                }
                k += number(&mut data).unwrap();
                if k > key {
                    return 0;
                }
            }
        }
        let prefix = key & (u64::MAX << self.layout.suffix_bits());
        let group = Self::bucket(prefix);
        let (mut lo, mut hi) = (self.starts[group] as usize, self.starts[group + 1] as usize);
        while lo < hi {
            let i = lo + (hi - lo) / 2;
            let record = t.get(i);
            match self.layout.key(record).cmp(&prefix) {
                std::cmp::Ordering::Equal => {
                    return match self.layout {
                        Layout::Plain => u32_at(record, 8),
                        Layout::Blocked => record[4..]
                            .as_chunks::<8>()
                            .0
                            .binary_search_by_key(&(key as u32), |r| u32_at(r, 0))
                            .map_or(0, |j| u32_at(record, 8 + j * 8)),
                        Layout::Packed => PackedBlock::read(record).unwrap().count(key),
                        Layout::Delta => unreachable!(),
                    };
                }
                std::cmp::Ordering::Less => lo = i + 1,
                std::cmp::Ordering::Greater => hi = i,
            }
        }
        0
    }
}

pub fn gram(a: char, b: char, c: char) -> u64 {
    ((a as u64) << 42) | ((b as u64) << 21) | c as u64
}

/// All three-scalar keys leave bit 63 clear. Encode four common Han
/// characters (and boundary markers) there without hashing collisions.
pub fn fourgram(chars: [char; 4]) -> Option<u64> {
    let mut key = 0;
    for c in chars {
        let id = match c {
            BOS | EOS => c as u64,
            '\u{3400}'..='\u{9fff}' => c as u64 - 0x3400 + 4,
            _ => return None,
        };
        key = key << 15 | id;
    }
    Some((1 << 63) | key)
}

/// Topic markers are right-padded with BOS, which is never part of a
/// headword. Bit 60 keeps them separate from four-character observations.
pub fn topic_key(word: &str) -> Option<u64> {
    let mut chars = word.chars();
    let a = chars.next()?;
    let b = chars.next()?;
    let c = chars.next().unwrap_or(BOS);
    let d = chars.next().unwrap_or(BOS);
    if chars.next().is_some() {
        return None;
    }
    Some(fourgram([a, b, c, d])? | (1 << 60))
}

/// Word frequencies and part-of-speech IDs share a record. Keep the
/// original keys for one and two characters and use a separate namespace
/// for longer headwords, including the three-character padding marker.
pub fn class_key(word: &str) -> Option<u64> {
    let mut chars = word.chars();
    let a = chars.next()?;
    match (chars.next(), chars.next()) {
        (None, _) => Some(gram('\0', '\x01', a)),
        (Some(b), None) => Some(gram(a, '\x01', b)),
        (Some(b), Some(c)) => {
            let d = chars.next().unwrap_or(BOS);
            if chars.next().is_some() {
                return None;
            }
            long_class_key([a, b, c, d])
        }
    }
}

pub(super) fn long_class_key(chars: [char; 4]) -> Option<u64> {
    Some(fourgram(chars)? | (1 << 61))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_readings_are_local_phrase_first_and_preserve_polyphones() -> Result<()> {
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/dictionaries/base.qd");
        let alternatives = readings(&file, "行")?;
        for expected in ["xing", "hang"] {
            assert!(
                alternatives.iter().any(|s| s == expected),
                "{alternatives:?}"
            );
        }
        for word in ["银行", "銀行"] {
            assert_eq!(readings(&file, word)?, ["yin hang"]);
        }
        assert!(readings(&file, "Quills")?.is_empty());
        assert!(readings(&file, "羽毛2")?.is_empty());
        assert!(readings(&file, &"行".repeat(100))?.is_empty());
        Ok(())
    }

    fn load(bytes: Vec<u8>) -> Result<LanguageModel> {
        LanguageModel::index(Table::verify(Data::Owned(bytes), MODEL)?)
    }

    #[test]
    fn word_class_keys_preserve_short_forms_and_do_not_truncate() {
        assert_eq!(class_key("字"), Some(gram('\0', '\x01', '字')));
        assert_eq!(class_key("拼音"), Some(gram('拼', '\x01', '音')));
        assert_eq!(class_key("输入法"), long_class_key(['输', '入', '法', BOS]));
        assert_ne!(class_key("输入法"), topic_key("输入法"));
        assert_ne!(class_key("输入法"), class_key("输入法词"));
        assert_eq!(class_key("输入法词库"), None);
        assert_eq!(class_key(""), None);
    }

    #[cfg(feature = "tools")]
    #[test]
    fn packed_counts_keep_fourgrams_topics_and_classic_keys_distinct() -> Result<()> {
        let phrase = fourgram(['中', '文', '输', '入']).unwrap();
        let marker = topic_key("中文输入").unwrap();
        assert_eq!(phrase >> 60, 8);
        assert_eq!(marker, phrase | (1 << 60));
        let records = [
            (0, 96),
            (gram('\0', '\0', '中'), 192),
            (gram('中', '\0', '输'), 24),
            (gram('中', '文', '输'), 48),
            (gram('𠀀', '文', '输'), 65_536),
            (fourgram([BOS, '中', '文', EOS]).unwrap(), 17),
            (fourgram(['\u{3400}', '文', '输', '\u{9fff}']).unwrap(), 90),
            (phrase, 32_768),
            (fourgram(['中', '文', '输', '出']).unwrap(), u32::MAX),
            (topic_key("中文").unwrap(), 1),
            (topic_key("中文输").unwrap(), 2),
            (marker, 4),
            (class_key("中文输").unwrap(), 8),
            (class_key("中文输入").unwrap(), 16),
        ];
        let rows = std::collections::BTreeMap::from(records);
        assert_eq!(rows.len(), records.len());
        let model = load(pack_counts(&rows)?)?;
        for (key, count) in records {
            assert_eq!(model.count(key), count, "{key:#x}");
        }
        assert_eq!(model.mass(), 2.);
        assert_eq!(model.count(topic_key("中文输出").unwrap()), 0);
        assert_eq!(model.count(fourgram(['中', '文', '输', EOS]).unwrap()), 0);
        Ok(())
    }

    #[cfg(feature = "tools")]
    #[test]
    fn packed_round_trip_preserves_counts_buckets_and_scale() -> Result<()> {
        let rows = std::collections::BTreeMap::from([
            (0, 96),
            ('你' as u64, 48),
            ('𠀀' as u64, 192),
            (0x00ff_fffe, 0),
            (0x00ff_ffff, 32767),
            (0x0100_0000, 32768),
            (0x0100_0001, u32::MAX),
            (gram('\0', '好', '啊'), 65536),
            (gram('你', '好', EOS), 1),
            (gram('𠀀', '好', EOS), 2),
            (gram('𠀁', '好', EOS), 3),
            (u64::MAX, 4),
        ]);
        let bytes = pack_counts(&rows)?;
        assert_eq!(&bytes[..8], DELTA_MODEL);
        assert_eq!(bytes, pack_counts(&rows)?);
        let model = load(bytes)?;
        for (&key, &n) in &rows {
            assert_eq!(model.count(key), n);
        }
        assert_eq!(model.count(0x0100_0002), 0);
        assert_eq!(model.count(gram('我', '好', EOS)), 0);
        assert_eq!(model.frequency('你'), 0.5);
        assert_eq!(model.frequency('𠀀'), 2.);
        assert_eq!(model.mass(), 2.5);
        assert_eq!(model.observations(gram('𠀁', '好', EOS)), 3. / 96.);
        Ok(())
    }

    #[cfg(feature = "tools")]
    #[test]
    fn packed_tail_uses_all_fifteen_index_bits_without_wrapping() -> Result<()> {
        let mut rows = (1..=32768_u64)
            .map(|i| (i, 32768 + i as u32))
            .collect::<std::collections::BTreeMap<_, _>>();
        let model = load(pack_counts_v3(&rows)?)?;
        assert_eq!(model.count(32768), 65536);
        rows.insert(32769, 65537);
        assert!(pack_counts_v3(&rows).is_err());
        assert_eq!(load(pack_counts(&rows)?)?.count(32769), 65537);
        rows.remove(&32769);
        rows.insert(1 << 24, 65537);
        assert_eq!(load(pack_counts_v3(&rows)?)?.count(1 << 24), 65537);
        Ok(())
    }

    #[test]
    fn packed_blocks_reject_corruption_even_with_a_valid_checksum() -> Result<()> {
        let parse = |blocks: Vec<Vec<u8>>| load(encode(PACKED_MODEL, blocks.into_iter()));
        let valid = vec![
            1, 0, 0, 0, 0, 2, 0, 0, // prefix 1, two entries
            4, 0, 0, 0, 128, // suffix 4, slot 0
            5, 0, 0, 1, 128, // suffix 5, slot 1
            0, 128, 0, 0, 1, 128, 0, 0,
        ];
        let model = parse(vec![valid.clone()])?;
        assert_eq!(model.count((1 << 24) + 4), 32768);
        assert_eq!(model.count((1 << 24) + 5), 32769);
        for len in 0..valid.len() {
            assert!(parse(vec![valid[..len].to_vec()]).is_err());
        }
        for (position, value) in [
            (5, 0),    // empty block
            (7, 255),  // row area crosses the end
            (13, 4),   // duplicate suffix
            (13, 3),   // descending suffix
            (11, 1),   // skipped slot
            (16, 0),   // reused slot
            (16, 2),   // out of bounds
            (19, 127), // small count in tail
            (17, 0),   // unreferenced tail bytes
        ] {
            let mut corrupt = valid.clone();
            corrupt[position] = value;
            assert!(parse(vec![corrupt]).is_err());
        }
        for prefix in [0, 1] {
            let mut other = valid.clone();
            other[0] = prefix;
            assert!(parse(vec![valid.clone(), other]).is_err());
        }
        Ok(())
    }

    #[cfg(feature = "tools")]
    #[test]
    fn delta_runs_match_packed_counts_across_pages_and_gaps() -> Result<()> {
        let mut rows = std::collections::BTreeMap::new();
        for start in [0u64, 1 << 21, 1 << 42, 1 << 63, u64::MAX - 100_000] {
            for n in 1..=125 {
                rows.insert(start + n * n, ((n as u32).wrapping_mul(59673)) ^ 0x80);
            }
        }
        let packed = load(pack_counts_v3(&rows)?)?;
        let delta = load(pack_counts(&rows)?)?;
        for (&key, &value) in &rows {
            assert_eq!(delta.count(key), value);
            for probe in key - 1..=key + 1 {
                assert_eq!(delta.count(probe), packed.count(probe));
            }
        }
        Ok(())
    }

    #[test]
    fn delta_blocks_reject_invalid_integers_and_overlaps() -> Result<()> {
        let parse = |blocks: Vec<Vec<u8>>| load(encode(DELTA_MODEL, blocks.into_iter()));
        let run = |first: u64, tail: &[u8]| [first.to_le_bytes().as_slice(), tail].concat();
        let valid = run(5, &[0x80, 1, 2, 0]);
        assert_eq!(parse(vec![valid.clone()])?.count(5), 128);
        let mut data = encode(DELTA_MODEL, std::iter::once(run(1 << 40, &[5, 1, 5, 1, 1])));
        assert!(load(data.clone()).is_ok());
        data[..8].copy_from_slice(PACKED_MODEL);
        assert!(load(data).is_err());
        assert!(parse(vec![valid, run(7, &[12])]).is_err());
        for data in [
            run(1, &[]),
            run(1, &[0x81, 0]),                    // non-canonical
            run(1, &[0xff, 0xff, 0xff, 0xff, 16]), // count overflows u32
            run(1, &[1, 0, 1]),                    // duplicate
            run(1, &[1, 128]),                     // truncated delta
            run(1, &[1, 2]),                       // missing count
            run(1, &[1; BLOCK_SIZE * 2 + 1]),
            run((1 << 21) - 1, &[1, 1, 1]), // crossing a bucket
            run(u64::MAX, &[1, 1, 1]),
            run(1, &[255; 11]),
        ] {
            assert!(parse(vec![data]).is_err());
        }
        Ok(())
    }

    #[cfg(feature = "tools")]
    #[test]
    fn ordered_probes_match_single_lookups_across_sparse_and_dense_runs() -> Result<()> {
        let start = fourgram(['本', '地', BOS, BOS]).unwrap() & !((1 << 30) - 1);
        let rows = (0..4096_u64)
            .map(|i| (start + i * 7, (i + 1) as u32 * 320))
            .collect::<std::collections::BTreeMap<_, _>>();
        for bytes in [pack_counts(&rows)?, pack_counts_v3(&rows)?] {
            let model = load(bytes)?;
            for prefix in [start - (1 << 30), start, start + (1 << 30)] {
                for (offset, stride, n) in [(0, 7, 2), (0, 7, 160), (0, 313, 100), (28560, 1, 245)]
                {
                    let mut probes: Vec<_> = (0..n)
                        .map(|i| (offset + (i / 2) as u64 * stride, n - i - 1))
                        .collect();
                    probes.sort_unstable();
                    let mut counts = vec![u32::MAX; n];
                    model.fourgram_counts(prefix, &probes, &mut counts);
                    for (suffix, index) in probes {
                        assert_eq!(counts[index], model.count(prefix | suffix));
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn blocked_counts_preserve_exact_values_and_reject_invalid_blocks() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let open = |blocks: Vec<Vec<u32>>| {
            let data = encode(
                BLOCK_MODEL,
                blocks
                    .into_iter()
                    .map(|b| b.into_iter().flat_map(u32::to_le_bytes).collect()),
            );
            std::fs::write(tmp.path(), data).unwrap();
            LanguageModel::open(tmp.path())
        };
        let a = gram('你', '好', '啊');
        let b = gram('𠀀', '好', '啊');
        let model = open(vec![
            vec![0, 0, 96, '你' as u32, 48, '𠀀' as u32, 192],
            vec![(a >> 32) as u32, a as u32, 7, a as u32 + 1, u32::MAX],
            vec![(b >> 32) as u32, b as u32, 23],
        ])
        .unwrap();
        assert_eq!(model.count(a), 7);
        assert_eq!(model.count(a + 1), u32::MAX);
        assert_eq!(model.count(a + 2), 0);
        assert_eq!(model.count(b), 23);
        assert_eq!(model.frequency('你'), 0.5);
        assert_eq!(model.frequency('𠀀'), 2.);
        assert_eq!(model.mass(), 2.5);
        assert!(open(vec![vec![0, 0, 0]]).is_err());
        assert!(open(vec![vec![1, 2]]).is_err());
        assert!(open(vec![vec![1, 5, 8, 5, 4]]).is_err());
        assert!(open(vec![vec![2, 1, 1], vec![1, 2, 3]]).is_err());
    }

    #[test]
    fn counts_across_empty_and_non_bmp_buckets() {
        let pairs = [
            ('\0', '\0', '好'),
            ('\0', '你', '好'),
            ('\0', '𠀀', '好'),
            (BOS, '你', '好'),
            ('你', '好', EOS),
            ('𠀀', '你', '好'),
            ('𠀁', '你', '好'),
        ];
        let rows = pairs.map(|(a, b, c)| gram(a, b, c));
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let data = encode(
            MODEL,
            rows.iter().enumerate().map(|(i, key)| {
                let mut bytes = key.to_le_bytes().to_vec();
                bytes.extend(((i + 1) as u32).to_le_bytes());
                bytes
            }),
        );
        std::fs::write(tmp.path(), data).unwrap();
        let model = LanguageModel::open(tmp.path()).unwrap();
        for (i, key) in rows.into_iter().enumerate() {
            assert_eq!(model.count(key), i as u32 + 1);
            assert_eq!(model.count(key + 1), 0);
        }
        assert_eq!(model.count(gram('中', '文', EOS)), 0);
    }
    #[test]
    fn rejects_truncation_offsets_and_checksum() {
        let bytes = encode(LEXICON, vec![vec![7; 4]].into_iter());
        for len in 0..bytes.len() {
            assert!(Table::verify(Data::Owned(bytes[..len].to_vec()), LEXICON).is_err());
        }
        for at in [0, 8, 12, 16, 20, 24, 28, 32] {
            let mut bad = bytes.clone();
            bad[at] ^= 1;
            if at == 24 || at == 28 {
                let sum = crc32fast::hash(&bad[HEADER..]);
                bad[20..24].copy_from_slice(&sum.to_le_bytes());
            }
            assert!(Table::verify(Data::Owned(bad), LEXICON).is_err());
        }
    }
}
