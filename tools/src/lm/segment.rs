use std::{
    fs::File,
    io::{BufRead, Write, stdin, stdout},
    path::Path,
    thread,
};

use anyhow::Result;
use chewing::{
    conversion::{Decoder, DecoderCtx, Lattice},
    dictionary::StringTable,
    lm::{LoadMode, StaticLm},
    model::Candidate,
    user::HistoryDict,
};

pub(crate) fn segment(static_lm: &Path, words: &Path) -> Result<()> {
    let lm = StaticLm::from_reader(File::open(static_lm)?, LoadMode::Eager)?;
    let string_table = StringTable::open_txt(words)?;

    let stdin = stdin().lock();

    let hist = HistoryDict::new(string_table.clone());

    let decoder = Decoder {
        lm,
        lambda: Decoder::LAMBDA,
    };

    let n_threads = thread::available_parallelism()?.get();
    let (work_send, work_recv) = crossbeam_channel::bounded::<String>(n_threads * 2);
    let (result_send, result_recv) = crossbeam_channel::bounded::<String>(4096);

    let output_handle = thread::spawn(move || {
        let mut stdout = stdout().lock();
        loop {
            let Ok(res) = result_recv.recv() else {
                return;
            };
            writeln!(stdout, "{}", res).expect("unable to write to stdout");
        }
    });
    thread::scope(|s| {
        for _ in 0..n_threads {
            s.spawn(|| {
                loop {
                    let Ok(line) = work_recv.recv() else {
                        return;
                    };
                    let lattice = Lattice::from_str(&line, |s| string_table.get_wid(s));
                    let hypotheses = decoder.decoden(DecoderCtx { hist: &hist }, lattice, 1);
                    for hyp in hypotheses {
                        let mut segmented = String::new();
                        for (i, segstr) in hyp
                            .candidates
                            .into_iter()
                            .map(|cand| match cand {
                                Candidate::Word { wid, .. } => {
                                    string_table.get_text(wid).unwrap_or("<unk>".into())
                                }
                                Candidate::Grapheme { text, .. } => text,
                                Candidate::None => "<unk>".into(),
                            })
                            .enumerate()
                        {
                            if i == 0 {
                                segmented.push_str(&segstr);
                            } else {
                                segmented.push(' ');
                                segmented.push_str(&segstr);
                            }
                        }
                        result_send
                            .send(segmented)
                            .expect("unable to send output to stdout");
                    }
                }
            });
        }
        for io in stdin.lines() {
            if let Ok(line) = io {
                work_send
                    .send(line)
                    .expect("unable to send input to worker thread");
            }
        }
        drop(work_send);
    });
    drop(result_send);
    output_handle.join().expect("failed to write to stdout");

    Ok(())
}
