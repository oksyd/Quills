//! Deterministic, offline resource compiler. Only linked with --features tools.
mod acceptance;
mod ambiguity;
mod classes;
mod corpus;
mod diagnose;
mod fit;
mod frequency;
mod news;
mod numbers;
#[cfg(target_os = "linux")]
mod package;
mod publish;
mod quality;
mod readings;
mod supplement;
mod utterances;
mod vocabulary;
mod web_counts;
mod word_probe;
use crate::{
    engine::{
        dictionary::{self, Entry, gram},
        pinyin::{self, is_han},
    },
    paths,
};
use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use flate2::read::MultiGzDecoder;
use readings::parse_readings;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Subcommand)]
pub enum Tools {
    /// Aggregate dialogue or article JSON objects from stdin. Exclusion files are evaluation TSVs.
    ContextCounts {
        output: PathBuf,
        #[arg(long, required = true)]
        exclude: Vec<PathBuf>,
        #[arg(long, default_value = "dialogue")]
        kind: corpus::Kind,
        /// Additional Wikimedia 4-grams only. Shorter n-grams already come from tools news.
        #[arg(long)]
        include_xml: Vec<PathBuf>,
        /// Write within-clause associations instead of consecutive n-grams.
        #[arg(long, conflicts_with = "include_xml")]
        associations: bool,
        /// Path to the external linguistic source files for n-gram extraction.
        #[arg(long, required_unless_present = "associations")]
        source: Option<PathBuf>,
    },
    /// Compare full and abbreviated spellings across two independent vocabulary lists.
    Vocabulary {
        hsk: PathBuf,
        tbcl: PathBuf,
        output: PathBuf,
        /// Path to the external linguistic source files.
        #[arg(long)]
        source: PathBuf,
    },
    /// Read independent word frequencies and adjacent pairs from a segmented transcript.
    WordProbe {
        transcript: PathBuf,
        output: PathBuf,
        /// Apply each spelling strategy to the same ordered word pairs.
        #[arg(long)]
        compare_spellings: bool,
        /// Path to the external linguistic source files.
        #[arg(long)]
        source: PathBuf,
    },
    /// Transcribe independent support questions, excluding training near-duplicates.
    #[command(group(clap::ArgGroup::new("exclusions").required(true).args(["exclude_xml", "read_exclusions"])))]
    Questions {
        input: PathBuf,
        output: PathBuf,
        #[command(flatten)]
        exclusions: quality::Exclusions,
        /// Path to the external linguistic source files.
        #[arg(long)]
        source: PathBuf,
    },
    /// Build a held-out set from Amazon MASSIVE zh-CN without consulting the engine.
    #[command(group(clap::ArgGroup::new("exclusions").required(true).args(["exclude_xml", "read_exclusions"])))]
    Utterances {
        input: PathBuf,
        output: PathBuf,
        #[command(flatten)]
        exclusions: quality::Exclusions,
        #[command(flatten)]
        training: utterances::Training,
        /// Path to the external linguistic source files.
        #[arg(long)]
        source: PathBuf,
    },
    /// Extract unique short names with page IDs from a Chinese Wikipedia index.
    Titles {
        index: PathBuf,
        output: PathBuf,
        /// Path to the gzip-compressed CC-CEDICT dictionary.
        #[arg(long)]
        readings: PathBuf,
    },
    /// Extract modern untagged word pairs from Chinese Books Ngram shards.
    Books {
        dir: PathBuf,
        output: PathBuf,
        #[arg(long)]
        rows: usize,
    },
    /// Attribute missed full-pinyin conversions to the search step that removed them.
    Diagnose { input: PathBuf },
    /// Audit fixed-ranking ceilings in a labelled TSV without running the decoder.
    Ambiguity { input: PathBuf },
    /// Convert the original Chinese frequency buckets to a filtered TSV.
    WebCounts { input: PathBuf, output: PathBuf },
    /// Re-estimate the linear path weights on a split of the training corpus.
    Fit {
        /// Path to the external linguistic source files.
        source: PathBuf,
    },
    /// Stage a native DEB from the default release binary and verified resources.
    #[cfg(target_os = "linux")]
    Package {
        #[arg(long, default_value = "target/release/quills")]
        binary: PathBuf,
        #[arg(long, default_value = "packaging/dist")]
        output: PathBuf,
    },
    /// Extract aggregate counts (no article text) from a Chinese Wikimedia XML dump.
    News {
        xml: PathBuf,
        output: PathBuf,
        /// Path to the gzip-compressed CC-CEDICT dictionary.
        #[arg(long)]
        readings: PathBuf,
        /// Use higher frequency cutoffs for the larger Wikipedia dump.
        #[arg(long)]
        wikipedia: bool,
    },
    /// Build held-out samples from HSK30 CSV and attributed Mandarin text.
    Samples {
        hsk: PathBuf,
        output: PathBuf,
        /// Use the separate development author for model tuning.
        #[arg(long)]
        development: bool,
        #[command(flatten)]
        exclusions: quality::Exclusions,
        /// Path to the external linguistic source files.
        #[arg(long)]
        source: PathBuf,
    },
    /// Transcribe an independent AISHELL-1 evaluation set with near-duplicate removal.
    #[command(group(clap::ArgGroup::new("exclusions").required(true).args(["exclude_xml", "read_exclusions"])))]
    Holdout {
        transcript: PathBuf,
        output: PathBuf,
        /// Path to the external linguistic source files.
        #[arg(long)]
        source: PathBuf,
        #[command(flatten)]
        exclusions: quality::Exclusions,
    },
    /// Decode in memory and print preedit candidates. No learning or writes.
    Replay {
        input: String,
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Score labelled UTF-8 TSV (case, input, accepted outputs separated by |).
    Evaluate {
        file: PathBuf,
        #[arg(long)]
        misses: bool,
        #[arg(long)]
        rerank: bool,
        /// Enforce quality thresholds separately for each class in this file.
        #[arg(long, conflicts_with = "rerank")]
        require_targets: bool,
    },
    /// Time deterministic key processing and check single submissions.
    Benchmark {
        #[arg(long)]
        rerank: bool,
        /// Include optional prefix completion during the same replay.
        #[arg(long)]
        completion: bool,
        #[arg(long, default_value_t = 100000)]
        events: usize,
        #[arg(long, default_value_t = 30)]
        starts: usize,
    },
    /// Rebuild the bundled dictionaries, character language model and provenance
    BuildData {
        /// Path to the external linguistic source files.
        source: PathBuf,
        #[arg(default_value = "resources")]
        output: PathBuf,
    },
    /// Compile UTF-8 word, reading, weight and optional traditional form
    Compile { input: PathBuf, output: PathBuf },
    /// Train an N-gram model on UTF-8 text, one sentence per line
    Train { input: PathBuf, output: PathBuf },
}

pub fn run(command: Tools, paths: &paths::AppPaths) -> Result<()> {
    match command {
        Tools::ContextCounts {
            output,
            exclude,
            kind,
            include_xml,
            associations,
            source,
        } => corpus::collect(
            &output,
            &exclude,
            kind,
            &include_xml,
            source.as_deref(),
            associations,
        ),
        Tools::Vocabulary {
            hsk,
            tbcl,
            output,
            source,
        } => vocabulary::run(&source, &hsk, &tbcl, &output),
        Tools::WordProbe {
            source,
            transcript,
            output,
            compare_spellings,
        } => word_probe::run(&source, &transcript, &output, compare_spellings),
        Tools::Questions {
            input,
            output,
            exclusions,
            source,
        } => quality::questions(&source, &input, &output, &exclusions),
        Tools::Utterances {
            input,
            output,
            exclusions,
            training,
            source,
        } => utterances::run(&source, &input, &output, &exclusions, &training),
        Tools::Titles {
            index,
            output,
            readings,
        } => supplement::titles(&index, &readings, &output),
        Tools::Books { dir, output, rows } => supplement::books(&dir, rows, &output),
        Tools::Diagnose { input } => diagnose::run(paths, &input),
        Tools::Ambiguity { input } => ambiguity::run(&input),
        Tools::WebCounts { input, output } => web_counts::convert(&input, &output),
        Tools::Fit { source } => fit::run(&source),
        #[cfg(target_os = "linux")]
        Tools::Package { binary, output } => package::build(&binary, &output),
        Tools::News {
            xml,
            output,
            readings,
            wikipedia,
        } => news::extract(&xml, &output, &readings, wikipedia),
        Tools::Samples {
            hsk,
            output,
            source,
            development,
            exclusions,
        } => quality::samples(&source, &hsk, &output, development, &exclusions),
        Tools::Holdout {
            transcript,
            output,
            source,
            exclusions,
        } => quality::holdout(&source, &transcript, &output, &exclusions),
        Tools::Replay { input, config } => replay(paths, &input, config),
        Tools::Evaluate {
            file,
            misses,
            rerank,
            require_targets,
        } => evaluate(paths, &file, misses, rerank, require_targets),
        Tools::Benchmark {
            events,
            starts,
            rerank,
            completion,
        } => benchmark(paths, events, starts, rerank, completion),
        Tools::BuildData { source, output } => publish::publish(&output, |stage| {
            build_data(&source, stage, None)?;
            let resource = Resources::load(
                stage,
                &Config {
                    rerank: true,
                    ..Config::default()
                },
            )?;
            ensure!(
                resource.reranker.is_some() && resource.developer.is_some(),
                "built resources failed validation"
            );
            Ok(())
        }),
        Tools::Compile { input, output } => {
            let mut words = Words::default();
            read_tsv(&mut words, &fs::read_to_string(input)?)?;
            write_words(&words, &output)
        }
        Tools::Train { input, output } => {
            let mut stats = Stats::default();
            for line in fs::read_to_string(input)?.lines() {
                stats.add(line);
            }
            stats.write(&output)
        }
    }
}

type Words = BTreeMap<(String, String), (String, u32)>;
fn read_tsv(words: &mut Words, tsv: &str) -> Result<()> {
    for (i, line) in tsv.lines().enumerate() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let row: Vec<_> = line.split('\t').collect();
        ensure!(
            (3..=4).contains(&row.len()),
            "wrong number of columns on line {}",
            i + 1
        );
        let py = pinyin::normalize(row[1]);
        ensure!(
            !py.is_empty()
                && py.len() <= 128
                && py
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b' ')
                && !row[0].is_empty()
                && row[0].len() <= 4096
                && row.get(3).is_none_or(|trad| trad.len() <= 4096)
                && !line.contains('\0'),
            "invalid entry on line {}",
            i + 1
        );
        let weight = row[2]
            .parse::<u32>()
            .with_context(|| format!("invalid weight on line {}", i + 1))?;
        let trad = row.get(3).copied().unwrap_or("");
        words.insert((row[0].to_owned(), py), (trad.to_owned(), weight));
    }
    Ok(())
}

