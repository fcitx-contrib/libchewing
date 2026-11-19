use std::{
    fs::File,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use chewing::{
    dictionary::StringTableBuilder,
    lm::{StaticDict, StaticDictEntry},
    model::WordVariant,
    zhuyin::SyllableVec,
};

use crate::dict::reader::LexiconReader;

pub(crate) fn create_static_dict(paths: &[PathBuf], output: &Path) -> Result<()> {
    // let read_err = || format!("Failed to read dictionary source from {}", src.display());
    let dict_write_err = || format!("Failed to write dictionary index to {}", output.display());

    let reader = LexiconReader::new(paths);
    let entries = reader.entries().collect::<Vec<_>>();

    let mut builder = StringTableBuilder::new();
    for entry in &entries {
        builder.insert(entry.0.trim());
    }
    let string_table = builder.build();

    let mut dict_builder = StaticDict::builder();
    for entry in &entries {
        let syllables: SyllableVec = entry.1.parse()?;
        dict_builder.insert(
            &syllables,
            StaticDictEntry {
                wid: string_table.intern(&entry.0),
                variant: match entry.2.as_deref() {
                    Some("primary") | None => WordVariant::Primary,
                    Some("secondary") => WordVariant::Secondary,
                    Some("uncommon") => WordVariant::Uncommon,
                    Some(v) => bail!("invalid variant: {v}"),
                },
            },
        );
    }

    dict_builder
        .to_writer(File::create(output).with_context(dict_write_err)?)
        .with_context(dict_write_err)?;

    Ok(())
}

pub(crate) fn create_string_table(paths: &[PathBuf], output: &Path) -> Result<()> {
    let words_write_err = || format!("Failed to write string table to {}", output.display());

    let reader = LexiconReader::new(paths);
    let entries = reader.entries().collect::<Vec<_>>();

    let mut builder = StringTableBuilder::new();
    for entry in &entries {
        builder.insert(&entry.0);
    }

    builder
        .to_writer(File::create(output).with_context(words_write_err)?)
        .with_context(words_write_err)?;

    Ok(())
}
