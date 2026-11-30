//! Manual correction memory.
//!
//! A correction should be recorded only when the user picks a word other
//! than the decoder's top-1 choice.
//!
//! There are two levels:
//!
//! - **Exact**: the user corrected this `(left context, syllables, right context)`.
//! - **Global**: the same `(syllables, word)` was corrected under enough
//!   distinct contexts that it is treated as context free.
//!
//! The promotion signal is the number of *distinct left contexts*. After
//! correction happens with enough distinct contexts, it can be considered
//! a global effect or context free.

use std::collections::BTreeSet;

use crate::{
    dictionary::{TrieBuf, WordId},
    zhuyin::{Syllable, SyllableVec},
};

/// A single correction record in the user history.
#[derive(Debug, Clone, Copy)]
pub struct CorrectionRecord {
    pub seq: u64,
    pub left: WordId,
    pub right: WordId,
    pub syllables: SyllableVec,
    pub wid: WordId,
}

impl CorrectionRecord {
    fn same_slot(&self, left: WordId, right: WordId, syllables: &[Syllable]) -> bool {
        self.left == left && self.right == right && self.syllables[..] == *syllables
    }
}

/// Per-candidate scoring input.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CorrectionMarks {
    pub lefts: BTreeSet<WordId>,
    pub rights: BTreeSet<WordId>,
    pub global: bool,
}

impl CorrectionMarks {
    pub fn is_empty(&self) -> bool {
        !self.global && self.lefts.is_empty() && self.rights.is_empty()
    }
}

/// Persistent correction memory.
#[derive(Debug, Default)]
pub(crate) struct Corrections {
    next_seq: u64,
    records: Vec<CorrectionRecord>,
    /// Derived from `records`.
    nodes: TrieBuf<NodeCorrection>,
}

impl Corrections {
    /// Distinct left contexts required before a `(syllables, word)` pair is
    /// promoted to the global level.
    pub(crate) const MIN_DISTINCT_CONTEXTS: usize = 2;
    /// Bound on the persisted store.
    pub(crate) const MAX_RECORDS: usize = 8192;

    pub(crate) fn new() -> Corrections {
        Corrections::default()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub(crate) fn records(&self) -> &[CorrectionRecord] {
        &self.records
    }

    pub(crate) fn iter(&self) -> CorrectionIter<'_> {
        CorrectionIter {
            inner: self.records.iter(),
        }
    }