fn write_words(words: &Words, path: &Path) -> Result<()> {
    ensure!(!words.is_empty(), "no valid dictionary entries");
    let bytes = dictionary::encode(
        dictionary::LEXICON,
        words.iter().map(|((text, py), (traditional, weight))| {
            Entry {
                text,
                py,
                traditional,
                weight: *weight,
            }
            .encode()
        }),
    );
    paths::atomic_write(path, &bytes, true)?;
    println!("{}  {} entries", path.display(), words.len());
    Ok(())
}

#[derive(Default)]
struct Stats {
    grams: BTreeMap<u64, u32>,
    occurrences: HashMap<String, u32>,
}

impl Stats {
    /// These are short local priors, not complete sentences or headwords.
    /// Count only n-grams spanning the supplied word boundary, without
    /// modifying character frequencies or sentence start/end statistics.
    fn add_contexts(&mut self, source: &[u8]) -> Result<()> {
        for (i, line) in std::str::from_utf8(source)?.lines().enumerate() {
            if line.starts_with('#') || line.is_empty() {
                continue;
            }
            let mut fields = line.split('\t');
            let weight = fields.next().unwrap_or_default().parse::<u32>()?;
            let left = fields.next().unwrap_or_default();
            let right = fields.next().unwrap_or_default();
            ensure!(
                (1..=100).contains(&weight)
                    && fields.next().is_none()
                    && [left, right].iter().all(|s| !s.trim().is_empty()
                        && s.split(' ').all(|w| !w.is_empty() && w.chars().all(is_han))),
                "invalid context.tsv record on line {}",
                i + 1
            );
            for prefix in left.split(' ') {
                let mut prev = prefix.chars().rev();
                let b = prev.next().unwrap();
                let a = prev.next();
                for word in right.split(' ') {
                    let mut next = word.chars();
                    let c = next.next().unwrap();
                    *self.grams.entry(gram('\0', b, c)).or_default() += weight;
                    if let Some(a) = a {
                        *self.grams.entry(gram(a, b, c)).or_default() += weight;
                    }
                    if let Some(d) = next.next() {
                        *self.grams.entry(gram(b, c, d)).or_default() += weight;
                    }
                }
            }
        }
        Ok(())
    }

