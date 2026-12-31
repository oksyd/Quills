# Quills distribution and third-party notices

Copyright 2026 Quills contributors

The [Apache License 2.0](https://www.apache.org/licenses/LICENSE-2.0) covers the original Quills code, user interface and icons. The full licence text is in `LICENSE` at the root of the source tree and in `/usr/share/doc/quills/copyright` after installation.

Dictionaries, models and third-party materials retain their respective licences. Names and trademarks belong to their respective owners. The data providers do not endorse Quills.

The Quills wordmark uses vector outlines of glyphs from Linux Libertine O Bold. Linux Libertine © 2003–2009 Philipp H. Poll, SIL Open Font License 1.1. The package does not include the font file.

## CC-CEDICT

© CC-CEDICT contributors. Published by MDBG. Referenced work CEDICT, copyright © 1997, 1998 Paul Andrew Denisowski.

[Project and downloads](https://www.mdbg.net/chinese/dictionary?page=cc-cedict) · [Source dictionary](https://www.mdbg.net/chinese/export/cedict/cedict_1_0_ts_utf-8_mdbg.txt.gz) · [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/)

The header of MDBG’s UTF-8 text snapshot lists 125,680 entries dated 2026-12-29. Quills retains usable Chinese headwords, their traditional forms and pronunciations without tone marks. It merges duplicates, omits definitions, recalculates frequencies, adds headwords and pronunciations, and compiles the result in its own format. The resulting base dictionary `dictionaries/base.qd` is available under the same CC BY-SA 4.0 terms.

## Tatoeba

© [Tatoeba](https://tatoeba.org/) contributors. [Terms of use](https://tatoeba.org/en/terms_of_use) · [CC BY 2.0 France](https://creativecommons.org/licenses/by/2.0/fr/) · [Mandarin corpus](https://downloads.tatoeba.org/exports/per_language/cmn/cmn_sentences_detailed.tsv.bz2)

Quills recompresses the 89,567 detailed records from the 2026-12-26 snapshot as `cmn.tsv.gz`, preserving each sentence’s ID, author and date. The original sentences are available at `https://tatoeba.org/en/sentences/show/{sentence_id}`. The file `tatoeba-authors.txt` lists each contributor once. Training excludes unattributed records and authors reserved for evaluation. Quills converts common traditional characters to simplified forms, counts occurrences within runs of Chinese characters and trains the character model and optional ranking model. The package contains no lookup table of original sentences.

## Chinese Wikinews

Credit goes to 维基新闻 (Chinese Wikinews) and the contributors to each article. [Copyright notice](https://zh.wikinews.org/zh-hans/Wikinews:%E7%89%88%E6%9D%83%E4%BF%A1%E6%81%AF) · [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) · [Chinese Wikinews dump dated 2026-12-01](https://dumps.wikimedia.org/zhwikinews/20261201/zhwikinews-20261201-pages-articles.xml.bz2)

Quills collects Chinese character counts from non-redirect pages in the main namespace. It skips images, templates and some markup, converts recognised numbers to their Chinese readings, filters the counts by frequency and gives them less weight. The aggregate data includes page and revision IDs for 10,357 pages, 39,294 word frequency entries and 760,855 character count entries. In each `P` row, the second column gives the page ID and the third gives the revision ID. See `https://zh.wikinews.org/w/index.php?curid={page_id}&action=history` for contributors and `https://zh.wikinews.org/w/index.php?oldid={revision_id}` for the corresponding revision. The package excludes the original articles.

## Chinese Wikipedia

© Contributors to the individual articles on [Chinese Wikipedia](https://zh.wikipedia.org/). [Section 7 of the Terms of Use](https://foundation.wikimedia.org/wiki/Policy:Terms_of_Use/zh-hans) · [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/) · [First article dump shard dated 2026-12-01](https://dumps.wikimedia.org/zhwiki/20261201/zhwiki-20261201-pages-articles-multistream1.xml-p1p187712.bz2)

Quills extracts article text from non-redirect pages, normalises simplified and traditional forms, converts quantities and years to their Chinese readings, and filters word frequencies and character n-grams of lengths one to three. The aggregate data includes page and revision IDs for 40,829 pages, 94,920 word frequency entries and 4,958,402 character count entries. Use the page and revision IDs in `P` rows with `https://zh.wikipedia.org/w/index.php?curid={page_id}&action=history` and `https://zh.wikipedia.org/w/index.php?oldid={revision_id}`, respectively. The DEB includes `/usr/share/doc/quills/wikimedia.tsv.gz`, which lists revision and contributor history links for both Wikimedia sources, one record per line.

Quills also extracts titles of two to four Chinese characters from the [Wikipedia title index for the same date](https://dumps.wikimedia.org/zhwiki/20261201/zhwiki-20261201-pages-articles-multistream-index.txt.bz2). After deduplication by simplified form, `titles.tsv.gz` contains 985,158 short titles and their page IDs. Quills uses them only to count adjacent character pairs. The index omits revision IDs, so `wikimedia.tsv.gz` lists only contributor history links for these titles.

Quills also extracts character four-grams from both Wikimedia article collections. After excluding overlaps with evaluation samples, it combines these counts with the Chinese news four-gram counts from Multilingual Open Text described below and stores them in `press-g.gz`. The page and revision IDs are the same as above.

Quills distributes `wiki.tsv.gz`, `titles.tsv.gz`, `press-g.gz`, the combined base dictionary `dictionaries/base.qd` and the statistical model `models/zh.qlm` under CC BY-SA 4.0. Training for the optional neural network weights used no Wikimedia data.

## Google Books

Quills uses the [Simplified Chinese word pair counts, v3, 20200217](https://storage.googleapis.com/books/ngrams/books/datasetsv3.html) from the [Google Books Ngram Viewer](https://books.google.com/ngrams). See the [usage notes](https://books.google.com/ngrams/info). Quills reads the first million lines of each of six shards, skipping duplicate counts with part-of-speech tags and entries containing anything other than Chinese characters. It retains 1,074,309 pairs with at most five characters per word and at least 40 occurrences per pair from 1980 onwards. The file `books.tsv.gz` records only the word forms and aggregate counts. Character bigrams and trigrams that cross word boundaries supplement the statistical model.

## SUBTLEX-CH

© 2010 Qing Cai and Marc Brysbaert. [SUBTLEX-CH, PLOS ONE 5(6), e10729](https://doi.org/10.1371/journal.pone.0010729) · [Files S1](https://doi.org/10.1371/journal.pone.0010729.s002) · [PLOS licensing and attribution](https://journals.plos.org/plosone/s/licenses-and-copyright)

Quills converts the article’s supplementary file `SUBTLEX-CH-WF`, available under a Creative Commons Attribution licence, to UTF-8 and recompresses it as `dialogue.tsv.gz`. It uses word forms, frequencies and the number of works containing each word to estimate everyday spoken usage. It does not use the original subtitles.

## jieba word frequency list

Quills compresses `jieba/dict.txt` from the [jieba 0.42.1 source archive](https://pypi.org/project/jieba/0.42.1/#files) as `lexical.txt.gz`. It uses only word forms, counts and part-of-speech tags. Quills generates its own Pinyin readings, simplified and traditional mappings, and final weights. It does not link to the segmenter or hidden Markov model. The upstream [licence](https://github.com/fxsjy/jieba/blob/67fa2e36e72f69d9134b8a1037b83fbb070b9775/LICENSE) follows.

```text
The MIT License (MIT)

Copyright (c) 2013 Sun Junyi

Permission is hereby granted, free of charge, to any person obtaining a copy of
this software and associated documentation files (the "Software"), to deal in
the Software without restriction, including without limitation the rights to
use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software is furnished to do so,
subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS
FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER
IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
```

## Local data, builds and dependencies

The project maintains `common.tsv` for additional common words and `developer.tsv` for technical spellings. Quills uses `technology.txt` to select technical hints from existing Chinese entries for `dictionaries/developer.qd`, available under CC BY-SA 4.0. The file `context.tsv` contains hand-written word combinations and prior counts. The files `compositions.tsv`, `entities.txt` and `topics.txt` supply word weights for sentence composition, names and topic groups, respectively. The file `primary.tsv` specifies default readings without tones for 47 entries with multiple pronunciations. See `manifest.txt` for input and output checksums, tool versions and format versions. The same Rust crate contains the compilation, training and evaluation code. Quills requires no dictionary or model downloads at runtime. It uses HSK 3.0, TBCL, AISHELL-1 and AFQMC for evaluation replay or to exclude duplicate samples. Quills extracts no training frequencies from these datasets and distributes none of the original evaluation text.

Quills builds SQLite with `rusqlite`. See [SQLite copyright](https://sqlite.org/copyright.html).

The DEB includes `/usr/share/doc/quills/dependencies.txt.gz`. Based on `Cargo.lock` and Cargo metadata for the target platform, it lists dependencies, versions and upstream licence identifiers, and includes the licence and notice files from each crate. Original third-party sources are available at `https://crates.io/crates/{crate}/{version}`. The licences listed for development dependencies do not determine the licence of Quills itself.

## wordfreq Chinese word frequencies

Robyn Speer and contributors, [wordfreq 3.1.1](https://pypi.org/project/wordfreq/3.1.1/#user-content-license). Quills extracts words of one to six Chinese characters with a Zipf frequency of at least 2.00 from `wordfreq/data/large_zh.msgpack.gz` in the [source archive](https://pypi.org/project/wordfreq/3.1.1/#files). It removes duplicates and stores frequencies as integers in hundredths of a Zipf unit. Both the source data and the converted frequency table are available under [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/). Quills does not incorporate wordfreq code.

The upstream Chinese counts draw on contributions to Wikipedia, [OPUS OpenSubtitles 2018](https://opus.nlpl.eu/OpenSubtitles.php) (from [OpenSubtitles](https://www.opensubtitles.org/)), SUBTLEX, NewsCrawl, GlobalVoices, [Google Books Ngram Viewer](https://books.google.com/ngrams), OSCAR, Twitter and the jieba word list, among other sources. See the [source notes](https://pypi.org/project/wordfreq/3.1.1/#user-content-sources-and-supported-languages).

[SUBTLEX](http://crr.ugent.be/programs-data/subtitle-frequencies) is a freely available collection of word frequency data compiled by Marc Brysbaert and colleagues. Qing Cai and Marc Brysbaert compiled the Chinese dataset [SUBTLEX-CH](https://doi.org/10.1371/journal.pone.0010729). The terms recorded by wordfreq require users of these data to credit the SUBTLEX authors and state explicitly that the data are freely available.

## Haidass Chat 2.0 synthetic Chinese dialogue

DALabCommunity, [Haidass Chat 2.0 Unified Bilingual Dataset](https://huggingface.co/datasets/DALabCommunity/Haidass-Chat-2.0-146M-Data/blob/1215c7d20ee5e1a8c0e7b4111a13b65278da9e77/README.md), [Apache License 2.0](https://www.apache.org/licenses/LICENSE-2.0).

Quills uses Chinese dialogue shards 00 to 03 from commit `1215c7d20ee5e1a8c0e7b4111a13b65278da9e77`. The dataset authors generated these dialogues synthetically. Quills extracts runs of Chinese characters from each message and excludes exact and near matches to evaluation samples. It counts sequences of one to four characters and drops low-frequency entries to produce `chat-g.gz`. It also measures associations between non-adjacent characters within the same clauses to produce `associations.gz`. The package contains statistics compiled by Quills. It includes neither upstream model weights nor the original dialogues.

## Multilingual Open Text Chinese news

Chester Palen-Michel, June Kim and Constantine Lignos, Brandeis University Broadening Linguistic Technologies Lab. [Multilingual Open Text Release 1: Public Domain News in 44 Languages](https://aclanthology.org/2022.lrec-1.224/), LREC 2022, pp. 2080–2089, European Language Resources Association. The corpus is available under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).

Quills uses the [Chinese news archive](https://github.com/bltlab/mot/releases/download/v1.11/cmn_voachinese.tgz) from [MOT v1.11](https://github.com/bltlab/mot/releases/tag/v1.11). It extracts body paragraphs from 285,579 Chinese articles by Voice of America in `cmn_voachinese/article/`. Each record in the archive gives the original link and credits in its `url` and `authors` fields. Quills converts recognised numbers to their Chinese readings, splits the text into runs of Chinese characters and excludes exact and near matches to evaluation samples. It counts sequences of one to four characters and drops low-frequency entries to produce `press-g.gz`. The package excludes the original articles.
