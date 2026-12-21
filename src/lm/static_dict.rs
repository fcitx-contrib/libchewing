//! Static Dictionary

use std::{
    collections::VecDeque,
    fmt::Debug,
    fs::File,
    io::{BufRead, BufReader, Write},
    path::Path,
    sync::Arc,
};

use log::error;
use scoped_error::{bail, expect_error, impl_context_error};

use crate::{
    bare::{BareDecoder, BareEncoder},
    dictionary::{
        LookupStrategy, TrieBuf, WordId, WordVariant,
        trie_buf::{ROOT_ID, syllable_matches},
    },
    zhuyin::{Syllable, SyllableVec},
};

/// A read-only dictionary using a pre-built trie index that is both space
/// efficient and fast to lookup.
///
/// A new dictionary can be built using a [`StaticDictBuilder`].
///
/// [Trie]: https://en.m.wikipedia.org/wiki/Trie
#[derive(Debug, Clone)]
pub struct StaticDict {
    inner: Arc<StaticDictInner>,
}

#[derive(Debug)]
struct StaticDictInner {
    index: Box<[u8]>,
    words: Box<[u8]>,
}

macro_rules! bail_if_oob {
    ($begin:expr, $end:expr, $len:expr) => {
        if $begin >= $end || $end > $len {
            log::error!("[!] file corruption detected: index out of bound.");
            return vec![];
        }
    };
}

#[derive(Clone, Copy)]
struct TrieNodeView<'a>(&'a [u8]);

impl TrieNodeView<'_> {
    const SIZE: usize = 8;
    fn from_raw(data: &[u8], id: u32) -> TrieNodeView<'_> {
        let start = id as usize * Self::SIZE;
        let end = start + Self::SIZE;
        TrieNodeView(&data[start..end])
    }
    fn syllable(&self) -> u16 {
        u16::from_le_bytes(self.0[6..8].try_into().unwrap())
    }
    fn child_id(&self) -> u32 {
        u32::from_le_bytes(self.0[..4].try_into().unwrap())
    }
    fn child_len(&self) -> usize {
        u16::from_le_bytes(self.0[4..6].try_into().unwrap()) as usize
    }
    fn child_begin(&self) -> usize {
        self.child_id() as usize * Self::SIZE
    }
    fn child_end(&self) -> usize {
        (self.child_id() as usize).saturating_add(self.child_len()) * Self::SIZE
    }
}

struct TrieLeafView<'a>(&'a [u8]);

impl TrieLeafView<'_> {
    const SIZE: usize = 8;
    fn from_raw(data: &[u8], id: u32) -> TrieLeafView<'_> {
        let start = id as usize * Self::SIZE;
        let end = start + Self::SIZE;
        TrieLeafView(&data[start..end])
    }
    fn reserved_zero(&self) -> u16 {
        u16::from_le_bytes(self.0[6..8].try_into().unwrap())
    }
    fn data_begin(&self) -> usize {
        u32::from_le_bytes(self.0[..4].try_into().unwrap()) as usize
    }
    fn data_end(&self) -> usize {
        (u32::from_le_bytes(self.0[..4].try_into().unwrap()) as usize)
            .saturating_add(u16::from_le_bytes(self.0[4..6].try_into().unwrap()) as usize)
    }
}

#[derive(Debug)]
struct WordsIter<'a> {
    reader: BareDecoder<&'a [u8]>,
}

impl WordsIter<'_> {
    fn new(bytes: &[u8]) -> WordsIter<'_> {
        WordsIter {
            reader: BareDecoder::new(bytes),
        }
    }
}

impl Iterator for WordsIter<'_> {
    type Item = StaticDictEntry;

    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        let mut bytes = [0u8; 4];
        bytes[0] = self.reader.read_u8().ok()?;
        bytes[1] = self.reader.read_u8().ok()?;
        bytes[2] = self.reader.read_u8().ok()?;
        let wid = WordId(u32::from_le_bytes(bytes));
        let attr_len = self.reader.read_uint().ok()?;
        let mut variant = WordVariant::Primary;
        for _ in 0..attr_len {
            let tag = self.reader.read_i8().ok()?;
            if tag == 0 {
                let data_len = self.reader.read_uint().ok()?;
                debug_assert!(data_len == 1);
                let v = self.reader.read_u8().ok()?;
                variant = match v {
                    0 => WordVariant::Primary,
                    1 => WordVariant::Secondary,
                    2 => WordVariant::Uncommon,
                    _ => {
                        error!("Unknown word variant: {v}");
                        variant
                    }
                }
            } else if tag > 0 {
                self.reader.skip_data().ok()?;
            } else {
                error!("Unknown critical attribute: {tag}");
                self.reader.skip_data().ok()?;
            }
        }
        Some(StaticDictEntry { wid, variant })
    }
}