    fn add(&mut self, line: &str) {
        let mut a = '\0';
        let mut b = dictionary::BOS;
        let mut chunk = String::new();
        for c in line.chars().chain([dictionary::EOS]) {
            if !is_han(c) {
                if b != dictionary::BOS {
                    *self
                        .grams
                        .entry(gram('\0', b, dictionary::EOS))
                        .or_default() += 1;
                    *self.grams.entry(gram(a, b, dictionary::EOS)).or_default() += 1;
                }
                a = '\0';
                b = dictionary::BOS;
                chunk.clear();
                continue;
            }
            *self.grams.entry(gram('\0', '\0', c)).or_default() += 1;
            *self.grams.entry(gram('\0', b, c)).or_default() += 1;
            if a != '\0' {
                *self.grams.entry(gram(a, b, c)).or_default() += 1;
            }
            a = b;
            b = c;
            chunk.push(c);
            if chunk.chars().count() > 6 {
                chunk.remove(0);
            }
            for (i, _) in chunk.char_indices() {
                if let Some(n) = self.occurrences.get_mut(&chunk[i..]) {
                    *n += 1;
                }
            }
        }
    }
    fn write(&self, path: &Path) -> Result<()> {
        let rows = &self.grams;
        let bytes = dictionary::pack_counts(rows)?;
        paths::atomic_write(path, &bytes, true)?;
        println!("{}  {} n-grams", path.display(), rows.len());
        Ok(())
    }
}

fn gz(bytes: &[u8]) -> Result<String> {
    decompress(bytes, 128 << 20)
}

fn decompress(bytes: &[u8], limit: usize) -> Result<String> {
    let mut s = String::new();
    MultiGzDecoder::new(bytes)
        .take(limit as u64 + 1)
        .read_to_string(&mut s)?;
    ensure!(
        s.len() <= limit,
        "decompressed corpus exceeds the size limit"
    );
    Ok(s)
}

