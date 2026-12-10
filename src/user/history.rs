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
    bare::{BareDecoder, BareEncoder, ext::ExtTag},
    dictionary::{LookupStrategy, StringTable, TrieBuf, TrieIter, WordId},
    syl,
    user::corrections::CorrectionIter,
    zhuyin::{Bopomofo, Syllable, SyllableVec},
};

use super::corrections::CorrectionRecord;
use super::corrections::CorrectionView;
use super::corrections::Corrections;

/// Small dynamic unigram and bigram model with generation based decay.
#[derive(Debug)]
pub struct UserHistory {
    half_life: u32,
    generation: u64,
    unigrams: TrieBuf<UniEntry>,
    bigrams: BTreeMap<(WordId, WordId), BiEntry>,
    unigram_total: f64,
    unigram_total_last_gen: u64,
    /// prev_wid -> (total, last_gen)
    bigram_totals: BTreeMap<WordId, (f64, u64)>,
    corrections: Corrections,
    /// words that has same meaning and zhuyin and only differ from user choices.
    /// e.g. 他她它
    variant_words: TrieBuf<WordId>,
    /// words that should be suppressed
    suppressed: TrieBuf<WordId>,
}

/// Parameters of the user history dictionary.
#[derive(Debug)]
pub struct UserHistoryParam {
    pub half_life: u32,
    pub generation: u64,
    pub unigram_total: f64,
    pub unigram_total_last_gen: u64,
}

/// A single unigram entry in the user history.
#[derive(Debug, Clone, Copy)]
pub struct UniEntry {
    /// The [`WordId`] of the entry.
    pub wid: WordId,
    /// The decayed unigram counter.
    pub count: f32,
    /// The last generation this entry was observed.
    pub last_gen: u64,
}

/// A single bigram entry in the user history.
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

/// Trailing-extension announcement. Ancillary: leading byte lowercase.
const TAG_EXT_TABLE: ExtTag = ExtTag(*b"hTBL");
/// Correction records. Ancillary.
const TAG_CORRECTIONS: ExtTag = ExtTag(*b"hCOR");

fn push_word<'s>(
    map: &mut BTreeMap<WordId, u32>,
    words: &mut Vec<&'s str>,
    st: &'s StringTable,
    wid: WordId,
) {
    if let Entry::Vacant(e) = map.entry(wid) {
        if let Some(text) = st.get_text(wid) {
            e.insert(words.len() as u32);
            words.push(text);
        }
    }
}

impl UserHistory {
    /// The default half life (generation) for counter decay.
    pub(crate) const HALF_LIFE: u32 = 50_000;
    /// The threshold to prune entries with low usage.
    pub(crate) const PRUNE_EPS: f32 = 0.25;
    /// The minimum samples for confident unigram probability.
    pub(crate) const UNIGRAM_THRESHOLD: f64 = 100_000.0;
    /// The minimum samples for confident bigram probability.
    pub(crate) const BIGRAM_THRESHOLD: f64 = 100_000.0;

