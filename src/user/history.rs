//! Adapt to user input and correction history.
//!
//! It can also provide new words learned from user interactions.

use std::{
    collections::{
        BTreeMap,
        btree_map::{Entry, Iter as BTreeIter},
    },
    fs::File,
    io::{BufRead, BufReader, Write},
    path::Path,
};

use log::error;
use scoped_error::{bail, expect_error, impl_context_error};

use crate::{
    bare::{BareDecoder, BareEncoder},
    dictionary::{LookupStrategy, StringTable, TrieBuf, TrieIter, WordId},
    zhuyin::{Syllable, SyllableVec},
};

/// Small dynamic unigram and bigram model with generation based decay.
#[derive(Debug)]
pub struct UserHistory {
    string_table: StringTable,
    half_life: u32,
    generation: u64,
    unigrams: TrieBuf<UniEntry>,
    bigrams: BTreeMap<(WordId, WordId), BiEntry>,
    unigram_total: f64,
    unigram_total_last_gen: u64,
    /// prev_wid -> (total, last_gen)
    bigram_totals: BTreeMap<WordId, (f64, u64)>,
}

/// Parameters of the user history dictionary.
#[derive(Debug)]
pub struct UserHistoryParam {
    pub half_life: u32,
    pub generation: u64,
    pub unigram_total: f64,
    pub unigram_total_last_gen: u64,
}

/// A single unigram entry.
#[derive(Debug, Clone, Copy)]
pub struct UniEntry {
    /// The [`WordId`] of the entry.
    pub wid: WordId,
    /// The decayed unigram counter.
    pub count: f32,
    /// The last generation this entry was observed.
    pub last_gen: u64,
}

/// A single bigram entry.
#[derive(Debug, Clone, Copy)]
pub struct BiEntry {
    /// The decayed bigram counter.
    pub count: f32,
    /// The last generation this entry was observed.
    pub last_gen: u64,
}

/// An iterator that returns all unigram entries in the dictionary.
#[derive(Debug)]
pub struct UniEntryIter<'a> {
    inner: TrieIter<'a, UniEntry>,
    pending: Option<(SyllableVec, &'a [UniEntry])>,
}

/// An iterator that returns all bigram entries in the dictionary.
#[derive(Debug)]
pub struct BiEntryIter<'a> {
    inner: BTreeIter<'a, (WordId, WordId), BiEntry>,
}

/// Whether the observation is from acceptance or user correction.
#[derive(Debug, Clone, Copy)]
pub enum HistoryKind {
    Accept,
    Correct,
}

impl UserHistory {
    /// The default half life (generation) for counter decay.
    pub const HALF_LIFE: u32 = 50_000;
    /// The threshold to prune entries with low usage.
    pub const PRUNE_EPS: f32 = 0.25;
    /// The minimum samples for confident unigram probability.
    pub const UNIGRAM_THRESHOLD: f64 = 100_000.0;
    /// The minimum samples for confident bigram probability.
    pub const BIGRAM_THRESHOLD: f64 = 100_000.0;