#[cfg(test)]
#[test]
fn corpus_tools_require_explicit_input_paths() {
    use clap::Parser;
    let accepts = |args: &[&str]| {
        crate::cli::Args::try_parse_from(
            ["quills", "tools"].into_iter().chain(args.iter().copied()),
        )
        .is_ok()
    };
    for task in ["build-data", "fit"] {
        assert!(!accepts(&[task]));
        assert!(accepts(&[task, "corpus"]));
    }
    for task in ["news", "titles"] {
        assert!(!accepts(&[task, "input", "output"]));
        assert!(accepts(&[
            task,
            "input",
            "output",
            "--readings",
            "cedict.gz"
        ]));
    }
    let counts = ["context-counts", "output", "--exclude", "eval.tsv"];
    assert!(!accepts(&counts));
    assert!(accepts(&[&counts[..], &["--source", "corpus"]].concat()));
    assert!(accepts(&[&counts[..], &["--associations"]].concat()));
}

#[cfg(test)]
#[test]
fn collocations_only_apply_across_the_boundary() -> Result<()> {
    let mut stats = Stats::default();
    stats.add_contexts("5\t上班 下班\t时间\n".as_bytes())?;
    assert_eq!(stats.grams.len(), 4);
    assert_eq!(stats.grams[&gram('上', '班', '时')], 5);
    assert_eq!(stats.grams[&gram('下', '班', '时')], 5);
    assert_eq!(stats.grams[&gram('班', '时', '间')], 10);
    assert_eq!(stats.grams[&gram('\0', '班', '时')], 10);
    assert!(stats.add_contexts("1\t\t时间\n".as_bytes()).is_err());
    assert!(stats.add_contexts("5\t上班\ttime\n".as_bytes()).is_err());
    Ok(())
}

#[cfg(test)]
#[test]
fn only_publish_complete_gzip_sources() -> Result<()> {
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(b"1234")?;
    let bytes = encoder.finish()?;
    assert_eq!(decompress(&bytes, 4)?, "1234");
    assert!(decompress(&bytes, 3).is_err());
    assert!(decompress(&bytes[..bytes.len() - 1], 4).is_err());
    assert!(decompress(&[bytes.as_slice(), b"bad"].concat(), 64).is_err());
    assert_eq!(decompress(&bytes.repeat(2), 8)?, "12341234");
    Ok(())
}

