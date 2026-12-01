//! User editable dictionary and preferences.

use std::{
    borrow::Borrow,
    fmt::Display,
    fs::File,
    io::{BufRead, BufReader, Write},
    path::Path,
    str::FromStr,
};

use log::error;
use scoped_error::{expect_error, impl_context_error};

use crate::{
    dictionary::{LookupStrategy, StringTable, TrieBuf, TrieIter, WordId},
    zhuyin::{Syllable, SyllableVec},
};

/// User provided dictionary and preferences.
#[derive(Debug)]
pub struct UserDict {
    string_table: StringTable,
    records: TrieBuf<UserDictEntry>,
}

/// A single user dictionary entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserDictEntry {
    /// The [`WordId`] of the entry.
    pub wid: WordId,
    /// User preference of the word [-100, 100].
    pub boost: i8,
}

impl UserDict {
    /// Minimum deboosting of an entry.
    pub const MIN: i8 = -100;
    /// Maximum boosting of an entry.
    pub const MAX: i8 = 100;

    /// Returns an empty UserDict.
    pub fn new(string_table: StringTable) -> UserDict {
        UserDict {
            string_table,
            records: TrieBuf::new(),
        }
    }
    /// Initialize an empty UserDict on the filesystem.
    ///
    /// If a file already exists then it will be truncated.
    pub fn init<P: AsRef<Path>>(path: P) -> Result<(), UserDictError> {
        expect_error("Failed to initialize UserDict", || {
            let dict = Self::new(StringTable::new());
            let file = File::create(path)?;
            dict.to_writer(file)?;
            Ok(())
        })
    }
    /// Open an UserDict file and read from it.
    pub fn open<P: AsRef<Path>>(
        path: P,
        string_table: StringTable,
    ) -> Result<UserDict, UserDictError> {
        expect_error("Failed to open user dictionary", || {
            let file = File::open(path)?;
            let reader = BufReader::new(file);
            Ok(UserDict::from_reader(reader, string_table)?)
        })
    }
    /// Reads user dictionary from an IO stream.
    pub fn from_reader<R: BufRead>(
        readr: R,
        string_table: StringTable,
    ) -> Result<UserDict, UserDictError> {
        expect_error("Failed to parse user dictionary", || {
            let mut records = TrieBuf::new();

            for (i, io) in readr.lines().enumerate() {
                let line = io?;
                let mut parts = line.split(',');
                let word = parts
                    .next()
                    .ok_or_else(|| format!("invalid format at line {i}: {line}"))?;
                let bopomofo = parts
                    .next()
                    .ok_or_else(|| format!("invalid format at line {i}: {line}"))?;
                let boost = parts
                    .next()
                    .map(|b| i8::from_str(b).unwrap_or(0).clamp(Self::MIN, Self::MAX))
                    .unwrap_or(0);
                let Ok(syllables) = bopomofo.trim().parse::<SyllableVec>() else {
                    error!(
                        "Skipping {bopomofo}: longer than max allowed length {}",
                        SyllableVec::MAX_LEN
                    );
                    continue;
                };

                let wid = string_table.intern(word);
                let key: &[Syllable] = syllables.borrow();
                records
                    .get_or_insert_mut(key)
                    .push(UserDictEntry { wid, boost });
            }
            Ok(UserDict {
                string_table,
                records,
            })
        })
    }
    /// Writes the user dictionary to an IO stream.
    pub fn to_writer<W: Write>(&self, mut writer: W) -> Result<(), UserDictError> {
        expect_error("Unable to serialize the user dictionary", || {
            for (syllables, entries) in self.records.iter() {
                for entry in entries {
                    let word = self
                        .string_table
                        .get_text(entry.wid)
                        .expect("Should have this word");
                    writeln!(
                        writer,
                        "{},{},{}",
                        word,
                        display_syllables(&syllables),
                        entry.boost
                    )?;
                }
            }
            Ok(())
        })
    }
    /// Converts `wid` to [String].
    ///
    /// This is a convenient method over [StringTable::get_text()].
    pub fn get_text(&self, wid: WordId) -> Option<String> {
        self.string_table.get_text(wid)
    }
    /// Inserts a new word to the user dictionary with no preference.
    pub fn insert(&mut self, syllables: &[Syllable], word: &str) {
        self.insert_with_pref(syllables, word, 0);
    }
    /// Inserts a new word to the user dictionary with preference.
    pub fn insert_with_pref(&mut self, syllables: &[Syllable], word: &str, boost: i8) {
        let wid = self.string_table.intern(word);
        log::debug!("intern {} => {}", word, wid);
        let word_entries = self.records.get_or_insert_mut(syllables);
        match word_entries.iter_mut().find(|e| e.wid == wid) {
            Some(item) => item.boost = boost,
            None => word_entries.push(UserDictEntry { wid, boost: boost }),
        }
    }
    /// Boosts the user preference by `10`.
    pub fn boost(&mut self, syllables: &[Syllable], word: &str) {
        let wid = self.string_table.intern(word);
        let word_entries = self.records.get_or_insert_mut(&syllables);
        if let Some(pos) = word_entries.iter().position(|e| e.wid == wid) {
            word_entries[pos].boost = (word_entries[pos].boost + 10).clamp(Self::MIN, Self::MAX);
        } else {
            word_entries.push(UserDictEntry { wid, boost: 10 });
        }
    }
    /// Deboosts the user preference by `10`.
    pub fn deboost(&mut self, syllables: &[Syllable], word: &str) {
        let wid = self.string_table.intern(word);
        let word_entries = self.records.get_or_insert_mut(&syllables);
        if let Some(pos) = word_entries.iter().position(|e| e.wid == wid) {
            word_entries[pos].boost = (word_entries[pos].boost - 10).clamp(Self::MIN, Self::MAX);
        } else {
            word_entries.push(UserDictEntry { wid, boost: -10 });
        }
    }
    /// Removes the word from the user dictionary.
    pub fn remove(&mut self, syllables: &[Syllable], word: &str) {
        let wid = self.string_table.intern(word);
        let Some(word_entries) = self.records.get_mut(&syllables) else {
            return;
        };
        if let Some(pos) = word_entries.iter().position(|e| e.wid == wid) {
            word_entries.remove(pos);
        }
    }
    /// Sets the user preference to [MIN](Self::MIN), which removes it from candidate list.
    pub fn ban(&mut self, syllables: &[Syllable], word: &str) {
        let wid = self.string_table.intern(word);
        let word_entries = self.records.get_or_insert_mut(&syllables);
        if let Some(pos) = word_entries.iter().position(|e| e.wid == wid) {
            word_entries[pos].boost = Self::MIN;
        } else {
            word_entries.push(UserDictEntry {
                wid,
                boost: Self::MIN,
            });
        }
    }
    /// Finds banned words.
    pub fn lookup_banned(&self, syllables: &[Syllable], strategy: LookupStrategy) -> Vec<WordId> {
        self.records
            .lookup(syllables, strategy)
            .into_iter()
            .filter(|e| e.boost == Self::MIN)
            .map(|e| e.wid)
            .collect()
    }
    /// Finds words from `syllables`.
    pub fn lookup(&self, syllables: &[Syllable], strategy: LookupStrategy) -> Vec<(WordId, i8)> {
        self.records
            .lookup(syllables, strategy)
            .into_iter()
            .filter(|e| e.boost != Self::MIN)
            .map(|e| (e.wid, e.boost))
            .collect()
    }
    /// Returns an iterator that returns all user dictionary entries.
    pub fn iter(&self) -> UserDictIter<'_> {
        UserDictIter {
            inner: self.records.iter(),
        }
    }
}

