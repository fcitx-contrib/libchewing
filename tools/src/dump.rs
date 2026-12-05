use std::{
    fs::File,
    io::{BufWriter, Write, stdout},
    path::PathBuf,
};

use anyhow::Result;
use chewing::{
    dictionary::{StringTable, Trie},
    lm::StaticDict,
    user::UserHistory,
};
use scoped_error::ErrorExt;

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
    let mut st = StringTable::new();
    if let Ok(dict) = Trie::open(&args.path) {
        dump_trie_csv(sink, &dict)?;
    } else if let Ok(dict) = StaticDict::open(&args.path) {
        let st = open_string_table(args.static_words.as_ref());
        dump_dict_csv(sink, st, &dict)?;
    } else if let Ok(hist) = UserHistory::open(&args.path, &mut st) {
        dump_hist_csv(sink, st, &hist)?;
    }
    Ok(())
}

fn open_string_table(static_words: Option<&PathBuf>) -> Option<StringTable> {
    StringTable::open(static_words?)
        .inspect_err(|e| eprintln!("Error: {}", e.report()))
        .ok()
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

fn dump_hist_csv(
    mut sink: BufWriter<Box<dyn Write>>,
    st: StringTable,
    hist: &UserHistory,
) -> Result<()> {
    writeln!(sink, "# ======== params ========")?;
    let params = hist.params();
    writeln!(sink, "# half_life = {}", params.half_life)?;
    writeln!(sink, "# generation = {}", params.generation)?;
    writeln!(sink, "# unigram_total = {}", params.unigram_total)?;
    writeln!(
        sink,
        "# unigram_total_last_gen = {}",
        params.unigram_total_last_gen
    )?;
    writeln!(sink, "# ======= unigrams ========")?;
    for (syllables, entry) in hist.iter_uni() {
        if let Some(txt) = st.get_text(entry.wid) {
            writeln!(
                sink,
                "{},{},{},{}",
                txt, syllables, entry.count, entry.last_gen
            )?;
        }
    }
    writeln!(sink, "# ======== bigrams ========")?;
    for ((wid1, wid2), entry) in hist.iter_bi() {
        if let Some(txt1) = st.get_text(*wid1)
            && let Some(txt2) = st.get_text(*wid2)
        {
            writeln!(sink, "{} {},{},{}", txt1, txt2, entry.count, entry.last_gen)?;
        }
    }
    writeln!(sink, "# ======== corrections ========")?;
    for corr in hist.iter_corr() {
        if let Some(left) = st.get_text(corr.left)
            && let Some(right) = st.get_text(corr.right)
            && let Some(word) = st.get_text(corr.wid)
        {
            writeln!(
                sink,
                "{},{},{},{},{}",
                corr.seq, left, right, corr.syllables, word
            )?;
        }
    }
    Ok(())
}