fn build_data(
    source: &Path,
    output: &Path,
    mut examples: Option<&mut Vec<(String, String)>>,
) -> Result<()> {
    let dict = output.join("dictionaries");
    let models = output.join("models");
    paths::create_dir(&dict)?;
    paths::create_dir(&models)?;
    let mut manifest = format!(
        "quills {}\nformat {}\n",
        env!("CARGO_PKG_VERSION"),
        dictionary::VERSION
    );
    let mut read = |name: &str| -> Result<Vec<u8>> {
        let bytes = fs::read(source.join(name))?;
        manifest.push_str(&format!("{:x}  {name}\n", Sha256::digest(&bytes)));
        Ok(bytes)
    };
    let mut usage = HashMap::new();
    let (mut words, simplified) = readings::parse(&read("cedict.gz")?, |key, gloss| {
        let hint = readings::usage(gloss);
        let best = usage.entry(key.clone()).or_insert(0);
        *best = (*best).max(hint);
    })?;
    let primary = readings::primary(&words, &read("primary.tsv")?)?;
    let mut stats = Stats::default();
    for (text, _) in words.keys() {
        stats.occurrences.insert(text.clone(), 0);
    }
    let mut authors = BTreeSet::new();
    let mut training = Vec::new();
    for (i, line) in gz(&read("cmn.tsv.gz")?)?.lines().enumerate() {
        let mut fields = line.split('\t');
        let Some(text) = fields.nth(2) else { continue };
        let Some(author) = fields.next() else {
            continue;
        };
        if author == r"\N" || author.is_empty() {
            continue;
        }
        authors.insert(author.to_owned());
        if quality::held_out(author) {
            continue;
        }
        let text = simplified.convert(text);
        // For fitting only, the count model sees the other three fifths.
        // The same author exclusions apply on both sides of this split.
        if let Some(queries) = examples.as_mut()
            && (i + 1) % 5 <= 1
        {
            if !text.chars().any(|c| c.is_ascii_alphanumeric()) {
                let clean: String = text.chars().filter(|c| is_han(*c)).collect();
                if (5..=20).contains(&clean.chars().count())
                    && let Some(keys) = quality::transcribe(&clean, &primary)
                {
                    queries.push((clean, keys));
                }
            }
            continue;
        }
        stats.add(&text);
        training.push(text);
    }
    stats.add_contexts(&read("context.tsv")?)?;
    let mut names = Vec::new();
    for line in std::str::from_utf8(&read("entities.txt")?)?
        .lines()
        .filter(|s| !s.starts_with('#'))
    {
        for word in line.split_whitespace() {
            ensure!(
                (2..=5).contains(&word.chars().count()) && word.chars().all(is_han),
                "invalid entity name"
            );
            if let Some(k) = dictionary::topic_key(word) {
                names.push(k);
            }
            let mut prev = ['\0'; 2];
            for c in word.chars() {
                for key in [
                    gram('\0', '\0', c),
                    gram('\0', prev[1], c),
                    gram(prev[0], prev[1], c),
                ]
                .into_iter()
                .take(if prev[1] == '\0' {
                    1
                } else if prev[0] == '\0' {
                    2
                } else {
                    3
                }) {
                    *stats.grams.entry(key).or_default() += 180;
                }
                prev = [prev[1], c];
            }
        }
    }
    for n in stats.grams.values_mut() {
        *n = n
            .checked_mul(news::SCALE)
            .context("language model count overflow")?;
    }
    stats.grams.insert(0, news::SCALE);
    news::augment(&mut stats, &read("news.tsv.gz")?, false)?;
    news::augment(&mut stats, &read("wiki.tsv.gz")?, true)?;
    for (key, (_, weight)) in &mut words {
        let (text, py) = key;
        let count = stats.occurrences[text];
        let factor = if text.chars().count() == 1 { 1 } else { 12 };
        // A surface count includes all readings. Keep a smaller prior for
        // alternate sounds instead of crediting each with the full count.
        let divisor = if primary[text] == *py { 3 } else { 18 };
        let base = *weight as u64 * (divisor + count as u64 * factor) / divisor;
        let adjusted = if factor == 1 {
            base
        } else {
            (base * usage[key] as u64).div_ceil(9)
        };
        *weight = adjusted
            .try_into()
            .context("dictionary weight out of range")?;
    }
    let lexical = gz(&read("lexical.txt.gz")?)?;
    frequency::combine(
        &mut words,
        &primary,
        &lexical,
        &gz(&read("dialogue.tsv.gz")?)?,
        &mut stats,
    )?;
    frequency::balance(&mut words, &primary, &gz(&read("web.tsv.gz")?)?)?;
    read_tsv(&mut words, &String::from_utf8(read("common.tsv")?)?)?;
    let mut contexts = Words::default();
    read_tsv(
        &mut contexts,
        &String::from_utf8(read("compositions.tsv")?)?,
    )?;
    let mut bonuses = Vec::new();
    for ((text, py), (trad, weight)) in contexts {
        let k = dictionary::topic_key(&text).context("invalid phrase length")?;
        ensure!(weight <= u16::MAX as u32, "phrase weight out of range");
        let key = (text, py);
        let entry = words.entry(key).or_insert((trad, 360));
        if weight > entry.1 {
            bonuses.push((k, weight));
        }
    }
    let mut developer = Words::default();
    read_tsv(&mut developer, &String::from_utf8(read("developer.tsv")?)?)?;
    // Domain cues are existing Chinese headwords, not new input triggers.
    let cues = read("technology.txt")?;
    for term in std::str::from_utf8(&cues)?
        .lines()
        .filter(|s| !s.starts_with('#'))
        .flat_map(str::split_whitespace)
    {
        ensure!(term.chars().all(is_han), "invalid technical term");
        if let Some(py) = primary.get(term) {
            let key = (term.to_owned(), py.clone());
            developer.insert(key.clone(), words[&key].clone());
        }
    }
    write_words(&words, &dict.join("base.qd"))?;
    write_words(&developer, &dict.join("developer.qd"))?;
    supplement::add_titles(&mut stats, &read("titles.tsv.gz")?)?;
    supplement::add_books(&mut stats, &read("books.tsv.gz")?)?;
    let compounds = corpus::compounds(&words);
    let mut sources = HashMap::new();
    corpus::augment(
        &mut stats,
        &read("chat-g.gz")?,
        &compounds,
        &mut sources,
        corpus::Kind::Dialogue,
    )?;
    corpus::augment(
        &mut stats,
        &read("press-g.gz")?,
        &compounds,
        &mut sources,
        corpus::Kind::Article,
    )?;
    // Discard very rare triples from the large encyclopedic source before
    // constructing skip pairs. Keep every conversational training example.
    stats
        .grams
        .retain(|&k, n| k < 1 << 42 || k >> 63 != 0 || *n >= 8);
    supplement::skip_pairs(&mut stats)?;
    corpus::profiles(&mut stats, sources)?;
    corpus::add_associations(&mut stats, &read("associations.gz")?)?;
    classes::train(&lexical, &training, &mut stats)?;
    corpus::topics(&mut stats, &read("topics.txt")?)?;
    for (k, n) in bonuses {
        let metadata = stats.grams.entry(k).or_default();
        *metadata = (*metadata & 0xffff) | (((*metadata >> 16).max(n)) << 16);
    }
    for k in names {
        *stats.grams.entry(k).or_default() |= 1 << 15;
    }
    stats.write(&models.join("zh.qlm"))?;
    ensure!(
        dictionary::LanguageModel::open(&models.join("zh.qlm"))?.available(),
        "the generated statistical language model is empty"
    );
    if examples.is_some() {
        return Ok(());
    }
    paths::atomic_write(
        &models.join("zh.qnn"),
        &crate::engine::neural::train(&training, &primary),
        true,
    )?;
    for file in [
        "dictionaries/base.qd",
        "dictionaries/developer.qd",
        "models/zh.qlm",
        "models/zh.qnn",
    ] {
        manifest.push_str(&format!(
            "{:x}  {file}\n",
            Sha256::digest(fs::read(output.join(file))?)
        ));
    }
    paths::atomic_write(&output.join("manifest.txt"), manifest.as_bytes(), true)?;
    paths::atomic_write(
        &output.join("tatoeba-authors.txt"),
        authors
            .into_iter()
            .collect::<Vec<_>>()
            .join("\n")
            .as_bytes(),
        true,
    )
}

