//! A generic trie buffer keyed by syllable sequences.

use std::collections::VecDeque;

use crate::{
    dictionary::LookupStrategy,
    zhuyin::{Syllable, SyllableVec},
};

/// Index of the root node. The root is always the first node in the arena and
/// carries no syllable.
pub(crate) const ROOT_ID: u32 = 0;

/// An in-memory trie keyed by [`Syllable`] slices.
///
/// Every node may carry an arbitrary number of values of type `T`, so one
/// syllable sequence can be mapped to multiple entries.
#[derive(Debug)]
pub struct TrieBuf<T> {
    nodes: Vec<TrieNode<T>>,
}

#[derive(Debug)]
pub(crate) struct TrieNode<T> {
    /// `None` only for the root node.
    pub(crate) syllable: Option<Syllable>,
    /// Child node ids, kept sorted by the child's syllable.
    pub(crate) children: Vec<u32>,
    pub(crate) data: Vec<T>,
}

impl<T> TrieBuf<T> {
    /// Creates an empty TrieBuf with only the root node.
    pub fn new() -> TrieBuf<T> {
        TrieBuf {
            nodes: vec![TrieNode {
                syllable: None,
                children: Vec::new(),
                data: Vec::new(),
            }],
        }
    }

    /// Returns true if the TrieBuf is empty.
    pub fn is_empty(&self) -> bool {
        self.nodes.len() == 1
    }

    /// Returns the id of the child of `id` labelled `syl`, if any.
    fn child(&self, id: u32, syl: Syllable) -> Option<u32> {
        let children = &self.nodes[id as usize].children;
        let idx = children
            .binary_search_by(|&c| self.nodes[c as usize].syllable.cmp(&Some(syl)))
            .ok()?;
        Some(children[idx])
    }

    /// Returns the node matching `syllables` exactly.
    fn find(&self, syllables: &[Syllable]) -> Option<u32> {
        let mut id = ROOT_ID;
        for &syl in syllables {
            id = self.child(id, syl)?;
        }
        Some(id)
    }

    /// Returns the node matching `syllables`, creating any missing nodes in
    /// the process.
    fn find_or_insert(&mut self, syllables: &[Syllable]) -> u32 {
        let mut id = ROOT_ID;
        for &syl in syllables {
            let found = {
                let children = &self.nodes[id as usize].children;
                children.binary_search_by(|&c| self.nodes[c as usize].syllable.cmp(&Some(syl)))
            };
            id = match found {
                Ok(idx) => self.nodes[id as usize].children[idx],
                Err(idx) => {
                    let next = self.alloc_node(syl);
                    self.nodes[id as usize].children.insert(idx, next);
                    next
                }
            };
        }
        id
    }

    /// Allocates a new internal node and returns the new node id.
    fn alloc_node(&mut self, syllable: Syllable) -> u32 {
        let id = self.nodes.len() as u32;
        self.nodes.push(TrieNode {
            syllable: Some(syllable),
            children: Vec::new(),
            data: Vec::new(),
        });
        id
    }

    /// Removes every node except the root.
    pub fn clear(&mut self) {
        self.nodes.truncate(1);
        self.nodes[0].children.clear();
        self.nodes[0].data.clear();
    }

    /// Returns the values attached to the node matching `syllables`.
    pub fn get(&self, syllables: &[Syllable]) -> Option<&[T]> {
        let id = self.find(syllables)?;
        Some(&self.nodes[id as usize].data)
    }

    /// Returns the values attached to the node matching `syllables` mutably.
    pub fn get_mut(&mut self, syllables: &[Syllable]) -> Option<&mut Vec<T>> {
        let id = self.find(syllables)?;
        Some(&mut self.nodes[id as usize].data)
    }

    /// Returns the value list for `syllables`, inserting the node path if it
    /// does not exist yet.
    pub fn get_or_insert_mut(&mut self, syllables: &[Syllable]) -> &mut Vec<T> {
        let id = self.find_or_insert(syllables) as usize;
        &mut self.nodes[id].data
    }

    /// Inserts `data` under the given syllable sequence.
    ///
    /// Inserting a value that is already attached to the same node is a no-op.
    pub fn insert(&mut self, syllables: &[Syllable], data: T)
    where
        T: PartialEq,
    {
        let id = self.find_or_insert(syllables) as usize;
        let node = &mut self.nodes[id];
        if !node.data.contains(&data) {
            node.data.push(data);
        }
    }

    /// Looks up all values attached to `syllables`.
    ///
    /// Every syllable must be matched by one trie level; the returned values
    /// therefore only come from nodes at exactly `syllables.len()` levels
    /// deep. Results preserve insertion order.
    pub fn lookup(&self, syllables: &[Syllable], strategy: LookupStrategy) -> Vec<&T> {
        let mut threads: VecDeque<u32> = VecDeque::new();
        threads.push_back(ROOT_ID);

        // Perform a BFS search so that fuzzy strategies can fan out.
        for syl in syllables {
            debug_assert!(syl.to_u16() != 0);
            for _ in 0..threads.len() {
                let id = threads.pop_front().unwrap();
                for &child_id in &self.nodes[id as usize].children {
                    let node = &self.nodes[child_id as usize];
                    let entry = node.syllable.map_or(0, |s| s.to_u16());
                    if syllable_matches(strategy, entry, syl) {
                        threads.push_back(child_id);
                    }
                }
            }
            if threads.is_empty() {
                return Vec::new();
            }
        }

        threads
            .iter()
            .flat_map(|&id| self.nodes[id as usize].data.iter())
            .collect()
    }