    /// Returns an empty HistoryDict.
    pub fn new(string_table: StringTable) -> UserHistory {
        UserHistory {
            string_table,
            half_life: Self::HALF_LIFE,
            generation: 0,
            unigrams: TrieBuf::new(),
            bigrams: BTreeMap::new(),
            unigram_total: 0.0,
            unigram_total_last_gen: 0,
            bigram_totals: BTreeMap::new(),
        }
    }
    /// Initialize an empty HistoryDict on the filesystem.
    ///
    /// If a file already exists then it will be truncated.
    pub fn init<P: AsRef<Path>>(path: P) -> Result<(), UserHistoryError> {
        expect_error("Failed to initialize HistoryDict", || {
            let dict = Self::new(StringTable::new());
            let file = File::create(path)?;
            dict.to_writer(file)?;
            Ok(())
        })
    }
    /// Open an HistoryDict file and read from it.
    pub fn open<P: AsRef<Path>>(
        path: P,
        string_table: StringTable,
    ) -> Result<UserHistory, UserHistoryError> {
        expect_error("Failed to open user history dictionary", || {
            let file = File::open(path)?;
            let reader = BufReader::new(file);
            Ok(UserHistory::from_reader(reader, string_table)?)
        })
    }
    /// Reads history dict from the IO stream.
    pub fn from_reader<R: BufRead>(
        reader: R,
        string_table: StringTable,
    ) -> Result<UserHistory, UserHistoryError> {
        expect_error("Failed to parse history dict", || {
            let mut decoder = BareDecoder::new(reader);

            // Read file magic
            let magic = decoder.read_data_exact(4)?;
            if magic != b"CHHD" {
                bail!("Invalid file header");
            }
            // Read HistoryDictFile union version
            let version = decoder.read_uint()?;
            if version != 0 {
                bail!("Incompatible file format: {version}, expected: 0");
            }
            let half_life = decoder.read_u32()?;
            let generation = decoder.read_u64()?;
            let unigram_total = decoder.read_f64()?;
            let unigram_total_last_gen = decoder.read_u64()?;

            let num_extensions = decoder.read_uint()?;
            // Ignore all unknown extensions
            for _ in 0..num_extensions {
                let tag = decoder.read_tag()?;
                if tag.is_critical() {
                    error!("Unknown critical extension tag {tag}");
                }
                let _data = decoder.skip_data()?;
            }

            let word_count = decoder.read_uint()? as u32;
            let mut file_wid_map = BTreeMap::new();
            for file_wid in 0..word_count {
                let raw_word = decoder.read_data()?;
                let word = str::from_utf8(&raw_word)?;
                let wid = string_table.intern(word);
                file_wid_map.insert(file_wid, wid);
            }

            let uni_count = decoder.read_uint()?;
            let mut unigrams = TrieBuf::new();
            for _ in 0..uni_count {
                let len = decoder.read_uint()? as usize;
                if len > SyllableVec::MAX_LEN {
                    bail!(
                        "Syllable length too long. Max is {} but read {}",
                        SyllableVec::MAX_LEN,
                        len
                    );
                }
                let mut syllables = SyllableVec::new();
                for _ in 0..len {
                    let syl = Syllable::try_from(decoder.read_u16()?)?;
                    syllables.push(syl)?;
                }
                let file_wid = decoder.read_u32()?;
                let count = decoder.read_f32()?;
                let last_gen = decoder.read_u64()?;
                if let Some(&wid) = file_wid_map.get(&file_wid) {
                    unigrams.get_or_insert_mut(&syllables).push(UniEntry {
                        wid,
                        count,
                        last_gen,
                    });
                };
            }

            let bi_count = decoder.read_uint()?;
            let mut bigrams = BTreeMap::new();
            for _ in 0..bi_count {
                let file_prev_wid = decoder.read_u32()?;
                let file_wid = decoder.read_u32()?;
                let count = decoder.read_f32()?;
                let last_gen = decoder.read_u64()?;
                if let (Some(&prev_wid), Some(&wid)) = (
                    file_wid_map.get(&file_prev_wid),
                    file_wid_map.get(&file_wid),
                ) {
                    bigrams.insert((prev_wid, wid), BiEntry { count, last_gen });
                };
            }

            let mut bigram_totals = BTreeMap::new();
            for ((prev_wid, _), e) in &bigrams {
                let c_eff = effective_count_f64(e.count as f64, generation, e.last_gen, half_life);
                let (t, lg) = bigram_totals.entry(*prev_wid).or_insert((0.0, 0));
                *t += c_eff;
                *lg = (*lg).max(e.last_gen);
            }

            Ok(UserHistory {
                string_table,
                half_life,
                generation,
                unigrams,
                bigrams,
                unigram_total,
                unigram_total_last_gen,
                bigram_totals,
            })
        })
    }
    /// Writes the history dictionary in binary format to `writer`.
    pub fn to_writer<W: Write>(&self, writer: W) -> Result<(), UserHistoryError> {
        expect_error("Unable to serialize the history dictionary", || {
            let mut encoder = BareEncoder::new(writer);

            // Write file magic
            encoder.write_data_exact(b"CHHD")?;
            // Write HistoryDictFile union version
            encoder.write_uint(0)?;
            encoder.write_u32(self.half_life)?;
            encoder.write_u64(self.generation)?;
            encoder.write_f64(self.unigram_total)?;
            encoder.write_u64(self.unigram_total_last_gen)?;
            // Write 0 extensions
            encoder.write_uint(0)?;

            let g = self.generation;
            let h = self.half_life;

            // Pass 1: collect the word table in trie (lexicographic) order.
            let mut wid_file_map = BTreeMap::new();
            let mut words = vec![];
            let mut uni_count = 0;
            for (_, entries) in self.unigrams.iter() {
                for entry in entries {
                    if effective_count(entry.count, g, entry.last_gen, h) < Self::PRUNE_EPS {
                        continue;
                    }
                    uni_count += 1;
                    let e = wid_file_map.entry(entry.wid);
                    if matches!(e, Entry::Vacant(_)) {
                        if let Some(word) = self.string_table.get_text(entry.wid) {
                            e.insert_entry(words.len() as u32);
                            words.push(word);
                        };
                    }
                }
            }
            let mut bi_count = 0;
            for ((prev_wid, wid), entry) in &self.bigrams {
                if effective_count(entry.count, g, entry.last_gen, h) < Self::PRUNE_EPS {
                    continue;
                }
                bi_count += 1;
                let e = wid_file_map.entry(*prev_wid);
                if matches!(e, Entry::Vacant(_)) {
                    if let Some(prev_word) = self.string_table.get_text(*prev_wid) {
                        e.insert_entry(words.len() as u32);
                        words.push(prev_word);
                    };
                }
                let e = wid_file_map.entry(*wid);
                if matches!(e, Entry::Vacant(_)) {
                    if let Some(word) = self.string_table.get_text(*wid) {
                        e.insert_entry(words.len() as u32);
                        words.push(word);
                    };
                }
            }

            // Write words section
            encoder.write_uint(words.len() as u64)?;
            for word in words {
                encoder.write_data(word.as_bytes())?;
            }

            // Write unigrams
            encoder.write_uint(uni_count)?;
            for (syllables, entries) in self.unigrams.iter() {
                let key: &[Syllable] = &syllables;
                for entry in entries {
                    if effective_count(entry.count, g, entry.last_gen, h) < Self::PRUNE_EPS {
                        continue;
                    }
                    encoder.write_uint(key.len() as u64)?;
                    for syl in key {
                        encoder.write_u16(syl.to_u16())?;
                    }
                    let file_wid = wid_file_map.get(&entry.wid).expect("Corrupted state");
                    encoder.write_u32(*file_wid)?;
                    encoder.write_f32(entry.count)?;
                    encoder.write_u64(entry.last_gen)?;
                }
            }

            // Write bigrams
            encoder.write_uint(bi_count)?;
            for ((prev_wid, wid), entry) in &self.bigrams {
                if effective_count(entry.count, g, entry.last_gen, h) < Self::PRUNE_EPS {
                    continue;
                }
                let file_prev_wid = wid_file_map.get(prev_wid).expect("Corrupted state");
                let file_wid = wid_file_map.get(wid).expect("Corrupted state");
                encoder.write_u32(*file_prev_wid)?;
                encoder.write_u32(*file_wid)?;
                encoder.write_f32(entry.count)?;
                encoder.write_u64(entry.last_gen)?;
            }
            Ok(())
        })
    }
    /// Gets the dictionary parameters.
    pub fn params(&self) -> UserHistoryParam {
        UserHistoryParam {
            half_life: self.half_life,
            generation: self.generation,
            unigram_total: self.unigram_total,
            unigram_total_last_gen: self.unigram_total_last_gen,
        }
    }
    /// Returns an iterator that returns all the unigram entries.
    pub fn iter_uni(&self) -> UniEntryIter<'_> {
        UniEntryIter {
            inner: self.unigrams.iter(),
            pending: None,
        }
    }
    /// Returns an iterator that returns all the bigram entries.
    pub fn iter_bi(&self) -> BiEntryIter<'_> {
        BiEntryIter {
            inner: self.bigrams.iter(),
        }
    }
    /// Starts a new generation.
    ///
    /// This should be called per session and the result should be used for all
    /// unigram and bigram observations in the same session.
    pub(crate) fn new_gen(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }
    /// Observes an unigram.
    pub(crate) fn observe_unigram(
        &mut self,
        g: u64,
        syllables: &[Syllable],
        word: &str,
        kind: HistoryKind,
    ) {
        let wid = self.string_table.intern(word);
        let h = self.half_life;
        let inc = match kind {
            HistoryKind::Accept => 1.0,
            HistoryKind::Correct => 10.0,
        };

        let uni_t = self.unigram_total;
        let uni_lg = self.unigram_total_last_gen;

        self.unigram_total = effective_count_f64(uni_t, g, uni_lg, h) + inc as f64;
        self.unigram_total_last_gen = g;

        let uni_entries = self.unigrams.get_or_insert_mut(syllables);
        if let Some(pos) = uni_entries.iter().position(|e| e.wid == wid) {
            let e = &mut uni_entries[pos];
            e.count = effective_count(e.count, g, e.last_gen, h) + inc;
            e.last_gen = g;
        } else {
            uni_entries.push(UniEntry {
                wid,
                count: inc,
                last_gen: g,
            });
        }
    }
    /// Observes a bigram entry.
    pub(crate) fn observe_bigram(&mut self, g: u64, prev: &str, word: &str, kind: HistoryKind) {
        let prev_wid = self.string_table.intern(prev);
        let wid = self.string_table.intern(word);
        let h = self.half_life;
        let inc = match kind {
            HistoryKind::Accept => 1.0,
            HistoryKind::Correct => 500.0,
        };

        match self.bigrams.entry((prev_wid, wid)) {
            Entry::Occupied(mut e) => {
                let e = e.get_mut();
                e.count = effective_count(e.count, g, e.last_gen, h) + inc;
                e.last_gen = g;
            }
            Entry::Vacant(e) => {
                e.insert(BiEntry {
                    count: inc,
                    last_gen: g,
                });
            }
        }
        match self.bigram_totals.entry(prev_wid) {
            Entry::Occupied(mut e) => {
                let (t, lg) = *e.get();
                e.insert((effective_count_f64(t, g, lg, h) + inc as f64, g));
            }
            Entry::Vacant(e) => {
                e.insert((inc as f64, g));
            }
        }
    }
    /// Removes the word from all unigram and bigram entries.
    pub fn remove(&mut self, syllables: &[Syllable], word: &str) {
        let wid = self.string_table.intern(word);
        if let Some(uni_entries) = self.unigrams.get_mut(syllables) {
            if let Some(pos) = uni_entries.iter().position(|e| e.wid == wid) {
                uni_entries.swap_remove(pos);
            }
        }
        self.bigrams
            .retain(|(prev, cur), _| *prev != wid && *cur != wid);
        self.bigram_totals.remove(&wid);
    }
    // Return all words and their history based unigram log10 prob.
    pub(crate) fn unigram(
        &self,
        syllables: &[Syllable],
        strategy: LookupStrategy,
    ) -> Vec<(WordId, f64)> {
        let h = self.half_life;
        let g = self.generation;
        let total_now = effective_count_f64(self.unigram_total, g, self.unigram_total_last_gen, h);
        let denominator = total_now + Self::UNIGRAM_THRESHOLD;

        let score = |e: &UniEntry| {
            let count = effective_count(e.count, g, e.last_gen, h);
            (e.wid, (count as f64 / denominator).log10())
        };

        match strategy {
            LookupStrategy::Standard => self
                .unigrams
                .get(syllables)
                .map(|entries| entries.iter().map(score).collect())
                .unwrap_or_default(),
            LookupStrategy::FuzzyPartialPrefix => self
                .unigrams
                .lookup(syllables, strategy)
                .into_iter()
                .map(score)
                .collect(),
        }
    }
    /// Returns bigram probability in log10 space.
    pub(crate) fn bigram(&self, prev_wid: WordId, wid: WordId) -> f64 {
        let Some(e) = self.bigrams.get(&(prev_wid, wid)) else {
            return f64::NEG_INFINITY;
        };
        let Some(&(t, t_lg)) = self.bigram_totals.get(&prev_wid) else {
            return f64::NEG_INFINITY;
        };
        let c_eff = effective_count(e.count, self.generation, e.last_gen, self.half_life) as f64;
        let t_eff = effective_count_f64(t, self.generation, t_lg, self.half_life);
        (c_eff / (t_eff + Self::BIGRAM_THRESHOLD)).log10()
    }
}