use crate::{
    config::Config,
    engine::{
        Resources, Snapshot,
        session::{Key, Session},
    },
};
use std::time::Instant;

// Runtime input may fall back to dictionary-only ranking. A measurement
// must have every requested model before the first keystroke is scored.
fn require_models(resources: &Resources, cfg: &Config) -> Result<()> {
    ensure!(
        resources.model.available(),
        "statistical language model models/zh.qlm is missing, corrupt or empty"
    );
    ensure!(
        !cfg.rerank || resources.reranker.is_some(),
        "neural reranking requires a valid models/zh.qnn"
    );
    Ok(())
}

fn engine(paths: &paths::AppPaths, cfg: Config) -> Result<Snapshot> {
    let resources = Resources::load(&paths.resource_dir, &cfg)?;
    require_models(&resources, &cfg)?;
    Ok(Snapshot::new(cfg, Some(resources)))
}

fn replay(paths: &paths::AppPaths, raw: &str, config: Option<PathBuf>) -> Result<()> {
    let cfg = if let Some(path) = config {
        Config::parse(&fs::read_to_string(path)?)?
    } else {
        Config::default()
    };
    let resources = Resources::load(&paths.resource_dir, &cfg)?;
    if let Err(error) = require_models(&resources, &cfg) {
        eprintln!("warning · {error}. Replaying with available resources only.");
    }
    let snap = Snapshot::new(cfg, Some(resources));
    let mut session = Session::new(&snap);
    let mut shown = String::new();
    for c in raw.chars() {
        let key = match c {
            ' ' => Key::Space,
            '\n' => Key::Enter,
            _ => Key::Char(c),
        };
        let action = session.handle(key, 0, 0, &snap);
        if !action.handled {
            shown.push(c);
        }
        if let Some(s) = action.commit {
            shown.push_str(&s);
        }
    }
    let (input, cursor) = session.preedit();
    use std::io::Write;
    let mut output = format!("committed {shown}\npreedit {input} @ {cursor}\n");
    for (i, c) in session
        .candidates
        .iter()
        .take(session.page_size())
        .enumerate()
    {
        use std::fmt::Write;
        writeln!(
            &mut output,
            "{}  {}  {:?}  0..{}",
            i + 1,
            c.text,
            c.kind,
            c.end
        )?;
    }
    match std::io::stdout().lock().write_all(output.as_bytes()) {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        other => Ok(other?),
    }
}

fn distance(a: &str, b: &str) -> usize {
    let mut row: Vec<_> = (0..=b.chars().count()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, y) in b.chars().enumerate() {
            let d = (row[j] + 1)
                .min(row[j + 1] + 1)
                .min(prev + usize::from(x != y));
            prev = row[j + 1];
            row[j + 1] = d;
        }
    }
    *row.last().unwrap()
}

#[derive(Clone, Copy, Default)]
struct Hits {
    rows: usize,
    first: usize,
    five: usize,
    errors: usize,
    chars: usize,
}

impl Hits {
    fn score(&mut self, answers: &[&str], results: &[String]) -> bool {
        let got = results.first().map(String::as_str).unwrap_or("");
        let correct = answers.contains(&got);
        self.first += usize::from(correct);
        self.five += usize::from(results.iter().any(|s| answers.contains(&s.as_str())));
        self.errors += answers
            .iter()
            .map(|answer| distance(got, answer))
            .min()
            .unwrap();
        self.chars += answers[0].chars().count();
        correct
    }

    fn merge(&mut self, other: Self) {
        self.rows += other.rows;
        self.first += other.first;
        self.five += other.five;
        self.errors += other.errors;
        self.chars += other.chars;
    }
}

impl std::fmt::Display for Hits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "n={}", self.rows)?;
        if self.rows != 0 {
            write!(
                f,
                " top1={:.2}% top5={:.2}% CER={:.2}%",
                self.first as f64 * 100. / self.rows as f64,
                self.five as f64 * 100. / self.rows as f64,
                self.errors as f64 * 100. / self.chars as f64
            )?;
        }
        Ok(())
    }
}

/// A deterministic context-free ranker returns the same list for each
/// occurrence of a given code. For distinct, single-reference examples its
/// best possible hit count is the sum of min(k, distinct answers) per code.
/// Multiple allowed answers can overlap, so skip this bound in that case.
#[derive(Default)]
struct Coverage<'a> {
    seen: BTreeSet<(&'a str, &'a str)>,
    by_input: HashMap<&'a str, Hits>,
    multiple_answers: bool,
}
impl<'a> Coverage<'a> {
    fn add(&mut self, raw: &'a str, answers: &'a str) -> Option<&mut Hits> {
        if !self.seen.insert((raw, answers)) {
            return None;
        }
        self.multiple_answers |= answers.contains('|');
        let hits = self.by_input.entry(raw).or_default();
        hits.rows += 1;
        Some(hits)
    }
    fn ceiling(&self, k: usize) -> Option<usize> {
        (!self.multiple_answers).then(|| self.by_input.values().map(|v| v.rows.min(k)).sum())
    }
    // Group after replay so even non-adjacent rows with the same input are
    // counted together. One row may itself allow several equivalent answers.
    fn split(&self) -> (Hits, Hits) {
        let (mut single, mut repeated) = (Hits::default(), Hits::default());
        for &hits in self.by_input.values() {
            if hits.rows == 1 {
                single.merge(hits);
            } else {
                repeated.merge(hits);
            }
        }
        (single, repeated)
    }
}

