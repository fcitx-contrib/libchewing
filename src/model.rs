//! Common types shared by all components

use std::{
    fmt::Display,
    ops::{Deref, Range},
};

/// Locally unique id for a word
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub struct WordId(pub u32);

impl Default for WordId {
    fn default() -> Self {
        WordId::UNKNOWN
    }
}

impl Deref for WordId {
    type Target = u32;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Display for WordId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl From<u32> for WordId {
    fn from(value: u32) -> Self {
        WordId(value)
    }
}

impl WordId {
    pub(crate) const MIN_STATIC: u32 = 0x00000000;
    pub(crate) const MIN_RUNTIME: u32 = 0x01000000;
    pub(crate) const UNKNOWN: WordId = WordId(0xFF000000);
    /// Beginning of sentence token
    pub(crate) const BOS: WordId = WordId(0xFFFFFFFF);
    pub(crate) fn as_offset(&self) -> usize {
        (self.0 & 0x00FFFFFF) as usize
    }
}

/// Identify the origin of a WordId
#[derive(Debug)]
pub enum WordOrig {
    /// The word is defined in the static word list
    Static,
    /// The word is from runtime interned word list
    Runtime,
    /// Unknown origin, might be invalid
    Unknown,
}

impl WordId {
    pub fn orig(&self) -> WordOrig {
        let prefix = self.0 & 0xFF000000;
        match prefix {
            WordId::MIN_STATIC => WordOrig::Static,
            WordId::MIN_RUNTIME => WordOrig::Runtime,
            _ => WordOrig::Unknown,
        }
    }
}

/// Classify the word
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WordVariant {
    /// Is a primary usage
    Primary,
    /// Is a secondary usage
    Secondary,
    /// Is uncommon
    Uncommon,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Span {
    pub start: u8,
    pub end: u8,
}

impl Span {
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn len(&self) -> usize {
        (self.end - self.start) as usize
    }
    pub fn to_range(&self) -> Range<usize> {
        (self.start as usize)..(self.end as usize)
    }
}

/// A possible intepretation of the input state.
#[derive(Debug, Clone, Default)]
pub struct Candidate {
    pub wid: WordId,
    pub hist_prob: f64,
    pub user_pref: Option<i8>,
    pub span: Span,
}

impl PartialEq for Candidate {
    fn eq(&self, other: &Self) -> bool {
        self.wid == other.wid
    }
}

impl Candidate {
    pub(crate) fn beginning() -> Candidate {
        Candidate {
            wid: WordId::BOS,
            ..Default::default()
        }
    }
    pub(crate) fn unknown() -> Candidate {
        Candidate {
            wid: WordId::UNKNOWN,
            ..Default::default()
        }
    }
}