    /// Iterates over every non-empty `(syllables, values)` pair in
    /// lexicographic order.
    pub fn iter(&self) -> TrieIter<'_, T> {
        TrieIter {
            nodes: &self.nodes,
            stack: vec![(ROOT_ID, 0)],
            path: Vec::new(),
            pending: Some(ROOT_ID),
        }
    }

    pub(crate) fn nodes(&self) -> &[TrieNode<T>] {
        &self.nodes
    }
}

impl<T> Default for TrieBuf<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Depth-first iterator returned by [`TrieBuf::iter`].
///
/// Keys longer than [`SyllableVec::MAX_LEN`] cannot be represented and are
/// skipped.
#[derive(Debug)]
pub struct TrieIter<'a, T> {
    nodes: &'a [TrieNode<T>],
    /// `(node id, index of the next child to visit)`
    stack: Vec<(u32, usize)>,
    path: Vec<Syllable>,
    /// Node whose values have not been yielded yet.
    pending: Option<u32>,
}

impl<'a, T> Iterator for TrieIter<'a, T> {
    type Item = (SyllableVec, &'a [T]);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(id) = self.pending.take() {
                let node = &self.nodes[id as usize];
                if !node.data.is_empty() {
                    if let Ok(syllables) = SyllableVec::try_from(self.path.as_slice()) {
                        return Some((syllables, node.data.as_slice()));
                    }
                }
            }

            let (id, child_idx) = *self.stack.last()?;
            let children = &self.nodes[id as usize].children;
            if child_idx < children.len() {
                let child = children[child_idx];
                self.stack.last_mut().unwrap().1 += 1;
                self.path.push(
                    self.nodes[child as usize]
                        .syllable
                        .expect("non-root nodes always have a syllable"),
                );
                self.stack.push((child, 0));
                self.pending = Some(child);
            } else {
                self.stack.pop();
                // No-op for the root, whose node carries no syllable.
                self.path.pop();
            }
        }
    }
}

/// Tests whether a node's raw syllable value satisfies the lookup strategy.
///
/// Shared by [`TrieBuf`] and [`StaticDict`] so the in-memory and serialized
/// lookups stays in sync.
///
/// [`StaticDict`]: crate::lm::StaticDict
pub(crate) fn syllable_matches(strategy: LookupStrategy, entry: u16, syl: &Syllable) -> bool {
    match strategy {
        LookupStrategy::Standard => entry == syl.to_u16(),
        LookupStrategy::FuzzyPartialPrefix => {
            if entry == 0 {
                return false;
            }
            Syllable::try_from(entry).map_or(false, |s| s.starts_with(*syl))
        }
    }
}

#[cfg(test)]
mod test {
    use super::TrieBuf;
    use crate::dictionary::LookupStrategy;
    use crate::syl;
    use crate::zhuyin::Bopomofo;

    #[test]
    fn insert_and_lookup() {
        let mut trie = TrieBuf::new();
        trie.insert(&[syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4]], 1u32);
        trie.insert(&[syl![Bopomofo::SH, Bopomofo::TONE4]], 2u32);
        trie.insert(
            &[
                syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4],
                syl![Bopomofo::I, Bopomofo::AN, Bopomofo::TONE4],
            ],
            3u32,
        );
        trie.insert(
            &[
                syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4],
                syl![Bopomofo::I, Bopomofo::AN, Bopomofo::TONE4],
            ],
            4u32,
        );
        // Duplicate insert is ignored.
        trie.insert(
            &[
                syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4],
                syl![Bopomofo::I, Bopomofo::AN, Bopomofo::TONE4],
            ],
            3u32,
        );

        assert_eq!(
            trie.lookup(
                &[syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4]],
                LookupStrategy::Standard
            ),
            [&1u32]
        );
        assert_eq!(
            trie.lookup(
                &[
                    syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4],
                    syl![Bopomofo::I, Bopomofo::AN, Bopomofo::TONE4],
                ],
                LookupStrategy::Standard
            ),
            [&3u32, &4u32]
        );
        // A prefix query matches the same node under the fuzzy strategy.
        assert_eq!(
            trie.lookup(
                &[syl![Bopomofo::C, Bopomofo::E, Bopomofo::TONE4]],
                LookupStrategy::FuzzyPartialPrefix
            ),
            [&1u32]
        );
        // Unknown keys produce nothing.
        assert!(
            trie.lookup(&[syl![Bopomofo::B]], LookupStrategy::Standard)
                .is_empty()
        );
    }
}
