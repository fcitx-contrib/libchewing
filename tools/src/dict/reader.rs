use std::{
    fs::File,
    io::{BufRead, BufReader},
    iter::Peekable,
    path::PathBuf,
};

/// Reads Lexicon defined in GNU recfiles format with GWN-LMF schema
pub(crate) struct LexiconReader<'a> {
    paths: &'a [PathBuf],
}

impl LexiconReader<'_> {
    pub(crate) fn new<'a>(paths: &'a [PathBuf]) -> LexiconReader<'a> {
        LexiconReader { paths }
    }
    pub(crate) fn entries<'a>(
        &'a self,
    ) -> impl Iterator<Item = (String, String, Option<String>)> + 'a {
        let lines = self
            .paths
            .iter()
            .flat_map(|path| BufReader::new(File::open(path).unwrap()).lines())
            .map_while(|line| line.ok())
            .peekable();
        Entries { lines }
    }
}

/// Returns dictionary entries
pub(crate) struct Entries<T: Iterator<Item = String>> {
    lines: Peekable<T>,
}

impl<T> Iterator for Entries<T>
where
    T: Iterator<Item = String>,
{
    type Item = (String, String, Option<String>);
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            // skip all empty lines
            loop {
                let line = self.lines.peek()?;
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    self.lines.next();
                    continue;
                }
                break;
            }
            let mut form = None;
            let mut zhuyin = None;
            let mut variant = None;
            loop {
                let line = self.lines.next()?;
                let line = line.trim();
                if line.starts_with('#') || line.starts_with('+') {
                    continue;
                }
                if line.is_empty() {
                    break;
                }
                let (name, value) = line.split_once(": ")?;
                if name == "F" {
                    form = Some(value.to_owned());
                }
                if name == "Z" {
                    zhuyin = Some(value.to_owned());
                }
                if name == "V" {
                    variant = Some(value.to_owned());
                }
            }
            let Some(form) = form else {
                continue;
            };
            let Some(zhuyin) = zhuyin else {
                continue;
            };
            return Some((form, zhuyin, variant));
        }
    }
}