    pub(crate) fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// Records that the user chose `wid` over the decoder's top-1 for
    /// `syllables`, in the given context.
    pub(crate) fn observe(
        &mut self,
        left: WordId,
        right: WordId,
        syllables: &[Syllable],
        wid: WordId,
    ) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.upsert(CorrectionRecord {
            seq,
            left,
            right,
            syllables: SyllableVec::try_from(syllables)
                .expect("syllables should be shorter than SyllablesVec::MAX_LEN"),
            wid,
        });
    }

    /// Everything the lattice builder and the scorer need for these syllables.
    pub(crate) fn for_syllables(&self, syllables: &[Syllable]) -> CorrectionView<'_> {
        CorrectionView {
            node: self.nodes.get(syllables),
        }
    }

    /// Drops every record referring to `wid`, as subject or as context.
    pub(crate) fn remove_word(&mut self, wid: WordId) {
        let before = self.records.len();
        self.records
            .retain(|r| r.wid != wid && r.left != wid && r.right != wid);
        if self.records.len() != before {
            self.rebuild();
        }
    }

    /// User-visible "forget learned corrections".
    pub(crate) fn clear(&mut self) {
        self.next_seq = 0;
        self.records.clear();
        self.nodes.clear();
    }

    /// Loads one record from a file. Must be called in ascending `seq` order.
    pub(crate) fn insert_loaded(&mut self, rec: CorrectionRecord) {
        if rec.seq >= self.next_seq {
            self.next_seq = rec.seq + 1;
        }
        self.upsert(rec);
    }

    pub(crate) fn set_next_seq_floor(&mut self, next_seq: u64) {
        if next_seq > self.next_seq {
            self.next_seq = next_seq;
        }
    }

    /// Enforces [`Self::MAX_RECORDS`] after a load.
    pub(crate) fn trim(&mut self) {
        if self.records.len() > Self::MAX_RECORDS {
            let excess = self.records.len() - Self::MAX_RECORDS;
            self.records.drain(..excess);
            self.rebuild();
        }
    }

    /// Stores `rec` as the current choice for its exact context.
    ///
    /// A row for the same `(left, syllables, right)` is updated in place.
    fn upsert(&mut self, rec: CorrectionRecord) {
        match self
            .records
            .iter()
            .position(|r| r.same_slot(rec.left, rec.right, &rec.syllables))
        {
            Some(pos) => {
                // `rec.seq` is the largest stamp, so moving the row to the
                // back keeps `records` ascending.
                let old = self.records.remove(pos);
                self.index_remove(&old);
                self.records.push(rec);
            }
            None => self.records.push(rec),
        }

        self.index_insert(rec.left, rec.right, &rec.syllables, rec.wid, rec.seq);

        if self.records.len() > Self::MAX_RECORDS {
            self.records.remove(0);
            self.rebuild();
        }
    }

    fn index_insert(
        &mut self,
        left: WordId,
        right: WordId,
        syllables: &[Syllable],
        wid: WordId,
        seq: u64,
    ) {
        let corrections = self.nodes.get_or_insert_mut(syllables);
        if let Some(corr) = corrections.iter_mut().find(|c| c.wid == wid) {
            corr.insert(left, right);
            corr.seq = corr.seq.max(seq);
        } else {
            corrections.push(NodeCorrection {
                wid,
                lefts: BTreeSet::from([left]),
                rights: BTreeSet::from([right]),
                seq,
            });
        }
    }

    /// Removes `rec`'s contribution from the derived index.
    ///
    /// `rec` must already be absent from [`Self::records`].
    fn index_remove(&mut self, rec: &CorrectionRecord) {
        let mut left_used = false;
        let mut right_used = false;
        let mut latest: Option<u64> = None;
        for other in &self.records {
            if other.wid != rec.wid || other.syllables[..] != rec.syllables[..] {
                continue;
            }
            left_used |= other.left == rec.left;
            right_used |= other.right == rec.right;
            latest = Some(latest.map_or(other.seq, |s| s.max(other.seq)));
        }

        let Some(corrections) = self.nodes.get_mut(&rec.syllables) else {
            return;
        };
        let Some(idx) = corrections.iter().position(|c| c.wid == rec.wid) else {
            return;
        };

        match latest {
            Some(seq) => {
                let corr = &mut corrections[idx];
                if !left_used {
                    corr.lefts.remove(&rec.left);
                }
                if !right_used {
                    corr.rights.remove(&rec.right);
                }
                corr.seq = seq;
            }
            // Last row for this word under these syllables
            None => {
                corrections.remove(idx);
            }
        }
    }

    fn rebuild(&mut self) {
        self.nodes.clear();
        for i in 0..self.records.len() {
            let rec = self.records[i];
            self.index_insert(rec.left, rec.right, &rec.syllables, rec.wid, rec.seq);
        }
    }
}

/// An iterator that returns all correction records in the user history.
#[derive(Debug)]
pub struct CorrectionIter<'a> {
    inner: std::slice::Iter<'a, CorrectionRecord>,
}

impl<'a> Iterator for CorrectionIter<'a> {
    type Item = &'a CorrectionRecord;
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next()
    }
}

/// A read-only view of one `&[Syllable]` key's corrections.
#[derive(Debug, Clone, Copy)]
pub struct CorrectionView<'a> {
    node: Option<&'a [NodeCorrection]>,
}

impl CorrectionView<'_> {
    pub fn marks(&self, wid: WordId) -> CorrectionMarks {
        let Some(node) = self.node else {
            return CorrectionMarks::default();
        };
        let Some(corr) = node.iter().find(|c| c.wid == wid) else {
            return CorrectionMarks::default();
        };
        CorrectionMarks {
            lefts: corr.lefts.clone(),
            rights: corr.rights.clone(),
            global: promoted(node, corr),
        }
    }
}

/// Whether `corr` is the context-free answer for these syllables.
fn promoted(node: &[NodeCorrection], corr: &NodeCorrection) -> bool {
    corr.lefts.len() >= Corrections::MIN_DISTINCT_CONTEXTS && !contested(node, corr)
}

/// Another word for these syllables is corrected in enough distinct contexts
/// that the slot is probably context-sensitive.
fn contested(node: &[NodeCorrection], corr: &NodeCorrection) -> bool {
    node.iter()
        .any(|o| o.wid != corr.wid && o.lefts.len() >= Corrections::MIN_DISTINCT_CONTEXTS)
}

#[derive(Debug, Default, Clone)]
struct NodeCorrection {
    lefts: BTreeSet<WordId>,
    rights: BTreeSet<WordId>,
    wid: WordId,
    seq: u64,
}

impl NodeCorrection {
    fn insert(&mut self, left: WordId, right: WordId) {
        self.lefts.insert(left);
        self.rights.insert(right);
    }
}

#[cfg(test)]
mod tests {
    use crate::{dictionary::StringTable, syl, zhuyin::Bopomofo};

    use super::*;

    fn key2() -> [Syllable; 2] {
        [
            syl![Bopomofo::C, Bopomofo::TONE4],
            syl![Bopomofo::SH, Bopomofo::TONE4],
        ]
    }