impl StaticDict {
    pub fn new() -> StaticDict {
        StaticDict {
            inner: Arc::new(StaticDictInner {
                index: Box::new([]),
                words: Box::new([]),
            }),
        }
    }

    pub fn builder() -> StaticDictBuilder {
        StaticDictBuilder::new()
    }

    pub fn open<P: AsRef<Path>>(path: P) -> Result<StaticDict, StaticDictError> {
        expect_error("Failed to open static dictionary", || {
            let reader = BufReader::new(File::open(path)?);
            Ok(Self::from_reader(reader)?)
        })
    }

    pub fn from_reader<R: BufRead>(reader: R) -> Result<StaticDict, StaticDictError> {
        expect_error("Failed to read static dictionary", || {
            let mut decoder = BareDecoder::new(reader);
            let magic = decoder.read_data_exact(4)?;
            if magic != b"CHSD" {
                bail!("Invalid file header");
            }
            let version = decoder.read_uint()?;
            if version != 0 {
                bail!("Incompatible file format: {version}, expected: 0");
            }
            let num_extensions = decoder.read_uint()?;
            // Ignore all unknown extensions
            for _ in 0..num_extensions {
                let tag = decoder.read_tag()?;
                if tag.is_critical() {
                    error!("Unknown critical extension tag {tag}");
                }
                let _data = decoder.skip_data()?;
            }
            let index = decoder.read_data()?.into_boxed_slice();
            let words = decoder.read_data()?.into_boxed_slice();
            Ok(StaticDict {
                inner: Arc::new(StaticDictInner { index, words }),
            })
        })
    }

    pub fn lookup(&self, syllables: &[Syllable], strategy: LookupStrategy) -> Vec<StaticDictEntry> {
        let dict = self.inner.index.as_ref();
        let data = self.inner.words.as_ref();

        bail_if_oob!(0, TrieNodeView::SIZE, dict.len());
        let root = TrieNodeView::from_raw(dict, 0);

        // Return early for empty dictionary
        if root.child_begin() == root.child_end() {
            return vec![];
        }

        // Fast path
        if strategy == LookupStrategy::Standard {
            let mut node = root;
            'layer: for syl in syllables {
                debug_assert!(syl.to_u16() != 0);
                bail_if_oob!(node.child_begin(), node.child_end(), dict.len());
                let child_nodes = dict[node.child_begin()..node.child_end()]
                    .chunks_exact(TrieNodeView::SIZE)
                    .map(TrieNodeView);
                for n in child_nodes {
                    if syllable_matches(strategy, n.syllable(), syl) {
                        node = n;
                        continue 'layer;
                    }
                }
                // Found nothing
                return vec![];
            }
            let leaf_data = &dict[node.child_begin()..];
            bail_if_oob!(0, TrieLeafView::SIZE, leaf_data.len());
            let leaf = TrieLeafView(&leaf_data[..TrieLeafView::SIZE]);
            if leaf.reserved_zero() != 0 {
                // Skip non leaf nodes
                return vec![];
            }
            bail_if_oob!(leaf.data_begin(), leaf.data_end(), data.len());
            return WordsIter::new(&data[leaf.data_begin()..leaf.data_end()]).collect();
        }

        // Perform a BFS search to find all leaf nodes
        let mut threads: VecDeque<TrieNodeView<'_>> = VecDeque::new();
        threads.push_back(root);
        for syl in syllables {
            debug_assert!(syl.to_u16() != 0);
            for _ in 0..threads.len() {
                let node = threads.pop_front().unwrap();
                bail_if_oob!(node.child_begin(), node.child_end(), dict.len());
                let child_nodes = dict[node.child_begin()..node.child_end()]
                    .chunks_exact(TrieNodeView::SIZE)
                    .map(TrieNodeView);
                for n in child_nodes {
                    if syllable_matches(strategy, n.syllable(), syl) {
                        threads.push_back(n);
                    }
                }
            }
            if threads.is_empty() {
                return vec![];
            }
        }