/// Depth-first iterator returned by [`UserDict::iter`].
///
/// Keys longer than [`SyllableVec::MAX_LEN`] cannot be represented and are
/// skipped.
#[derive(Debug)]
pub struct UserDictIter<'a> {
    inner: TrieIter<'a, UserDictEntry>,
}

impl<'a> Iterator for UserDictIter<'a> {
    type Item = (SyllableVec, &'a [UserDictEntry]);

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next()
    }
}

fn display_syllables(syllables: &[Syllable]) -> impl Display {
    syllables
        .iter()
        .map(|syl| syl.to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

impl_context_error!(pub UserDictError);

#[cfg(test)]
mod tests {
    use super::UserDict;
    use crate::dictionary::{LookupStrategy, StringTable, WordId};
    use crate::syl;
    use crate::user::dict::UserDictEntry;
    use crate::zhuyin::Bopomofo::*;

    #[test]
    fn fuzzy_partial_prefix() {
        let st = StringTable::new();
        let mut dict = UserDict::new(st.clone());

        dict.insert(&[syl![C, E, TONE4], syl![SH, TONE4]], "測試");
        assert_eq!(
            dict.lookup(
                &[syl![C, E, TONE4], syl![SH, TONE4]],
                LookupStrategy::Standard
            ),
            vec![(st.intern("測試"), 0)],
        );
        assert_eq!(
            dict.lookup(
                &[syl![C, E, TONE4], syl![SH, TONE4]],
                LookupStrategy::FuzzyPartialPrefix
            ),
            vec![(st.intern("測試"), 0)],
        );
        assert_eq!(
            dict.lookup(&[syl![C, E], syl![SH]], LookupStrategy::FuzzyPartialPrefix),
            vec![(st.intern("測試"), 0)],
        );
        assert_eq!(
            dict.lookup(&[syl![C, E, TONE4]], LookupStrategy::FuzzyPartialPrefix),
            vec![],
        );
    }

    #[test]
    fn iterator() {
        let mut dict = UserDict::new(StringTable::new());

        dict.insert(&[syl![C, E, TONE4]], "測");
        dict.insert(&[syl![SH, TONE4]], "試");
        dict.insert(&[syl![C, E, TONE4], syl![SH, TONE4]], "測試");
        dict.insert(&[syl![C, E, TONE4], syl![SH, TONE4]], "策士");
        dict.insert(&[syl![C, E, TONE4], syl![I, AN, TONE4]], "測驗");

        let mut iter = dict.iter();
        assert_eq!(
            iter.next(),
            Some((
                "ㄕˋ".parse().unwrap(),
                &[UserDictEntry {
                    wid: WordId(16777217),
                    boost: 0
                }][..]
            ))
        );
        assert_eq!(
            iter.next(),
            Some((
                "ㄘㄜˋ".parse().unwrap(),
                &[UserDictEntry {
                    wid: WordId(16777216),
                    boost: 0
                }][..]
            ))
        );
        assert_eq!(
            iter.next(),
            Some((
                "ㄘㄜˋ ㄧㄢˋ".parse().unwrap(),
                &[UserDictEntry {
                    wid: WordId(16777220),
                    boost: 0
                }][..]
            ))
        );
        assert_eq!(
            iter.next(),
            Some((
                "ㄘㄜˋ ㄕˋ".parse().unwrap(),
                &[
                    UserDictEntry {
                        wid: WordId(16777218),
                        boost: 0
                    },
                    UserDictEntry {
                        wid: WordId(16777219),
                        boost: 0
                    }
                ][..]
            ))
        );
        assert_eq!(iter.next(), None);
    }
}