impl Iterator for UniEntryIter<'_> {
    type Item = (SyllableVec, UniEntry);
    fn next(&mut self) -> Option<Self::Item> {
        if self.pending.is_none() {
            self.pending = self.inner.next();
        }
        if let Some(pending) = self.pending {
            let first = pending.1[0];
            if pending.1.len() == 1 {
                self.pending = None;
            } else {
                self.pending = Some((pending.0, &pending.1[1..]));
            }
            return Some((pending.0, first));
        }
        None
    }
}

impl<'a> Iterator for BiEntryIter<'a> {
    type Item = (&'a (WordId, WordId), &'a BiEntry);
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next()
    }
}

// Calculates the effective count using a decay function
//
// # Parameters
// - count: number observed at last generation *lg*
// - g: current generation
// - lg: last seen generation
// - h: half-life
#[inline]
fn decay_factor(dt: u64, h: u32) -> f64 {
    (-(dt as f64) / h as f64).exp2()
}

fn effective_count(count: f32, g: u64, lg: u64, h: u32) -> f32 {
    (count as f64 * decay_factor(g.saturating_sub(lg), h)) as f32
}

fn effective_count_f64(count: f64, g: u64, lg: u64, h: u32) -> f64 {
    count * decay_factor(g.saturating_sub(lg), h)
}