        // Collect result from all threads
        let mut result = vec![];
        for node in threads.into_iter() {
            bail_if_oob!(node.child_begin(), node.child_end(), dict.len());
            let leaf_data = &dict[node.child_begin()..];
            bail_if_oob!(0, TrieLeafView::SIZE, leaf_data.len());
            let leaf = TrieLeafView(&leaf_data[..TrieLeafView::SIZE]);
            if leaf.reserved_zero() != 0 {
                // Skip non leaf nodes
                continue;
            }
            bail_if_oob!(leaf.data_begin(), leaf.data_end(), data.len());
            result.extend(WordsIter::new(&data[leaf.data_begin()..leaf.data_end()]));
        }
        result
    }

    /// Iterates over every non-empty `(syllables, word_id)` pair in
    /// lexicographic order.
    pub fn iter(&self) -> StaticDictIter<'_> {
        let dict = self.inner.index.as_ref();
        let data = self.inner.words.as_ref();
        StaticDictIter {
            dict,
            data,
            stack: vec![(ROOT_ID, 0)],
            path: SyllableVec::new(),
            pending: None,
        }
    }
}

/// Dictionary entry in the [`StaticDict`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaticDictEntry {
    pub wid: WordId,
    pub variant: WordVariant,
}

/// Depth-first iterator returned by [`StaticDict::iter`].
///
/// Keys longer than [`SyllableVec::MAX_LEN`] cannot be represented and are
/// skipped.
#[derive(Debug)]
pub struct StaticDictIter<'a> {
    /// Trie index.
    dict: &'a [u8],
    /// Data pots.
    data: &'a [u8],
    /// `(node id, index of the next child to visit)`
    stack: Vec<(u32, u32)>,
    path: SyllableVec,
    pending: Option<WordsIter<'a>>,
}

impl Iterator for StaticDictIter<'_> {
    type Item = (SyllableVec, StaticDictEntry);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(mut iter) = self.pending.take() {
                if let Some(ent) = iter.next() {
                    self.pending = Some(iter);
                    return Some((self.path, ent));
                }
            }

            let (id, child_idx) = *self.stack.last()?;
            let node = TrieNodeView::from_raw(self.dict, id);
            if (child_idx as usize) < node.child_len() {
                let child_id = node.child_id() + child_idx;
                let child = TrieNodeView::from_raw(self.dict, child_id);
                self.stack.last_mut().unwrap().1 += 1;
                if child.syllable() == 0 {
                    let leaf = TrieLeafView::from_raw(self.dict, child_id);
                    self.pending = Some(WordsIter::new(
                        &self.data[leaf.data_begin()..leaf.data_end()],
                    ));
                } else {
                    if let Ok(_) = self.path.push(
                        Syllable::try_from(child.syllable())
                            .expect("non-root nodes always have a syllable"),
                    ) {
                        self.stack.push((child_id, 0));
                    }
                }
            } else {
                self.stack.pop();
                self.path.pop();
            }
        }
    }
}

/// Builds a [`StaticDict`] from syllable sequences mapped to [`StaticDictEntry`]s.
pub type StaticDictBuilder = TrieBuf<StaticDictEntry>;

/// A slot in the breadth-first serialization queue.
enum WriteSlot<'a> {
    /// A trie node that still needs to be written.
    Node(u32),
    /// The data owned by a node.
    Data(&'a [StaticDictEntry]),
}