    #[test]
    fn exact_hit_requires_matching_left() {
        let st = StringTable::new();
        let o = st.intern("其他");
        let word = st.intern("勁道");
        let key = key2();

        let mut corr = Corrections::new();
        corr.observe(WordId::BOS, WordId::EOS, &key, word);

        let view = corr.for_syllables(&key);
        let mark = view.marks(word);

        assert!(mark.lefts.contains(&WordId::BOS));
        assert!(!mark.lefts.contains(&o), "other left must not hit");
    }

    #[test]
    fn promotion_needs_distinct_contexts() {
        let st = StringTable::new();
        let word = st.intern("勁道");
        let (a, b) = (st.intern("前"), st.intern("錢"));
        let key = key2();

        let mut corr = Corrections::new();
        corr.observe(a, WordId::EOS, &key, word);
        assert!(
            !corr.for_syllables(&key).marks(word).global,
            "one context is not enough"
        );

        corr.observe(b, WordId::EOS, &key, word);
        assert!(corr.for_syllables(&key).marks(word).global);
    }

    #[test]
    fn promotion_after_rival_is_erased() {
        let st = StringTable::new();
        let (first, second) = (st.intern("勁道"), st.intern("勁到"));
        let (a, b, c, d) = (
            st.intern("A"),
            st.intern("B"),
            st.intern("C"),
            st.intern("D"),
        );
        let key = key2();

        let mut corr = Corrections::new();
        for left in [a, b] {
            corr.observe(left, WordId::EOS, &key, first);
        }
        for left in [c, d] {
            corr.observe(left, WordId::EOS, &key, second);
        }

        let view = corr.for_syllables(&key);
        assert!(!view.marks(first).global);
        assert!(!view.marks(second).global);

        // Overwrite one of second's slots. Its distinct left count drops to 1,
        // which is under MIN_DISTINCT_CONTEXTS and ends the contest.
        corr.observe(c, WordId::EOS, &key, first);

        let view = corr.for_syllables(&key);
        assert!(view.marks(first).global);
        assert!(!view.marks(second).global);
        assert_eq!(view.marks(second).lefts, BTreeSet::from([d]));
    }

    #[test]
    fn flapping_replaces_the_slot() {
        let st = StringTable::new();
        let (first, second) = (st.intern("勁道"), st.intern("勁到"));
        let left = st.intern("前");
        let key = key2();

        let mut corr = Corrections::new();
        for wid in [first, second, first, second] {
            corr.observe(left, WordId::EOS, &key, wid);
        }

        assert_eq!(corr.records.len(), 1);

        let view = corr.for_syllables(&key);
        assert!(view.marks(first).is_empty(),);
        assert!(!view.marks(second).global);
        assert!(view.marks(second).lefts.contains(&left));
    }

    #[test]
    fn promotion_ondemand() {
        let st = StringTable::new();
        let (first, second) = (st.intern("勁道"), st.intern("勁到"));
        let (a, b, c) = (st.intern("甲"), st.intern("乙"), st.intern("丙"));
        let key = key2();

        let mut corr = Corrections::new();
        for left in [a, b, c] {
            corr.observe(left, WordId::EOS, &key, first);
        }
        assert!(corr.for_syllables(&key).marks(first).global);

        corr.observe(a, WordId::EOS, &key, second);
        let view = corr.for_syllables(&key);
        assert!(view.marks(first).global);
        assert!(!view.marks(second).global, "one context is not enough");

        corr.observe(b, WordId::EOS, &key, second);
        let view = corr.for_syllables(&key);
        assert!(!view.marks(first).global, "below the promotion threshold");
        assert!(view.marks(first).lefts.contains(&c));
        assert!(view.marks(second).global);

        corr.observe(c, WordId::EOS, &key, second);
        let view = corr.for_syllables(&key);
        assert!(view.marks(first).is_empty());
        assert!(view.marks(second).global);
        assert_eq!(corr.records.len(), 3, "one live row per context");
    }

    #[test]
    fn derived_state_depends_only_on_the_rows() {
        let st = StringTable::new();
        let (first, second) = (st.intern("勁道"), st.intern("勁到"));
        let (a, b) = (st.intern("甲"), st.intern("乙"));
        let key = key2();

        let mut corr = Corrections::new();
        corr.observe(a, WordId::EOS, &key, first);
        corr.observe(a, WordId::EOS, &key, second);
        corr.observe(b, WordId::EOS, &key, second);
        corr.observe(b, WordId::EOS, &key, first);
        corr.observe(b, WordId::EOS, &key, second);

        let mut fresh = Corrections::new();
        fresh.set_next_seq_floor(corr.next_seq());
        for rec in corr.records() {
            fresh.insert_loaded(*rec);
        }

        for wid in [first, second] {
            let live = corr.for_syllables(&key).marks(wid);
            let loaded = fresh.for_syllables(&key).marks(wid);
            assert_eq!(live.global, loaded.global);
            assert_eq!(live.lefts, loaded.lefts);
            assert_eq!(live.rights, loaded.rights);
        }
    }

