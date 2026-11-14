use std::{
    fs::File,
    io::{BufWriter, Write, stdout},
    path::PathBuf,
};

use anyhow::Result;
use chewing::{
    dictionary::{StringTable, Trie},
    lm::StaticDict,
};

use crate::flags;

pub(crate) fn run(args: flags::Dump) -> Result<()> {
    let sink: Box<dyn Write> = if let Some(output) = args.output {
        if output == PathBuf::from("-") {
            Box::new(stdout())
        } else {
            Box::new(File::create(output)?)
        }
    } else {
        Box::new(stdout())
    };
    let sink = BufWriter::new(sink);
    if let Ok(dict) = Trie::open(&args.path) {
        dump_trie_csv(sink, &dict)?;
    } else if let Ok(dict) = StaticDict::open(&args.path) {
        let st = open_string_table(args.static_words.as_ref());
        dump_dict_csv(sink, st, &dict)?;
    }
    Ok(())
}

fn open_string_table(static_words: Option<&PathBuf>) -> Option<StringTable> {
    if let Ok(st) = StringTable::open_bin(static_words?) {
        return Some(st);
    } else if let Ok(st) = StringTable::open_txt(static_words?) {
        return Some(st);
    }
    None
}

fn dump_trie_csv(mut sink: BufWriter<Box<dyn Write>>, dict: &Trie) -> Result<()> {
    for (syllables, phrase) in dict.entries() {
        writeln!(
            sink,
            "{},{},{}",
            phrase,
            phrase.freq(),
            syllables
                .iter()
                .map(|syl| syl.to_string())
                .collect::<Vec<_>>()
                .join("　")
        )?;
    }
    Ok(())
}

fn dump_dict_csv(
    mut sink: BufWriter<Box<dyn Write>>,
    st: Option<StringTable>,
    dict: &StaticDict,
) -> Result<()> {
    for (syllables, entry) in dict.iter() {
        if let Some(st) = &st
            && let Some(txt) = st.get_text(entry.wid)
        {
            write!(sink, "{}", txt)?;
        } else {
            write!(sink, "{}", entry.wid)?;
        }
        writeln!(sink, ",{}", syllables)?;
    }
    Ok(())
}