impl TrieBuf<StaticDictEntry> {
    pub fn to_writer<W>(&self, writer: W) -> Result<(), StaticDictError>
    where
        W: Write,
    {
        expect_error("Failed to serialize StaticDict", || {
            let nodes = self.nodes();
            let mut index_encoder = BareEncoder::new(Vec::new());
            let mut data_encoder = BareEncoder::new(Vec::new());

            let mut queue: VecDeque<WriteSlot<'_>> = VecDeque::new();
            queue.push_back(WriteSlot::Node(ROOT_ID));

            // The root node occupies index 0, so the next slot to be written
            // gets index 1. Slots are dequeued in the order their indices are
            // reserved, which keeps `child_begin` a running counter.
            let mut next_index = 1u32;

            while let Some(slot) = queue.pop_front() {
                match slot {
                    WriteSlot::Data(words) => {
                        let data_begin = data_encoder.len() as u32;
                        for ent in words {
                            data_encoder.write_data_exact(&ent.wid.0.to_le_bytes()[..3])?;
                            if ent.variant != WordVariant::Primary {
                                data_encoder.write_uint(1)?;
                                // tag
                                data_encoder.write_i8(0)?;
                                // value
                                data_encoder.write_uint(1)?;
                                data_encoder.write_u8(match ent.variant {
                                    WordVariant::Primary => 0,
                                    WordVariant::Secondary => 1,
                                    WordVariant::Uncommon => 2,
                                })?;
                            } else {
                                // zero attributes
                                data_encoder.write_uint(0)?;
                            }
                        }
                        let data_len = data_encoder.len() as u32 - data_begin;
                        index_encoder.write_u32(data_begin)?;
                        index_encoder.write_u16(data_len as u16)?;
                        // A zero syllable marks a data entry.
                        index_encoder.write_u16(0)?;
                    }
                    WriteSlot::Node(id) => {
                        let node = &nodes[id as usize];
                        let child_begin = next_index;
                        // The node's own data is emitted as a synthetic child
                        // node placed before its regular children.
                        let child_len = node.children.len() + usize::from(!node.data.is_empty());
                        next_index += child_len as u32;

                        index_encoder.write_u32(child_begin)?;
                        index_encoder.write_u16(child_len as u16)?;
                        index_encoder.write_u16(node.syllable.map_or(0, |s| s.to_u16()))?;

                        if !node.data.is_empty() {
                            queue.push_back(WriteSlot::Data(&node.data));
                        }
                        // Children are kept sorted by syllable in the arena, so
                        // the serialized index gets binary-searchable order for
                        // free.
                        queue.extend(node.children.iter().copied().map(WriteSlot::Node));
                    }
                }
            }

            let mut encoder = BareEncoder::new(writer);

            // Write magic
            encoder.write_data_exact(b"CHSD")?;
            // Write file version
            encoder.write_uint(0)?;
            // Write 0 extensions
            encoder.write_uint(0)?;
            // Write index
            encoder.write_data(&index_encoder.into_inner())?;
            // Write words
            encoder.write_data(&data_encoder.into_inner())?;

            Ok(())
        })
    }

    pub fn build(self) -> StaticDict {
        let mut buf = vec![];
        self.to_writer(&mut buf)
            .expect("Failed to serialize in-memory StaticDict");
        StaticDict::from_reader(buf.as_slice()).expect("Failed to build im-memory StaticDict")
    }
}

impl_context_error!(pub StaticDictError);

#[cfg(test)]
mod test {
    use crate::dictionary::LookupStrategy;
    use crate::dictionary::WordId;
    use crate::dictionary::WordVariant;
    use crate::syl;
    use crate::zhuyin::Bopomofo;

    use super::StaticDict;
    use super::StaticDictBuilder;
    use super::StaticDictEntry;