    #[test]
    fn marks_are_empty_without_corrections() {
        let st = StringTable::new();
        let corr = Corrections::new();
        let marks = corr.for_syllables(&key2()).marks(st.intern("勁道"));
        assert!(marks.is_empty());
    }

    #[test]
    fn eviction_keeps_derived_index_consistent() {
        let st = StringTable::new();
        let key = key2();
        let mut corr = Corrections::new();
        for i in 0..Corrections::MAX_RECORDS + 2 {
            // Distinct slots, so every observation adds a row.
            let left = st.intern(&format!("前{i}"));
            corr.observe(left, WordId::EOS, &key, st.intern(&format!("字{i}")));
        }
        assert_eq!(corr.records.len(), Corrections::MAX_RECORDS);

        let mut fresh = Corrections::new();
        fresh.next_seq = corr.next_seq;
        for rec in corr.records() {
            fresh.insert_loaded(*rec);
        }
        assert_eq!(
            fresh.for_syllables(&key).marks(corr.records()[0].wid),
            corr.for_syllables(&key).marks(corr.records()[0].wid),
            "derived index must be a pure function of the store"
        );
    }

    #[test]
    fn remove_word_drops_subject_and_context() {
        let st = StringTable::new();
        let (a, word) = (st.intern("進"), st.intern("勁道"));
        let key = key2();

        let mut corr = Corrections::new();
        corr.observe(a, WordId::EOS, &key, word);
        corr.remove_word(a);
        assert!(corr.is_empty(), "records using the word as context go too");

        corr.observe(a, WordId::EOS, &key, word);
        corr.remove_word(word);
        assert!(corr.is_empty());

        corr.observe(WordId::BOS, a, &key, word);
        corr.remove_word(word);
        assert!(corr.is_empty());

        // Right context is a reference too.
        corr.observe(WordId::BOS, a, &key, word);
        corr.remove_word(a);
        assert!(corr.is_empty(), "right context counts as a reference");
    }

    #[test]
    fn contest_ignores_recency() {
        let st = StringTable::new();
        let (first, second) = (st.intern("勁道"), st.intern("勁到"));
        let (a, b, c, d) = (
            st.intern("A"),
            st.intern("B"),
            st.intern("C"),
            st.intern("D"),
        );
        let key = key2();

        for second_is_later in [false, true] {
            let mut corr = Corrections::new();
            let order = if second_is_later { first } else { second };
            let other = if second_is_later { second } else { first };
            for left in [a, b] {
                corr.observe(left, WordId::EOS, &key, other);
            }
            for left in [c, d] {
                corr.observe(left, WordId::EOS, &key, order);
            }

            let view = corr.for_syllables(&key);
            assert!(
                !view.marks(first).global,
                "second_is_later={second_is_later}"
            );
            assert!(
                !view.marks(second).global,
                "second_is_later={second_is_later}"
            );
        }
    }

    #[test]
    fn single_context_rival_does_not_contest() {
        let st = StringTable::new();
        let (first, second) = (st.intern("勁道"), st.intern("勁到"));
        let (a, b, c) = (st.intern("甲"), st.intern("乙"), st.intern("丙"));
        let key = key2();

        let mut corr = Corrections::new();
        corr.observe(a, WordId::EOS, &key, first);
        corr.observe(b, WordId::EOS, &key, first);
        corr.observe(c, WordId::EOS, &key, second);

        let view = corr.for_syllables(&key);
        assert!(view.marks(first).global,);
        assert!(!view.marks(second).global);
    }

    #[test]
    fn contested_words_keep_every_context() {
        let st = StringTable::new();
        let (first, second) = (st.intern("勁道"), st.intern("勁到"));
        let key = key2();

        let lefts_for = |prefix: &str| -> Vec<WordId> {
            (0..8).map(|i| st.intern(&format!("{prefix}{i}"))).collect()
        };

        let mut corr = Corrections::new();
        for left in lefts_for("A") {
            corr.observe(left, WordId::EOS, &key, first);
        }
        for left in lefts_for("B") {
            corr.observe(left, WordId::EOS, &key, second);
        }

        let view = corr.for_syllables(&key);
        assert_eq!(view.marks(first).lefts.len(), 8,);
        assert_eq!(view.marks(second).lefts.len(), 8);
        assert!(!view.marks(first).global);
        assert!(!view.marks(second).global);
    }
}
