//! Systems and user phrase dictionaries.
#![allow(deprecated)]

use std::fmt::Debug;

mod composite;
mod phrase;
mod string_table;
mod trie;
pub(crate) mod trie_buf;
mod word_id;

pub use self::composite::CompositeDict;
pub use self::composite::CompositeEntry;
pub use self::phrase::{Entries, Phrase, Phrases};
pub use self::string_table::StringTable;
pub use self::string_table::StringTableBuilder;
pub use self::trie::{Trie, TrieOpenOptions};
pub use self::trie_buf::{TrieBuf, TrieIter};
pub use self::word_id::{WordId, WordOrig, WordVariant};

/// The lookup strategy hint for dictionary.
///
/// If the dictionary supports the lookup strategy it should try to use.
/// Otherwise fallback to standard.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupStrategy {
    /// The native lookup strategy supported by the dictionary.
    #[default]
    Standard,
    /// Try to fuzzy match partial syllables using only preffix.
    FuzzyPartialPrefix,
}