    /// Returns an empty HistoryDict.
    pub fn new() -> UserHistory {
        UserHistory {
            half_life: Self::HALF_LIFE,
            generation: 0,
            unigrams: TrieBuf::new(),
            bigrams: BTreeMap::new(),
            unigram_total: 0.0,
            unigram_total_last_gen: 0,
            bigram_totals: BTreeMap::new(),
            corrections: Corrections::new(),
            variant_words: TrieBuf::new(),
            suppressed: TrieBuf::new(),
        }
    }
    /// Initialize an empty HistoryDict on the filesystem.
    ///
    /// If a file already exists then it will be truncated.
    pub fn init<P: AsRef<Path>>(path: P) -> Result<(), UserHistoryError> {
        expect_error("Failed to initialize HistoryDict", || {
            let dict = Self::new();
            let file = File::create(path)?;
            dict.to_writer(&StringTable::new(), file)?;
            Ok(())
        })
    }
    /// Open an HistoryDict file and read from it.
    pub fn open<P: AsRef<Path>>(
        path: P,
        string_table: &mut StringTable,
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
        string_table: &mut StringTable,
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
            let mut trailing_blocks: u32 = 0;
            for _ in 0..num_extensions {
                let tag = decoder.read_tag()?;
                if tag == TAG_EXT_TABLE {
                    let payload = decoder.read_data()?;
                    trailing_blocks = BareDecoder::new(payload.as_slice()).read_u32()?;
                    continue;
                }
                if tag.is_critical() {
                    error!("Unknown critical extension tag {tag}");
                }
                decoder.skip_data()?;
            }

            let word_count = decoder.read_uint()? as usize;
            let mut file_wids: Vec<WordId> = Vec::with_capacity(word_count);
            for _ in 0..word_count {
                let raw_word = decoder.read_data()?;
                file_wids.push(string_table.intern(str::from_utf8(&raw_word)?));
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
                if let Some(&wid) = file_wids.get(file_wid as usize) {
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
                    file_wids.get(file_prev_wid as usize),
                    file_wids.get(file_wid as usize),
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

            let mut corrections = Corrections::new();
            for _ in 0..trailing_blocks {
                let tag = decoder.read_tag()?;
                if tag == TAG_CORRECTIONS {
                    let payload = decoder.read_data()?;
                    if Self::read_corrections(&mut corrections, &payload, &file_wids).is_err() {
                        corrections = Corrections::new();
                    }
                } else if tag.is_critical() {
                    bail!("Unknown critical trailing extension tag {tag}");
                } else {
                    decoder.skip_data()?;
                }
            }
            corrections.trim();

            let mut variant_words = TrieBuf::new();
            let syllables = &[syl![Bopomofo::T, Bopomofo::A]];
            variant_words.insert(syllables, string_table.intern("他"));
            variant_words.insert(syllables, string_table.intern("她"));
            variant_words.insert(syllables, string_table.intern("它"));
            variant_words.insert(syllables, string_table.intern("牠"));
            variant_words.insert(syllables, string_table.intern("祂"));

            let syllables = &[syl![Bopomofo::D, Bopomofo::E, Bopomofo::TONE5]];
            variant_words.insert(syllables, string_table.intern("的"));
            variant_words.insert(syllables, string_table.intern("得"));
            variant_words.insert(syllables, string_table.intern("地"));

            let mut suppressed = TrieBuf::new();
            for corr in corrections.iter() {
                if let Some(v) = variant_words.get(&corr.syllables)
                    && v.contains(&corr.wid)
                {
                    for w in v {
                        if *w == corr.wid {
                            continue;
                        }
                        suppressed.insert(&corr.syllables, *w);
                    }
                }
            }

            Ok(UserHistory {
                half_life,
                generation,
                unigrams,
                bigrams,
                unigram_total,
                unigram_total_last_gen,
                bigram_totals,
                corrections,
                variant_words,
                suppressed,
            })
        })
    }
    fn read_corrections(
        corrections: &mut Corrections,
        payload: &[u8],
        file_wids: &[WordId],
    ) -> Result<(), UserHistoryError> {
        expect_error("Failed to parse corrections extension", || {
            let mut decoder = BareDecoder::new(payload);
            let next_seq = decoder.read_u64()?;
            let count = decoder.read_uint()?;

            let mut records = Vec::new();
            for _ in 0..count {
                let seq = decoder.read_u64()?;
                let left = file_wids.get(decoder.read_u32()? as usize).copied();
                let right = file_wids.get(decoder.read_u32()? as usize).copied();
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
                    syllables.push(Syllable::try_from(decoder.read_u16()?)?)?;
                }
                let wid = file_wids.get(decoder.read_u32()? as usize).copied();

                if let (Some(left), Some(right), Some(wid)) = (left, right, wid) {
                    records.push(CorrectionRecord {
                        seq,
                        left,
                        right,
                        syllables,
                        wid,
                    });
                }
            }

            // The writer emits ascending `seq`; sorting makes a hand-edited or corrupt
            // block harmless rather than order-dependent.
            records.sort_by_key(|r| r.seq);
            for rec in records {
                corrections.insert_loaded(rec);
            }
            corrections.set_next_seq_floor(next_seq);
            Ok(())
        })
    }
    /// Writes the history dictionary in binary format to `writer`.
    pub fn to_writer<W: Write>(&self, st: &StringTable, writer: W) -> Result<(), UserHistoryError> {
        expect_error("Unable to serialize the history dictionary", || {
            let mut encoder = BareEncoder::new(writer);

            let g = self.generation;
            let h = self.half_life;

            // Pass 1: collect the word table in trie (lexicographic) order.
            let mut wid_file_map: BTreeMap<WordId, u32> = BTreeMap::new();
            let mut words: Vec<&str> = vec![];
            let mut uni_count = 0usize;

            // Static words
            for wid in [WordId::BOS, WordId::EOS] {
                push_word(&mut wid_file_map, &mut words, st, wid);
            }
            // Unigram words
            for (_, entries) in self.unigrams.iter() {
                for entry in entries {
                    if effective_count(entry.count, g, entry.last_gen, h) < Self::PRUNE_EPS {
                        continue;
                    }
                    uni_count += 1;
                    push_word(&mut wid_file_map, &mut words, st, entry.wid);
                }
            }
            // Bigram words
            let mut bi_count = 0usize;
            for ((prev_wid, wid), entry) in &self.bigrams {
                if effective_count(entry.count, g, entry.last_gen, h) < Self::PRUNE_EPS {
                    continue;
                }
                bi_count += 1;
                push_word(&mut wid_file_map, &mut words, st, *prev_wid);
                push_word(&mut wid_file_map, &mut words, st, *wid);
            }

            // Words referenced only by corrections.
            for rec in self.corrections.records() {
                push_word(&mut wid_file_map, &mut words, st, rec.wid);
                push_word(&mut wid_file_map, &mut words, st, rec.left);
            }

            // Serialize the corrections block first: the header must announce it before
            // the body is written. `num_blocks` is known without serializing, so no
            // scratch buffer is needed.
            let has_corrections = !self.corrections.is_empty();

            // Write file magic
            encoder.write_data_exact(b"CHHD")?;
            // Write HistoryDictFile union version
            encoder.write_uint(0)?;
            encoder.write_u32(self.half_life)?;
            encoder.write_u64(self.generation)?;
            encoder.write_f64(self.unigram_total)?;
            encoder.write_u64(self.unigram_total_last_gen)?;
            if has_corrections {
                encoder.write_uint(1)?;
                encoder.write_tag(TAG_EXT_TABLE)?;
                let mut payload = vec![];
                BareEncoder::new(&mut payload).write_u32(1)?;
                encoder.write_data(&payload)?;
            } else {
                encoder.write_uint(0)?;
            }

            // Write words section
            encoder.write_uint(words.len() as u64)?;
            for word in &words {
                encoder.write_data(word.as_bytes())?;
            }

            // Write unigrams
            encoder.write_uint(uni_count as u64)?;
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
            encoder.write_uint(bi_count as u64)?;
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

            if has_corrections {
                encoder.write_tag(TAG_CORRECTIONS)?;
                let mut payload = vec![];
                {
                    let mut enc = BareEncoder::new(&mut payload);
                    enc.write_u64(self.corrections.next_seq())?;
                    enc.write_uint(self.corrections.records().len() as u64)?;
                    for rec in self.corrections.records() {
                        enc.write_u64(rec.seq)?;
                        enc.write_u32(*wid_file_map.get(&rec.left).expect("Corrupted state"))?;
                        enc.write_u32(*wid_file_map.get(&rec.right).expect("Corrupted state"))?;
                        let syllables: &[Syllable] = &rec.syllables;
                        enc.write_uint(syllables.len() as u64)?;
                        for syl in syllables {
                            enc.write_u16(syl.to_u16())?;
                        }
                        enc.write_u32(*wid_file_map.get(&rec.wid).expect("Corrupted state"))?;
                    }
                }
                encoder.write_data(&payload)?;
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
    /// Returns an iterator that returns all the correction records.
    pub fn iter_corr(&self) -> CorrectionIter<'_> {
        self.corrections.iter()
    }
    /// Starts a new generation.
    ///
    /// This should be called per session and the result should be used for all
    /// unigram and bigram observations in the same session.
    pub fn new_gen(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }
    /// Observes an unigram.
    pub fn observe_unigram(&mut self, g: u64, syllables: &[Syllable], wid: WordId) {
        let h = self.half_life;
        let inc = 1.0;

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
    pub fn observe_bigram(&mut self, g: u64, prev_wid: WordId, wid: WordId) {
        let h = self.half_life;
        let inc = 1.0;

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
    pub fn remove(&mut self, syllables: &[Syllable], wid: WordId) {
        if let Some(uni_entries) = self.unigrams.get_mut(syllables) {
            if let Some(pos) = uni_entries.iter().position(|e| e.wid == wid) {
                uni_entries.swap_remove(pos);
            }
        }
        self.bigrams
            .retain(|(prev, cur), _| *prev != wid && *cur != wid);
        self.bigram_totals.remove(&wid);
        self.corrections.remove_word(wid);
    }
    /// Records a manual correction.
    pub fn observe_correction(
        &mut self,
        left_wid: WordId,
        right_wid: WordId,
        syllables: &[Syllable],
        wid: WordId,
    ) {
        if let Some(list) = self.variant_words.get(syllables).map(ToOwned::to_owned) {
            self.suppressed.get_or_insert_mut(syllables).clear();
            for w in list {
                if w != wid {
                    self.remove(syllables, w);
                    self.suppressed.insert(syllables, w);
                }
            }
        }
        self.corrections
            .observe(left_wid, right_wid, syllables, wid);
    }
    /// Get correction history for syllables.
    pub fn corrections_for(&self, syllables: &[Syllable]) -> CorrectionView<'_> {
        self.corrections.for_syllables(syllables)
    }

    /// User-visible "forget learned corrections".
    pub fn clear_corrections(&mut self) {
        self.corrections.clear();
    }
    /// Return all words and their history based unigram log10 prob.
    pub fn unigram(&self, syllables: &[Syllable], strategy: LookupStrategy) -> Vec<(WordId, f64)> {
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
                .unwrap_or_default()
                .into_iter()
                .map(score)
                .collect(),
            LookupStrategy::FuzzyPartialPrefix => self
                .unigrams
                .lookup(syllables, strategy)
                .into_iter()
                .map(score)
                .collect(),
        }
    }
    /// Return all words that are suppressed.
    pub fn suppressed(&self, syllables: &[Syllable], strategy: LookupStrategy) -> Vec<WordId> {
        self.suppressed
            .lookup(syllables, strategy)
            .into_iter()
            .map(|w| *w)
            .collect()
    }
    /// Returns bigram probability in log10 space.
    pub fn bigram(&self, prev_wid: WordId, wid: WordId) -> f64 {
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
        let mut st = StringTable::new();
        let mut hist = UserHistory::new();
        let test = &[
            syl![Bopomofo::C, Bopomofo::TONE4],
            syl![Bopomofo::SH, Bopomofo::TONE4],
        ];

        assert_eq!(hist.unigram(test, LookupStrategy::Standard), vec![]);

        let gen_ = hist.new_gen();
        hist.observe_unigram(gen_, test, st.intern("測試"));
        let log10prob = hist.unigram(test, LookupStrategy::Standard)[0].1;
        assert!(
            (log10prob - -5.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        let gen_ = hist.new_gen();
        hist.observe_unigram(gen_, test, st.intern("測試"));
        let log10prob = hist.unigram(test, LookupStrategy::Standard)[0].1;
        assert!(
            (log10prob - -4.69).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        let gen_ = hist.new_gen();
        hist.observe_unigram(gen_, test, st.intern("測試"));
        let log10prob = hist.unigram(test, LookupStrategy::Standard)[0].1;
        assert!(
            (log10prob - -4.52).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        for _ in 0..1000 {
            let gen_ = hist.new_gen();
            hist.observe_unigram(gen_, test, st.intern("測試"));
        }
        let log10prob = hist.unigram(test, LookupStrategy::Standard)[0].1;
        assert!(
            (log10prob - -2.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );
    }

    #[test]
    fn observe_correction() {
        let mut st = StringTable::new();
        let mut hist = UserHistory::new();
        let test = &[
            syl![Bopomofo::C, Bopomofo::TONE4],
            syl![Bopomofo::SH, Bopomofo::TONE4],
        ];

        assert_eq!(hist.unigram(test, LookupStrategy::Standard), vec![]);

        hist.observe_correction(WordId::BOS, WordId::EOS, test, st.intern("測試"));
        let marks = hist.corrections_for(test).marks(st.intern("測試"));
        assert!(!marks.global);

        hist.observe_correction(st.intern("程式"), WordId::EOS, test, st.intern("測試"));
        let marks = hist.corrections_for(test).marks(st.intern("測試"));
        // promotion is disabled for now
        assert!(!marks.global);
    }

    #[test]
    fn unigram_decay() {
        let mut st = StringTable::new();
        let mut hist = UserHistory::new();
        let test = &[
            syl![Bopomofo::C, Bopomofo::TONE4],
            syl![Bopomofo::SH, Bopomofo::TONE4],
        ];
        let remove = &[
            syl![Bopomofo::SH, Bopomofo::AN],
            syl![Bopomofo::CH, Bopomofo::U, Bopomofo::TONE2],
        ];
        let gen_ = hist.new_gen();
        hist.observe_unigram(gen_, test, st.intern("測試"));
        let log10prob = hist.unigram(test, LookupStrategy::Standard)[0].1;
        assert!(
            (log10prob - -5.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );
        for _ in 0..50_000 {
            let gen_ = hist.new_gen();
            hist.observe_unigram(gen_, remove, st.intern("刪除"));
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
        let mut st = StringTable::new();
        let test = st.intern("測試");
        let program = st.intern("程式");

        let mut hist = UserHistory::new();

        assert!(hist.bigram(test, program).is_infinite());

        let gen_ = hist.new_gen();
        hist.observe_bigram(gen_, st.intern("測試"), st.intern("程式"));
        let log10prob = hist.bigram(test, program);
        assert!(
            (log10prob - -5.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        let gen_ = hist.new_gen();
        hist.observe_bigram(gen_, st.intern("測試"), st.intern("程式"));
        let log10prob = hist.bigram(test, program);
        assert!(
            (log10prob - -4.69).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        let gen_ = hist.new_gen();
        hist.observe_bigram(gen_, st.intern("測試"), st.intern("程式"));
        let log10prob = hist.bigram(test, program);
        assert!(
            (log10prob - -4.52).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        for _ in 0..1000 {
            let gen_ = hist.new_gen();
            hist.observe_bigram(gen_, st.intern("測試"), st.intern("程式"));
        }
        let log10prob = hist.bigram(test, program);
        assert!(
            (log10prob - -2.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );
    }

    #[test]
    fn bigram_decay() {
        let mut st = StringTable::new();
        let test = st.intern("測試");
        let program = st.intern("程式");

        let mut hist = UserHistory::new();

        assert!(hist.bigram(test, program).is_infinite());

        let gen_ = hist.new_gen();
        hist.observe_bigram(gen_, st.intern("測試"), st.intern("程式"));
        let log10prob = hist.bigram(test, program);
        assert!(
            (log10prob - -5.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        let gen_ = hist.new_gen();
        hist.observe_bigram(gen_, st.intern("測試"), st.intern("程式"));
        let log10prob = hist.bigram(test, program);
        assert!(
            (log10prob - -4.69).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        let gen_ = hist.new_gen();
        hist.observe_bigram(gen_, st.intern("測試"), st.intern("程式"));
        let log10prob = hist.bigram(test, program);
        assert!(
            (log10prob - -4.52).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        for _ in 0..1000 {
            let gen_ = hist.new_gen();
            hist.observe_bigram(gen_, st.intern("測試"), st.intern("城市"));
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
        let mut st = StringTable::new();
        let test_wid = st.intern("測試");
        let program_wid = st.intern("程式");

        let test = &[
            syl![Bopomofo::C, Bopomofo::TONE4],
            syl![Bopomofo::SH, Bopomofo::TONE4],
        ];
        let program = &[
            syl![Bopomofo::CH, Bopomofo::ENG, Bopomofo::TONE2],
            syl![Bopomofo::SH, Bopomofo::TONE4],
        ];

        let mut hist = UserHistory::new();

        assert_eq!(hist.unigram(test, LookupStrategy::Standard), vec![]);

        let gen_ = hist.new_gen();
        hist.observe_unigram(gen_, test, st.intern("測試"));
        hist.observe_correction(WordId::BOS, WordId::EOS, test, st.intern("測試"));

        let log10prob = hist.unigram(test, LookupStrategy::Standard)[0].1;
        assert!(
            (log10prob - -5.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        assert!(hist.bigram(test_wid, program_wid).is_infinite());

        let gen_ = hist.new_gen();
        hist.observe_bigram(gen_, st.intern("測試"), st.intern("程式"));
        hist.observe_correction(st.intern("測試"), WordId::EOS, program, st.intern("程式"));

        let log10prob = hist.bigram(test_wid, program_wid);
        assert!(
            (log10prob - -5.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        let mut buffer = vec![];
        hist.to_writer(&st, &mut buffer).unwrap();

        let restored = UserHistory::from_reader(buffer.as_slice(), &mut st).unwrap();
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
        hist.corrections_for(test)
            .marks(test_wid)
            .lefts
            .contains(&WordId::BOS);
        hist.corrections_for(test)
            .marks(test_wid)
            .rights
            .contains(&WordId::EOS);
        hist.corrections_for(program)
            .marks(program_wid)
            .lefts
            .contains(&WordId::BOS);
        hist.corrections_for(program)
            .marks(program_wid)
            .lefts
            .contains(&test_wid);
        hist.corrections_for(program)
            .marks(program_wid)
            .rights
            .contains(&WordId::EOS);

        let mut buffer2 = vec![];
        restored.to_writer(&st, &mut buffer2).unwrap();

        assert_eq!(buffer, buffer2, "history should serialize bit identical");
    }

    #[test]
    fn remove() {
        let mut st = StringTable::new();
        let test_wid = st.intern("測試");
        let program_wid = st.intern("程式");

        let test = &[
            syl![Bopomofo::C, Bopomofo::TONE4],
            syl![Bopomofo::SH, Bopomofo::TONE4],
        ];

        let mut hist = UserHistory::new();

        assert_eq!(hist.unigram(test, LookupStrategy::Standard), vec![]);

        let gen_ = hist.new_gen();
        hist.observe_unigram(gen_, test, st.intern("測試"));
        let log10prob = hist.unigram(test, LookupStrategy::Standard)[0].1;
        assert!(
            (log10prob - -5.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        assert!(hist.bigram(test_wid, program_wid).is_infinite());

        let gen_ = hist.new_gen();
        hist.observe_bigram(gen_, st.intern("測試"), st.intern("程式"));
        let log10prob = hist.bigram(test_wid, program_wid);
        assert!(
            (log10prob - -5.00).abs() < 1e-2,
            "log10prob = {}",
            log10prob
        );

        hist.remove(test, st.intern("測試"));

        assert!(hist.unigram(test, LookupStrategy::Standard).is_empty());
        assert!(hist.bigram(test_wid, program_wid).is_infinite());
    }

    #[test]
    fn unigram_fuzzy_partial_prefix() {
        let mut st = StringTable::new();
        let mut hist = UserHistory::new();
        let test = &[
            syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4],
            syl![Bopomofo::SH, Bopomofo::TONE4],
        ];
        let gen_ = hist.new_gen();
        hist.observe_unigram(gen_, test, st.intern("測試"));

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

    #[test]
    fn no_corrections_writes_no_trailing_region() {
        let mut st = StringTable::new();
        let test = &[
            syl![Bopomofo::C, Bopomofo::TONE4],
            syl![Bopomofo::SH, Bopomofo::TONE4],
        ];
        let mut hist = UserHistory::new();
        let g = hist.new_gen();
        hist.observe_unigram(g, test, st.intern("測試"));

        let mut bytes = vec![];
        hist.to_writer(&st, &mut bytes).unwrap();

        let mut d = BareDecoder::new(bytes.as_slice());
        d.read_data_exact(4).unwrap();
        d.read_uint().unwrap(); // version
        d.read_u32().unwrap();
        d.read_u64().unwrap();
        d.read_f64().unwrap();
        d.read_u64().unwrap();
        assert_eq!(d.read_uint().unwrap(), 0, "extensions must stay 0");
    }

    #[test]
    fn corrections_round_trip_byte_identically() {
        let mut st = StringTable::new();
        let test = &[
            syl![Bopomofo::C, Bopomofo::TONE4],
            syl![Bopomofo::SH, Bopomofo::TONE4],
        ];
        let mut hist = UserHistory::new();
        hist.observe_correction(WordId::BOS, WordId::EOS, test, st.intern("勁道"));
        hist.observe_correction(st.intern("寫"), WordId::EOS, test, st.intern("勁到"));

        let mut bytes = vec![];
        hist.to_writer(&st, &mut bytes).unwrap();

        let restored = UserHistory::from_reader(bytes.as_slice(), &mut st).unwrap();
        assert_eq!(restored.corrections.records().len(), 2);

        let mut bytes2 = vec![];
        restored.to_writer(&st, &mut bytes2).unwrap();
        assert_eq!(bytes, bytes2, "history should serialize bit identical");
    }

    #[test]
    fn correction_does_not_touch_count_tables() {
        let mut st = StringTable::new();
        let test = &[
            syl![Bopomofo::C, Bopomofo::TONE4],
            syl![Bopomofo::SH, Bopomofo::TONE4],
        ];
        let mut hist = UserHistory::new();
        let g = hist.new_gen();
        hist.observe_unigram(g, test, st.intern("測試"));
        hist.observe_bigram(g, st.intern("測試"), st.intern("程式"));

        let test_wid = st.intern("測試");
        let before_uni = hist.unigram(test, LookupStrategy::Standard);
        let before_bi = hist.bigram(test_wid, st.intern("程式"));

        hist.observe_correction(WordId::BOS, WordId::EOS, test, st.intern("勁道"));

        assert_eq!(hist.unigram(test, LookupStrategy::Standard), before_uni);
        assert_eq!(hist.bigram(test_wid, st.intern("程式")), before_bi);
    }

    #[test]
    fn corrected_word_reaches_word_table_without_counts() {
        let mut st = StringTable::new();
        let test = &[
            syl![Bopomofo::C, Bopomofo::TONE4],
            syl![Bopomofo::SH, Bopomofo::TONE4],
        ];
        let mut hist = UserHistory::new();
        let g = hist.new_gen();
        hist.observe_unigram(g, test, st.intern("測試"));
        // A word with no unigram entry at all must still be serializable.
        hist.observe_correction(WordId::BOS, WordId::EOS, test, st.intern("勁道"));

        let mut bytes = vec![];
        hist.to_writer(&st, &mut bytes).unwrap();
        let restored = UserHistory::from_reader(bytes.as_slice(), &mut st).unwrap();

        let wid = st.intern("勁道");
        assert!(!restored.corrections_for(test).marks(wid).is_empty());
    }
}
