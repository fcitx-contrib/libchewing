//! Static Dictionary

use std::{
    collections::VecDeque,
    fs::File,
    io::{BufRead, BufReader, Write},
    path::Path,
    sync::Arc,
};

use scoped_error::{bail, expect_error, impl_context_error};

use crate::{
    bare::{BareDecoder, BareEncoder},
    dictionary::{
        LookupStrategy, TrieBuf,
        trie_buf::{ROOT_ID, syllable_matches},
    },
    model::WordId,
    zhuyin::Syllable,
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

struct TrieNodeView<'a>(&'a [u8]);

impl TrieNodeView<'_> {
    const SIZE: usize = 8;
    fn syllable(&self) -> u16 {
        u16::from_le_bytes(self.0[6..8].try_into().unwrap())
    }
    fn child_begin(&self) -> usize {
        u32::from_le_bytes(self.0[..4].try_into().unwrap()) as usize * Self::SIZE
    }
    fn child_end(&self) -> usize {
        (u32::from_le_bytes(self.0[..4].try_into().unwrap()) as usize)
            .saturating_add(u16::from_le_bytes(self.0[4..6].try_into().unwrap()) as usize)
            * Self::SIZE
    }
}

struct TrieLeafView<'a>(&'a [u8]);

impl TrieLeafView<'_> {
    const SIZE: usize = 8;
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
    type Item = WordId;

    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        let mut bytes = [0u8; 4];
        bytes[0] = self.reader.read_u8().ok()?;
        bytes[1] = self.reader.read_u8().ok()?;
        bytes[2] = self.reader.read_u8().ok()?;
        Some(WordId(u32::from_le_bytes(bytes)))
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
                let _tag = decoder.read_u32()?;
                let _data = decoder.skip_data()?;
            }
            let index = decoder.read_data()?.into_boxed_slice();
            let words = decoder.read_data()?.into_boxed_slice();
            Ok(StaticDict {
                inner: Arc::new(StaticDictInner { index, words }),
            })
        })
    }

    pub(crate) fn lookup(&self, syllables: &[Syllable], strategy: LookupStrategy) -> Vec<WordId> {
        let dict = self.inner.index.as_ref();
        let data = self.inner.words.as_ref();

        bail_if_oob!(0, TrieNodeView::SIZE, dict.len());
        let root = TrieNodeView(&dict[..TrieNodeView::SIZE]);

        // Return early for empty dictionary
        if root.child_begin() == root.child_end() {
            return vec![];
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
}

/// Builds a [`StaticDict`] from syllable sequences mapped to [`WordId`]s.
pub type StaticDictBuilder = TrieBuf<WordId>;

/// A slot in the breadth-first serialization queue.
enum WriteSlot<'a> {
    /// A trie node that still needs to be written.
    Node(u32),
    /// The data owned by a node.
    Data(&'a [WordId]),
}

impl TrieBuf<WordId> {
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
                        for wid in words {
                            data_encoder.write_data_exact(&wid.0.to_le_bytes()[..3])?;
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
                        // Sort the children by their syllables. Not really
                        // required, but it makes binary search possible later.
                        let mut children = node.children.clone();
                        children.sort_by_key(|&child_id| nodes[child_id as usize].syllable);
                        queue.extend(children.into_iter().map(WriteSlot::Node));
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
    use crate::model::WordId;
    use crate::syl;
    use crate::zhuyin::Bopomofo;

    use super::StaticDict;
    use super::StaticDictBuilder;

    #[test]
    fn build() {
        let mut buf = Vec::<u8>::new();
        let mut builder = StaticDictBuilder::new();

        builder.insert(
            &[syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4]],
            WordId(1),
        );
        builder.insert(&[syl![Bopomofo::SH, Bopomofo::TONE4]], WordId(2));
        builder.insert(
            &[
                syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4],
                syl![Bopomofo::SH, Bopomofo::TONE4],
            ],
            WordId(3),
        );
        builder.insert(
            &[
                syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4],
                syl![Bopomofo::I, Bopomofo::AN, Bopomofo::TONE4],
            ],
            WordId(4),
        );

        builder.to_writer(&mut buf).unwrap();

        assert_eq!(
            &[
                67, 72, 83, 68, 0, 0, 72, 1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 1, 0, 4, 34, 4, 0, 0,
                0, 3, 0, 28, 40, 0, 0, 0, 0, 3, 0, 0, 0, 3, 0, 0, 0, 3, 0, 0, 0, 7, 0, 0, 0, 1, 0,
                204, 0, 8, 0, 0, 0, 1, 0, 4, 34, 6, 0, 0, 0, 3, 0, 0, 0, 9, 0, 0, 0, 3, 0, 0, 0,
                12, 2, 0, 0, 1, 0, 0, 4, 0, 0, 3, 0, 0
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
            builder.insert(syllables, *wid);
        }

        builder.to_writer(&mut buf).unwrap();

        let dict = StaticDict::from_reader(buf.as_slice()).unwrap();

        assert_eq!(
            dict.lookup(
                &[syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4]],
                LookupStrategy::Standard
            ),
            vec![WordId(1)],
        );
        assert_eq!(
            dict.lookup(
                &[syl![Bopomofo::SH, Bopomofo::TONE4]],
                LookupStrategy::Standard
            ),
            vec![WordId(2)],
        );
        assert_eq!(
            dict.lookup(
                &[
                    syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4],
                    syl![Bopomofo::SH, Bopomofo::TONE4],
                ],
                LookupStrategy::Standard
            ),
            vec![WordId(3)],
        );
        assert_eq!(
            dict.lookup(
                &[
                    syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4],
                    syl![Bopomofo::I, Bopomofo::AN, Bopomofo::TONE4],
                ],
                LookupStrategy::Standard
            ),
            vec![WordId(4), WordId(5)],
        );
    }
}