fn evaluate(
    paths: &paths::AppPaths,
    file: &Path,
    misses: bool,
    rerank: bool,
    require_targets: bool,
) -> Result<()> {
    let snap = engine(
        paths,
        Config {
            learning: false,
            rerank,
            ..Default::default()
        },
    )?;
    let source = fs::read_to_string(file)?;
    let mut coverage = BTreeMap::<&str, Coverage>::new();
    let mut ranks = BTreeMap::<&str, [usize; 4]>::new();
    for (i, line) in source.lines().enumerate() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        let fields: Vec<_> = line.split('\t').collect();
        ensure!(
            fields.len() == 3 && fields.iter().all(|s| !s.is_empty()),
            "invalid row {}",
            i + 1
        );
        let (class, raw) = (fields[0], fields[1]);
        let answers: Vec<_> = fields[2].split('|').collect();
        ensure!(
            answers.iter().all(|s| !s.is_empty()),
            "empty answer on line {}",
            i + 1
        );
        if require_targets {
            acceptance::validate(class, raw, &answers, i + 1)?;
        }
        let hits = coverage
            .entry(class)
            .or_default()
            .add(raw, fields[2])
            .with_context(|| format!("duplicate input on line {}", i + 1))?;
        let mut s = Session::new(&snap);
        let mut literal = String::new();
        for c in raw.chars() {
            let a = s.handle(
                if c == ' ' { Key::Space } else { Key::Char(c) },
                0,
                0,
                &snap,
            );
            if !a.handled {
                literal.push(c);
            }
            if let Some(t) = a.commit {
                literal.push_str(&t);
            }
        }
        let remaining = s.preedit().0.len();
        let mut results = s
            .candidates
            .iter()
            .take(5)
            .map(|c| {
                if c.end == remaining {
                    format!("{literal}{}", c.text)
                } else {
                    String::new()
                }
            })
            .collect::<Vec<_>>();
        if class == "literal" {
            if let Some(t) = s.handle(Key::Enter, 0, 0, &snap).commit {
                literal.push_str(&t);
            }
            results = vec![std::mem::take(&mut literal)];
        }
        let correct = hits.score(&answers, &results);
        // Preserve the original first-page scoring and diagnostic format.
        // Separately distinguish late candidates from absent conversions.
        let bucket = if correct {
            0
        } else if results.iter().any(|v| answers.contains(&v.as_str())) {
            1
        } else if class != "literal"
            && s.candidates.iter().skip(5).any(|c| {
                c.end == remaining
                    && answers
                        .iter()
                        .any(|answer| answer.strip_prefix(&literal) == Some(c.text.as_str()))
            })
        {
            2
        } else {
            3
        };
        ranks.entry(class).or_default()[bucket] += 1;
        if misses && !correct {
            println!(
                "miss {} · {class} · {raw} · {} · {results:?}",
                i + 1,
                fields[2]
            );
        }
    }
    ensure!(!coverage.is_empty(), "no evaluation rows");
    let mut totals = BTreeMap::new();
    for (name, counts) in coverage {
        let (single, repeated) = counts.split();
        let mut total = single;
        total.merge(repeated);
        if require_targets {
            totals.insert(name, total);
        }
        let n = total.rows;
        let bound = match (counts.ceiling(1), counts.ceiling(5)) {
            (Some(one), Some(five)) => format!(
                " fixed-top1-limit={:.2}% fixed-top5-limit={:.2}%",
                one as f64 * 100. / n as f64,
                five as f64 * 100. / n as f64
            ),
            _ => String::new(),
        };
        let unique = counts.by_input.len();
        println!("{name} {total} unique-inputs={unique}{bound}");
        let [first, page, later, absent] = ranks[name];
        println!("ranks {name} first={first} positions-2-5={page} later={later} absent={absent}");
        if repeated.rows != 0 {
            println!(
                "by-input {name} repeated-inputs={} single-row=[{single}] repeated=[{repeated}]",
                unique - single.rows
            );
        }
    }
    if rerank {
        report_model(&snap);
    }
    if require_targets {
        acceptance::require(&totals)?;
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn same_code_different_answers_limit_fixed_rankings() {
    let mut cases = Coverage::default();
    for answer in ["天", "田", "提案", "甜", "填", "添"] {
        assert!(cases.add("tian", answer).is_some());
    }
    assert!(cases.add("ti'an", "提案").is_some());
    assert!(cases.add("tian", "天").is_none());
    assert_eq!(cases.ceiling(1), Some(2));
    assert_eq!(cases.ceiling(5), Some(6));
    assert!(cases.add("tian", "天|添").is_some());
    assert_eq!(cases.ceiling(5), None);
}

#[cfg(test)]
#[test]
fn separate_repeated_inputs_without_changing_row_or_character_weights() {
    let mut cases = Coverage::default();
    for (raw, answer, results) in [
        ("tian", "天", vec!["天".into(), "提案".into()]),
        ("ti'an", "提案|提案书", vec!["提案书".into()]),
        ("tian", "提案", vec!["天".into(), "提案".into()]),
    ] {
        let hits = cases.add(raw, answer).unwrap();
        hits.score(&answer.split('|').collect::<Vec<_>>(), &results);
    }
    let (single, repeated) = cases.split();
    assert_eq!(
        single.to_string(),
        "n=1 top1=100.00% top5=100.00% CER=0.00%"
    );
    assert_eq!(
        repeated.to_string(),
        "n=2 top1=50.00% top5=100.00% CER=66.67%"
    );
    let mut total = single;
    total.merge(repeated);
    assert_eq!(total.to_string(), "n=3 top1=66.67% top5=100.00% CER=40.00%");
    assert_eq!(Hits::default().to_string(), "n=0");
}

fn report_model(snap: &Snapshot) {
    let (queued, ready) = crate::engine::neural::metrics::counts();
    let loaded = snap
        .resources
        .as_ref()
        .is_some_and(|r| r.reranker.is_some());
    println!("rerank loaded={loaded} submitted={queued} ready-before-display={ready}");
}

fn benchmark(
    paths: &paths::AppPaths,
    events: usize,
    starts: usize,
    rerank: bool,
    completion: bool,
) -> Result<()> {
    ensure!(
        (1..=10_000_000).contains(&events) && starts <= 1000,
        "invalid sample size"
    );
    let start = || {
        engine(
            paths,
            Config {
                learning: false,
                rerank,
                completion,
                ..Default::default()
            },
        )
    };
    let mut initialization = vec![];
    for _ in 0..starts {
        let before = Instant::now();
        let snap = start()?;
        std::hint::black_box(Session::new(&snap));
        initialization.push(before.elapsed().as_nanos());
    }
    if !initialization.is_empty() {
        percentiles("initialize resources", &mut initialization);
    }
    let snap = start()?;
    let mut sessions = [Session::new(&snap), Session::new(&snap)];
    let cases = [
        ("nihao", "你好"),
        ("woqudonghai'an", "我去东海岸"),
        ("bashi", "巴士"),
        ("jintiantianqihenhao", "今天天气很好"),
        ("shengjiDockerbanben", "升级Docker版本"),
        ("xinjiapo", "新加坡"),
        ("zhangyijichang", "樟宜机场"),
        ("nihhao", "你好"),
        ("womendaditie", "我们搭地铁"),
        ("woxihuanxuexizhongwen", "我喜欢学习中文"),
        (
            "jintiantianqihenhaowoxihuanxuexizhongwen",
            "今天天气很好我喜欢学习中文",
        ),
    ];
    let mut times = Vec::with_capacity(events);
    let mut commits = 0;
    for (i, (raw, expected)) in cases.iter().cycle().enumerate() {
        let previous = &mut sessions[1 - i % 2];
        previous.blur();
        ensure!(
            !previous.handle(Key::Space, 0, 0, &snap).handled,
            "inactive window consumed a key"
        );
        let s = &mut sessions[i % 2];
        s.focus(None, None, &snap);
        for c in raw.chars() {
            let before = Instant::now();
            let event = s.handle(Key::Char(c), 0, 0, &snap);
            times.push(before.elapsed().as_nanos());
            ensure!(
                event.handled && event.commit.is_none(),
                "premature commit in {raw}"
            );
        }
        let before = Instant::now();
        let event = s.handle(Key::Space, 0, 0, &snap);
        times.push(before.elapsed().as_nanos());
        ensure!(
            event.commit.as_deref() == Some(expected) && !s.composing(),
            "incorrect commit in {raw}: {:?}",
            event.commit
        );
        commits += 1;
        if times.len() >= events {
            break;
        }
    }
    percentiles("engine event", &mut times);
    println!("verified submissions={commits}");
    // Four consecutive initials can involve two dense initials lists.
    // Time the final lookup separately so it cannot hide in the median.
    let mut dense = Vec::new();
    for raw in ["zszs", "jzjs", "shzh", "xjgs", "gsgp"]
        .iter()
        .cycle()
        .take(events.min(1000))
    {
        let mut s = Session::new(&snap);
        for (index, key) in raw.char_indices() {
            let before = Instant::now();
            let event = s.handle(Key::Char(key), 0, 0, &snap);
            if index == 3 {
                dense.push(before.elapsed().as_nanos());
            }
            ensure!(
                event.handled && event.commit.is_none(),
                "unexpected commit in {raw}"
            );
        }
        ensure!(!s.candidates.is_empty(), "no candidates for {raw}");
    }
    percentiles("fourth initial", &mut dense);
    if rerank {
        report_model(&snap);
    }
    Ok(())
}
fn percentiles(name: &str, samples: &mut [u128]) {
    samples.sort_unstable();
    let at = |percent: usize| samples[(samples.len() * percent).div_ceil(100) - 1] as f64 / 1e6;
    println!(
        "{name} n={} P50={:.3}ms P95={:.3}ms P99={:.3}ms max={:.3}ms",
        samples.len(),
        at(50),
        at(95),
        at(99),
        at(100)
    );
}