    #[test]
    fn build() {
        let mut buf = Vec::<u8>::new();
        let mut builder = StaticDictBuilder::new();

        builder.insert(
            &[syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4]],
            StaticDictEntry {
                wid: WordId(1),
                variant: WordVariant::Primary,
            },
        );
        builder.insert(
            &[syl![Bopomofo::SH, Bopomofo::TONE4]],
            StaticDictEntry {
                wid: WordId(2),
                variant: WordVariant::Primary,
            },
        );
        builder.insert(
            &[
                syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4],
                syl![Bopomofo::SH, Bopomofo::TONE4],
            ],
            StaticDictEntry {
                wid: WordId(3),
                variant: WordVariant::Primary,
            },
        );
        builder.insert(
            &[
                syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4],
                syl![Bopomofo::I, Bopomofo::AN, Bopomofo::TONE4],
            ],
            StaticDictEntry {
                wid: WordId(4),
                variant: WordVariant::Primary,
            },
        );

        builder.to_writer(&mut buf).unwrap();

        assert_eq!(
            &[
                67, 72, 83, 68, 0, 0, 72, 1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 1, 0, 4, 34, 4, 0, 0,
                0, 3, 0, 28, 40, 0, 0, 0, 0, 4, 0, 0, 0, 4, 0, 0, 0, 4, 0, 0, 0, 7, 0, 0, 0, 1, 0,
                204, 0, 8, 0, 0, 0, 1, 0, 4, 34, 8, 0, 0, 0, 4, 0, 0, 0, 12, 0, 0, 0, 4, 0, 0, 0,
                16, 2, 0, 0, 0, 1, 0, 0, 0, 4, 0, 0, 0, 3, 0, 0, 0
            ],
            buf.as_slice()
        );
    }

    #[test]
    fn read() {
        let mut buf = Vec::<u8>::new();
        let mut builder = StaticDictBuilder::new();

        let entries = [
            (
                &[syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4]][..],
                WordId(1),
            ),
            (&[syl![Bopomofo::SH, Bopomofo::TONE4]], WordId(2)),
            (
                &[
                    syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4],
                    syl![Bopomofo::SH, Bopomofo::TONE4],
                ],
                WordId(3),
            ),
            (
                &[
                    syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4],
                    syl![Bopomofo::I, Bopomofo::AN, Bopomofo::TONE4],
                ],
                WordId(4),
            ),
            (
                &[
                    syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4],
                    syl![Bopomofo::I, Bopomofo::AN, Bopomofo::TONE4],
                ],
                WordId(5),
            ),
        ];

        for (syllables, wid) in &entries {
            builder.insert(
                syllables,
                StaticDictEntry {
                    wid: *wid,
                    variant: WordVariant::Primary,
                },
            );
        }

        builder.to_writer(&mut buf).unwrap();

        let dict = StaticDict::from_reader(buf.as_slice()).unwrap();

        assert_eq!(
            dict.lookup(
                &[syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4]],
                LookupStrategy::Standard
            ),
            vec![StaticDictEntry {
                wid: WordId(1),
                variant: WordVariant::Primary
            }],
        );
        assert_eq!(
            dict.lookup(
                &[syl![Bopomofo::SH, Bopomofo::TONE4]],
                LookupStrategy::Standard
            ),
            vec![StaticDictEntry {
                wid: WordId(2),
                variant: WordVariant::Primary
            }],
        );
        assert_eq!(
            dict.lookup(
                &[
                    syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4],
                    syl![Bopomofo::SH, Bopomofo::TONE4],
                ],
                LookupStrategy::Standard
            ),
            vec![StaticDictEntry {
                wid: WordId(3),
                variant: WordVariant::Primary
            }],
        );
        assert_eq!(
            dict.lookup(
                &[
                    syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4],
                    syl![Bopomofo::I, Bopomofo::AN, Bopomofo::TONE4],
                ],
                LookupStrategy::Standard
            ),
            vec![
                StaticDictEntry {
                    wid: WordId(4),
                    variant: WordVariant::Primary
                },
                StaticDictEntry {
                    wid: WordId(5),
                    variant: WordVariant::Primary
                }
            ],
        );
    }

    #[test]
    fn iterator() {
        let mut builder = StaticDictBuilder::new();

        builder.insert(
            &[syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4]],
            StaticDictEntry {
                wid: WordId(1),
                variant: WordVariant::Primary,
            },
        );
        builder.insert(
            &[syl![Bopomofo::SH, Bopomofo::TONE4]],
            StaticDictEntry {
                wid: WordId(2),
                variant: WordVariant::Primary,
            },
        );
        builder.insert(
            &[
                syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4],
                syl![Bopomofo::SH, Bopomofo::TONE4],
            ],
            StaticDictEntry {
                wid: WordId(3),
                variant: WordVariant::Primary,
            },
        );
        builder.insert(
            &[
                syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4],
                syl![Bopomofo::I, Bopomofo::AN, Bopomofo::TONE4],
            ],
            StaticDictEntry {
                wid: WordId(4),
                variant: WordVariant::Primary,
            },
        );

        let dict = builder.build();
        let mut iter = dict.iter();
        assert_eq!(
            iter.next(),
            Some((
                "ㄕˋ".parse().unwrap(),
                StaticDictEntry {
                    wid: WordId(2),
                    variant: WordVariant::Primary
                }
            ))
        );
        assert_eq!(
            iter.next(),
            Some((
                "ㄘㄜˋ".parse().unwrap(),
                StaticDictEntry {
                    wid: WordId(1),
                    variant: WordVariant::Primary
                }
            ))
        );
        assert_eq!(
            iter.next(),
            Some((
                "ㄘㄜˋ ㄧㄢˋ".parse().unwrap(),
                StaticDictEntry {
                    wid: WordId(4),
                    variant: WordVariant::Primary
                }
            ))
        );
        assert_eq!(
            iter.next(),
            Some((
                "ㄘㄜˋ ㄕˋ".parse().unwrap(),
                StaticDictEntry {
                    wid: WordId(3),
                    variant: WordVariant::Primary
                }
            ))
        );
        assert_eq!(iter.next(), None);
    }
}
