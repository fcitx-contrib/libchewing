use std::{
    collections::HashMap,
    io::{BufRead, stdin},
    path::PathBuf,
};

use anyhow::Result;

use crate::dict::LexiconReader;

pub(crate) fn prepare(paths: &[PathBuf]) -> Result<()> {
    let mut bopomofo_map = HashMap::new();

    let reader = LexiconReader::new(paths);
    let entries = reader.entries().collect::<Vec<_>>();

    for entry in entries {
        let word = entry.0;
        let bopomofo = entry.1;
        if entry.2.is_none() || entry.2.is_some_and(|v| v == "primary") {
            bopomofo_map.entry(word).or_insert(bopomofo);
        }
    }

    let lock = stdin().lock();
    for io in lock.lines() {
        let line = io?;
        for part in line.split_whitespace() {
            match bopomofo_map.get(part) {
                Some(bopomofo) => {
                    print!("{} ", bopomofo);
                }
                None => {
                    print!("{} ", part);
                }
            }
        }
        println!("");
        for part in line.split_whitespace() {
            print!("{}", part.trim());
        }
        println!("");
    }
    Ok(())
}