impl_context_error!(pub UserHistoryError);

#[cfg(test)]
mod tests {
    use crate::{syl, zhuyin::Bopomofo};

    use super::*;

    #[test]
    fn unigram_learning_curve() {
        let st = StringTable::new();
        let mut hist = UserHistory::new(st);
        let test = &[
            syl![Bopomofo::C, Bopomofo::TONE4],
            syl![Bopomofo::SH, Bopomofo::TONE4],
        ];

        assert_eq!(hist.unigram(test, LookupStrategy::Standard), vec![]);

        let gen_ = hist.new_gen();
        hist.observe_unigram(gen_, test, "測試", HistoryKind::Accept);
        let log10prob = hist.unigram(test, LookupStrategy::Standard)[0].1;
        assert!(
            (log10prob - -5.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        let gen_ = hist.new_gen();
        hist.observe_unigram(gen_, test, "測試", HistoryKind::Accept);
        let log10prob = hist.unigram(test, LookupStrategy::Standard)[0].1;
        assert!(
            (log10prob - -4.69).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        let gen_ = hist.new_gen();
        hist.observe_unigram(gen_, test, "測試", HistoryKind::Accept);
        let log10prob = hist.unigram(test, LookupStrategy::Standard)[0].1;
        assert!(
            (log10prob - -4.52).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        for _ in 0..1000 {
            let gen_ = hist.new_gen();
            hist.observe_unigram(gen_, test, "測試", HistoryKind::Accept);
        }
        let log10prob = hist.unigram(test, LookupStrategy::Standard)[0].1;
        assert!(
            (log10prob - -2.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );
    }

    #[test]
    fn unigram_learning_curve_correction() {
        let st = StringTable::new();
        let mut hist = UserHistory::new(st);
        let test = &[
            syl![Bopomofo::C, Bopomofo::TONE4],
            syl![Bopomofo::SH, Bopomofo::TONE4],
        ];

        assert_eq!(hist.unigram(test, LookupStrategy::Standard), vec![]);

        let gen_ = hist.new_gen();
        hist.observe_unigram(gen_, test, "測試", HistoryKind::Correct);
        let log10prob = hist.unigram(test, LookupStrategy::Standard)[0].1;
        assert!(
            (log10prob - -4.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        let gen_ = hist.new_gen();
        hist.observe_unigram(gen_, test, "測試", HistoryKind::Correct);
        let log10prob = hist.unigram(test, LookupStrategy::Standard)[0].1;
        assert!(
            (log10prob - -3.70).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        let gen_ = hist.new_gen();
        hist.observe_unigram(gen_, test, "測試", HistoryKind::Correct);
        let log10prob = hist.unigram(test, LookupStrategy::Standard)[0].1;
        assert!(
            (log10prob - -3.52).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );
    }

    #[test]
    fn unigram_decay() {
        let st = StringTable::new();
        let mut hist = UserHistory::new(st);
        let test = &[
            syl![Bopomofo::C, Bopomofo::TONE4],
            syl![Bopomofo::SH, Bopomofo::TONE4],
        ];
        let remove = &[
            syl![Bopomofo::SH, Bopomofo::AN],
            syl![Bopomofo::CH, Bopomofo::U, Bopomofo::TONE2],
        ];
        let gen_ = hist.new_gen();
        hist.observe_unigram(gen_, test, "測試", HistoryKind::Accept);
        let log10prob = hist.unigram(test, LookupStrategy::Standard)[0].1;
        assert!(
            (log10prob - -5.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );
        for _ in 0..50_000 {
            let gen_ = hist.new_gen();
            hist.observe_unigram(gen_, remove, "刪除", HistoryKind::Accept);
        }
        let log10prob = hist.unigram(test, LookupStrategy::Standard)[0].1;
        assert!(
            (log10prob - -5.43).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );
    }

    #[test]
    fn bigram_learning_curve() {
        let st = StringTable::new();
        let test = st.intern("測試");
        let program = st.intern("程式");

        let mut hist = UserHistory::new(st);

        assert!(hist.bigram(test, program).is_infinite());

        let gen_ = hist.new_gen();
        hist.observe_bigram(gen_, "測試", "程式", HistoryKind::Accept);
        let log10prob = hist.bigram(test, program);
        assert!(
            (log10prob - -5.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        let gen_ = hist.new_gen();
        hist.observe_bigram(gen_, "測試", "程式", HistoryKind::Accept);
        let log10prob = hist.bigram(test, program);
        assert!(
            (log10prob - -4.69).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        let gen_ = hist.new_gen();
        hist.observe_bigram(gen_, "測試", "程式", HistoryKind::Accept);
        let log10prob = hist.bigram(test, program);
        assert!(
            (log10prob - -4.52).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        for _ in 0..1000 {
            let gen_ = hist.new_gen();
            hist.observe_bigram(gen_, "測試", "程式", HistoryKind::Accept);
        }
        let log10prob = hist.bigram(test, program);
        assert!(
            (log10prob - -2.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );
    }

    #[test]
    fn bigram_learning_curve_correction() {
        let st = StringTable::new();
        let test = st.intern("測試");
        let program = st.intern("程式");

        let mut hist = UserHistory::new(st);

        assert!(hist.bigram(test, program).is_infinite());

        let gen_ = hist.new_gen();
        hist.observe_bigram(gen_, "測試", "程式", HistoryKind::Correct);
        let log10prob = hist.bigram(test, program);
        assert!(
            (log10prob - -2.30).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        let gen_ = hist.new_gen();
        hist.observe_bigram(gen_, "測試", "程式", HistoryKind::Correct);
        let log10prob = hist.bigram(test, program);
        assert!(
            (log10prob - -2.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        let gen_ = hist.new_gen();
        hist.observe_bigram(gen_, "測試", "程式", HistoryKind::Correct);
        let log10prob = hist.bigram(test, program);
        assert!(
            (log10prob - -1.83).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );
    }

    #[test]
    fn bigram_decay() {
        let st = StringTable::new();
        let test = st.intern("測試");
        let program = st.intern("程式");

        let mut hist = UserHistory::new(st);

        assert!(hist.bigram(test, program).is_infinite());

        let gen_ = hist.new_gen();
        hist.observe_bigram(gen_, "測試", "程式", HistoryKind::Accept);
        let log10prob = hist.bigram(test, program);
        assert!(
            (log10prob - -5.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        let gen_ = hist.new_gen();
        hist.observe_bigram(gen_, "測試", "程式", HistoryKind::Accept);
        let log10prob = hist.bigram(test, program);
        assert!(
            (log10prob - -4.69).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        let gen_ = hist.new_gen();
        hist.observe_bigram(gen_, "測試", "程式", HistoryKind::Accept);
        let log10prob = hist.bigram(test, program);
        assert!(
            (log10prob - -4.52).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        for _ in 0..1000 {
            let gen_ = hist.new_gen();
            hist.observe_bigram(gen_, "測試", "城市", HistoryKind::Accept);
        }
        let log10prob = hist.bigram(test, program);
        assert!(
            (log10prob - -4.53).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );
    }

    #[test]
    fn save_restore() {
        let st = StringTable::new();
        let test_wid = st.intern("測試");
        let program_wid = st.intern("程式");

        let test = &[
            syl![Bopomofo::C, Bopomofo::TONE4],
            syl![Bopomofo::SH, Bopomofo::TONE4],
        ];

        let mut hist = UserHistory::new(st.clone());

        assert_eq!(hist.unigram(test, LookupStrategy::Standard), vec![]);

        let gen_ = hist.new_gen();
        hist.observe_unigram(gen_, test, "測試", HistoryKind::Accept);
        let log10prob = hist.unigram(test, LookupStrategy::Standard)[0].1;
        assert!(
            (log10prob - -5.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        assert!(hist.bigram(test_wid, program_wid).is_infinite());

        let gen_ = hist.new_gen();
        hist.observe_bigram(gen_, "測試", "程式", HistoryKind::Accept);
        let log10prob = hist.bigram(test_wid, program_wid);
        assert!(
            (log10prob - -5.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        let mut buffer = vec![];
        hist.to_writer(&mut buffer).unwrap();

        let restored = UserHistory::from_reader(buffer.as_slice(), st).unwrap();
        let log10prob = restored.unigram(test, LookupStrategy::Standard)[0].1;
        assert!(
            (log10prob - -5.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );
        let log10prob = restored.bigram(test_wid, program_wid);
        assert!(
            (log10prob - -5.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        let mut buffer2 = vec![];
        restored.to_writer(&mut buffer2).unwrap();

        assert_eq!(buffer, buffer2, "history should serialize bit identical");
    }

    #[test]
    fn remove() {
        let st = StringTable::new();
        let test_wid = st.intern("測試");
        let program_wid = st.intern("程式");

        let test = &[
            syl![Bopomofo::C, Bopomofo::TONE4],
            syl![Bopomofo::SH, Bopomofo::TONE4],
        ];

        let mut hist = UserHistory::new(st.clone());

        assert_eq!(hist.unigram(test, LookupStrategy::Standard), vec![]);

        let gen_ = hist.new_gen();
        hist.observe_unigram(gen_, test, "測試", HistoryKind::Accept);
        let log10prob = hist.unigram(test, LookupStrategy::Standard)[0].1;
        assert!(
            (log10prob - -5.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        assert!(hist.bigram(test_wid, program_wid).is_infinite());

        let gen_ = hist.new_gen();
        hist.observe_bigram(gen_, "測試", "程式", HistoryKind::Accept);
        let log10prob = hist.bigram(test_wid, program_wid);
        assert!(
            (log10prob - -5.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        hist.remove(test, "測試");

        assert!(hist.unigram(test, LookupStrategy::Standard).is_empty());
        assert!(hist.bigram(test_wid, program_wid).is_infinite());
    }

    #[test]
    fn unigram_fuzzy_partial_prefix() {
        let st = StringTable::new();
        let mut hist = UserHistory::new(st);
        let test = &[
            syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4],
            syl![Bopomofo::SH, Bopomofo::TONE4],
        ];
        let gen_ = hist.new_gen();
        hist.observe_unigram(gen_, test, "測試", HistoryKind::Accept);

        assert_eq!(
            hist.unigram(test, LookupStrategy::FuzzyPartialPrefix).len(),
            1
        );
        assert_eq!(hist.unigram(test, LookupStrategy::Standard).len(), 1);

        let partial = &[syl![Bopomofo::C, Bopomofo::E], syl![Bopomofo::SH]];
        assert_eq!(
            hist.unigram(partial, LookupStrategy::FuzzyPartialPrefix)
                .len(),
            1
        );
        assert!(hist.unigram(partial, LookupStrategy::Standard).is_empty());

        assert!(
            hist.unigram(
                &[syl![Bopomofo::C, Bopomofo::TONE4]],
                LookupStrategy::FuzzyPartialPrefix
            )
            .is_empty()
        );
    }
}
