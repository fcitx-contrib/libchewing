//! User editable dictionary source

use std::{
    borrow::Borrow,
    fmt::Display,
    fs::File,
    io::{BufRead, BufReader, Write},
    path::Path,
    str::FromStr,
    sync::{Arc, RwLock, RwLockReadGuard},
};

use log::error;
use scoped_error::{expect_error, impl_context_error};

use crate::{
    dictionary::{LookupStrategy, StringTable, TrieBuf, trie_buf::ROOT_ID},
    model::WordId,
    zhuyin::{Syllable, SyllableVec},
};

/// User provided dictionary
///
/// The UserDict type implements [`Clone`] and can be cheaply cloned and
/// shared between components.
#[derive(Debug, Clone)]
pub struct UserDict {
    inner: Arc<RwLock<UserDictInner>>,
}

#[derive(Debug)]
struct UserDictInner {
    string_table: StringTable,
    records: TrieBuf<UserDictEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserDictEntry {
    pub wid: WordId,
    pub boost: i8,
}

impl UserDict {
    pub const MIN: i8 = -100;
    pub const MAX: i8 = 100;

    /// Returns an empty UserDict
    pub fn new(string_table: StringTable) -> UserDict {
        UserDict {
            inner: Arc::new(RwLock::new(UserDictInner {
                string_table,
                records: TrieBuf::new(),
            })),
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
    /// Reads user dictionary from an IO stream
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
                inner: Arc::new(RwLock::new(UserDictInner {
                    string_table,
                    records,
                })),
            })
        })
    }
    /// Writes the user dictionary to an IO stream
    pub fn to_writer<W: Write>(&self, mut writer: W) -> Result<(), UserDictError> {
        expect_error("Unable to serialize the user dictionary", || {
            let lock = self
                .inner
                .read()
                .expect("Unable to acquire UserDict reader lock");
            for (syllables, entries) in lock.records.iter() {
                for entry in entries {
                    let word = lock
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
    pub fn get_text(&self, wid: WordId) -> Option<String> {
        let lock = self
            .inner
            .read()
            .expect("Unable to acquire UserDict reader lock");
        lock.string_table.get_text(wid)
    }
    pub fn insert(&self, syllables: &[Syllable], word: &str) {
        let mut lock = self
            .inner
            .write()
            .expect("Unable to acquire UserDict writer lock");
        let wid = lock.string_table.intern(word);
        log::debug!("intern {} => {}", word, wid);
        let word_entries = lock.records.get_or_insert_mut(syllables);
        match word_entries.iter_mut().find(|e| e.wid == wid) {
            Some(item) => {
                if item.boost == Self::MIN {
                    item.boost = 0
                }
            }
            None => word_entries.push(UserDictEntry { wid, boost: 0 }),
        }
    }
    pub fn boost(&self, syllables: &[Syllable], word: &str) {
        let mut lock = self
            .inner
            .write()
            .expect("Unable to acquire UserDict writer lock");
        let wid = lock.string_table.intern(word);
        let word_entries = lock.records.get_or_insert_mut(&syllables);
        if let Some(pos) = word_entries.iter().position(|e| e.wid == wid) {
            word_entries[pos].boost = (word_entries[pos].boost + 10).clamp(Self::MIN, Self::MAX);
        } else {
            word_entries.push(UserDictEntry { wid, boost: 10 });
        }
    }
    pub fn deboost(&self, syllables: &[Syllable], word: &str) {
        let mut lock = self
            .inner
            .write()
            .expect("Unable to acquire UserDict writer lock");
        let wid = lock.string_table.intern(word);
        let word_entries = lock.records.get_or_insert_mut(&syllables);
        if let Some(pos) = word_entries.iter().position(|e| e.wid == wid) {
            word_entries[pos].boost = (word_entries[pos].boost - 10).clamp(Self::MIN, Self::MAX);
        } else {
            word_entries.push(UserDictEntry { wid, boost: -10 });
        }
    }
    pub fn remove(&self, syllables: &[Syllable], word: &str) {
        let mut lock = self
            .inner
            .write()
            .expect("Unable to acquire UserDict writer lock");
        let wid = lock.string_table.intern(word);
        let Some(word_entries) = lock.records.get_mut(&syllables) else {
            return;
        };
        if let Some(pos) = word_entries.iter().position(|e| e.wid == wid) {
            word_entries.remove(pos);
        }
    }
    pub fn ban(&self, syllables: &[Syllable], word: &str) {
        let mut lock = self
            .inner
            .write()
            .expect("Unable to acquire UserDict writer lock");
        let wid = lock.string_table.intern(word);
        let word_entries = lock.records.get_or_insert_mut(&syllables);
        if let Some(pos) = word_entries.iter().position(|e| e.wid == wid) {
            word_entries[pos].boost = Self::MIN;
        } else {
            word_entries.push(UserDictEntry {
                wid,
                boost: Self::MIN,
            });
        }
    }
    pub fn lookup_banned(&self, syllables: &[Syllable], strategy: LookupStrategy) -> Vec<WordId> {
        let lock = self
            .inner
            .read()
            .expect("Unable to acquire UserDict reader lock");
        lock.records
            .lookup(syllables, strategy)
            .into_iter()
            .filter(|e| e.boost == Self::MIN)
            .map(|e| e.wid)
            .collect()
    }
    pub fn lookup(&self, syllables: &[Syllable], strategy: LookupStrategy) -> Vec<(WordId, i8)> {
        let lock = self
            .inner
            .read()
            .expect("Unable to acquire UserDict reader lock");
        lock.records
            .lookup(syllables, strategy)
            .into_iter()
            .filter(|e| e.boost != Self::MIN)
            .map(|e| (e.wid, e.boost))
            .collect()
    }
    pub fn entries(&self) -> impl Iterator<Item = (SyllableVec, String)> + '_ {
        let lock = self
            .inner
            .read()
            .expect("Unable to acquire UserDict reader lock");
        let mut result = Vec::new();
        for (syllables, entries) in lock.records.iter() {
            for entry in entries {
                let word = lock
                    .string_table
                    .get_text(entry.wid)
                    .expect("Should have this word");
                result.push((syllables.clone(), word));
            }
        }
        result.into_iter()
    }
    pub fn iter(&self) -> UserDictIter<'_> {
        let lock = self.inner.read().unwrap();
        UserDictIter {
            lock,
            stack: vec![(ROOT_ID, 0)],
            path: SyllableVec::new(),
            pending: Some(ROOT_ID),
        }
    }
}

/// Depth-first iterator returned by [`UserDict::iter`].
///
/// Keys longer than [`SyllableVec::MAX_LEN`] cannot be represented and are
/// skipped.
#[derive(Debug)]
pub struct UserDictIter<'a> {
    lock: RwLockReadGuard<'a, UserDictInner>,
    /// `(node id, index of the next child to visit)`
    stack: Vec<(u32, usize)>,
    path: SyllableVec,
    /// Node whose values have not been yielded yet.
    pending: Option<u32>,
}

// FIXME: unify this with TrieIter with a shared iterator helper.
impl Iterator for UserDictIter<'_> {
    type Item = (SyllableVec, Vec<UserDictEntry>);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(id) = self.pending.take() {
                let node = &self.lock.records.nodes()[id as usize];
                if !node.data.is_empty() {
                    return Some((self.path, node.data.clone()));
                }
            }

            let (id, child_idx) = *self.stack.last()?;
            let children = &self.lock.records.nodes()[id as usize].children;
            if child_idx < children.len() {
                let child = children[child_idx];
                self.stack.last_mut().unwrap().1 += 1;
                if let Ok(_) = self.path.push(
                    self.lock.records.nodes()[child as usize]
                        .syllable
                        .expect("non-root nodes always have a syllable"),
                ) {
                    self.stack.push((child, 0));
                    self.pending = Some(child);
                }
            } else {
                self.stack.pop();
                self.path.pop();
            }
        }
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
    use crate::dictionary::{LookupStrategy, StringTable};
    use crate::model::WordId;
    use crate::syl;
    use crate::user::dict::UserDictEntry;
    use crate::zhuyin::Bopomofo::*;

    #[test]
    fn fuzzy_partial_prefix() {
        let st = StringTable::new();
        let dict = UserDict::new(st.clone());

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
        let dict = UserDict::new(StringTable::new());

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
                vec![UserDictEntry {
                    wid: WordId(16777217),
                    boost: 0
                }]
            ))
        );
        assert_eq!(
            iter.next(),
            Some((
                "ㄘㄜˋ".parse().unwrap(),
                vec![UserDictEntry {
                    wid: WordId(16777216),
                    boost: 0
                }]
            ))
        );
        assert_eq!(
            iter.next(),
            Some((
                "ㄘㄜˋ ㄧㄢˋ".parse().unwrap(),
                vec![UserDictEntry {
                    wid: WordId(16777220),
                    boost: 0
                }]
            ))
        );
        assert_eq!(
            iter.next(),
            Some((
                "ㄘㄜˋ ㄕˋ".parse().unwrap(),
                vec![
                    UserDictEntry {
                        wid: WordId(16777218),
                        boost: 0
                    },
                    UserDictEntry {
                        wid: WordId(16777219),
                        boost: 0
                    }
                ]
            ))
        );
        assert_eq!(iter.next(), None);
    }
}
