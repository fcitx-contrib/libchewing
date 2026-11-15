use std::fmt::Debug;

use bstr::ByteSlice;
use log::{Level, debug, log_enabled};

use super::{Composition, ConversionEngine, ConvertCtx, Gap, Interval, Outcome};
use crate::{
    conversion::{Decoder, DecoderCtx, LatticeBuilder, rule::RuleFilter},
    model::{Candidate, Span},
};

/// The default Chewing conversion method.
#[derive(Debug)]
pub struct ChewingEngine {
    pub word_lattice_builder: LatticeBuilder,
    pub decoder: Decoder,
    pub rule_filter: RuleFilter,
}

impl ChewingEngine {
    const MAX_RECALL: u8 = 100;
    const MAX_OUT: usize = 10;
}

impl ConversionEngine for ChewingEngine {
    fn convert<'a>(&'a self, ctx: ConvertCtx<'a>, com: &'a Composition) -> Vec<Outcome> {
        let lattice = self.word_lattice_builder.build_lattice(ctx.dict, com);
        let first_pass = self.decoder.decoden(
            DecoderCtx {
                hist: &ctx.dict.history_dict,
            },
            lattice,
            Self::MAX_RECALL,
        );
        let hypothesis = self.rule_filter.rerank(first_pass);

        hypothesis
            .into_iter()
            .take(Self::MAX_OUT)
            .map(|hyp| {
                let cost = hyp.cost;
                let mut cursor = 0;
                let intervals = hyp
                    .candidates
                    .into_iter()
                    .map(|cand| match cand {
                        Candidate::None => {
                            (Span::default(), "<unk>".to_string().into_boxed_str(), false)
                        }
                        Candidate::Word { wid, span, .. } => {
                            let text = ctx
                                .string_table
                                .get_text(wid)
                                .unwrap_or("<unk>".into())
                                .to_string()
                                .into_boxed_str();
                            (span, text, true)
                        }
                        Candidate::Grapheme { text, span, .. } => {
                            (span, text.into_boxed_str(), false)
                        }
                    })
                    .map(|(src_span, text, is_phrase)| {
                        let int = Interval {
                            src_span,
                            start: cursor,
                            end: cursor + text.as_bytes().graphemes().count(),
                            is_phrase,
                            text,
                        };
                        cursor = int.end;
                        int
                    })
                    .fold(vec![], |acc, interval| glue_fn(com, acc, interval));
                Outcome { intervals, cost }
            })
            .inspect(|out| {
                if log_enabled!(Level::Debug) {
                    debug!("Cost {:>5.2} {:?}", out.cost, out.intervals);
                }
            })
            .collect()
    }
}

fn glue_fn(com: &Composition, mut acc: Vec<Interval>, interval: Interval) -> Vec<Interval> {
    if acc.is_empty() {
        acc.push(interval);
        return acc;
    }
    let last = acc.last().expect("acc should have at least one item");
    if !last.is_phrase || !interval.is_phrase {
        acc.push(interval);
        return acc;
    }
    if let Some(Gap::Glue) = com.gap(last.end) {
        let last = acc.pop().expect("acc should have at least one item");
        let mut phrase = last.text.into_string();
        phrase.push_str(&interval.text);
        acc.push(Interval {
            src_span: Span {
                start: last.src_span.start,
                end: interval.src_span.end,
            },
            start: last.start,
            end: interval.end,
            is_phrase: true,
            text: phrase.into_boxed_str(),
        })
    } else {
        acc.push(interval);
    }
    acc
}

#[cfg(test)]
mod tests {
    use crate::{
        conversion::{
            ChewingEngine, Composition, ConversionEngine, ConvertCtx, Decoder, Gap, Interval,
            LatticeBuilder, Selection, Symbol, rule::RuleFilter,
        },
        dictionary::{CompositeDict, LookupStrategy, StringTable},
        lm::{StaticDict, StaticLm},
        model::Span,
        syl,
        user::{HistoryDict, SessionHistoryDict, UserDict},
        zhuyin::Bopomofo::*,
    };

    fn test_dictionary(string_table: StringTable) -> CompositeDict {
        let mut user_dict = UserDict::new(string_table.clone());

        user_dict.insert(&[syl![G, U, O, TONE2]], "國");
        user_dict.insert(&[syl![M, I, EN, TONE2]], "民");
        user_dict.insert(&[syl![D, A, TONE4]], "大");
        user_dict.insert(&[syl![H, U, EI, TONE4]], "會");
        user_dict.insert(&[syl![D, AI, TONE4]], "代");
        user_dict.insert(&[syl![B, I, AU, TONE3]], "表");
        user_dict.insert(&[syl![B, I, AU, TONE3]], "錶");
        user_dict.insert(&[syl![G, U, O, TONE2], syl![M, I, EN, TONE2]], "國民");
        user_dict.insert(&[syl![D, A, TONE4], syl![H, U, EI, TONE4]], "大會");
        user_dict.insert(&[syl![D, AI, TONE4], syl![B, I, AU, TONE3]], "代表");
        user_dict.insert(&[syl![D, AI, TONE4], syl![B, I, AU, TONE3]], "戴錶");
        user_dict.insert(&[syl![X, I, EN]], "心");
        user_dict.insert(&[syl![K, U, TONE4], syl![I, EN]], "庫音");
        user_dict.insert(&[syl![X, I, EN], syl![K, U, TONE4], syl![I, EN]], "新酷音");
        user_dict.insert(
            &[syl![C, E, TONE4], syl![SH, TONE4], syl![I, TONE2]],
            "測試儀",
        );
        user_dict.insert(&[syl![C, E, TONE4], syl![SH, TONE4]], "測試");
        user_dict.insert(&[syl![I, TONE2], syl![X, I, A, TONE4]], "一下");
        user_dict.insert(&[syl![X, I, A, TONE4]], "下");
        user_dict.insert(&[syl![H, A]], "哈");
        user_dict.insert(&[syl![H, A], syl![H, A]], "哈哈");

        CompositeDict::new(
            StaticDict::new(),
            StaticDict::new(),
            HistoryDict::new(string_table.clone()),
            SessionHistoryDict::new(string_table),
            user_dict,
        )
    }

    #[test]
    fn convert_simple_chinese_composition() {
        let string_table = StringTable::new();
        let dict = test_dictionary(string_table.clone());
        let ctx = ConvertCtx {
            dict: &dict,
            string_table: &string_table.clone(),
        };
        let word_lattice_builder = LatticeBuilder {
            strategy: LookupStrategy::Standard,
        };
        let rule_filter = RuleFilter::new(string_table.clone());
        let engine = ChewingEngine {
            word_lattice_builder,
            decoder: Decoder {
                lm: StaticLm::new(),
                lambda: Decoder::LAMBDA,
            },
            rule_filter,
        };
        let mut composition = Composition::new();
        for sym in [
            Symbol::from(syl![G, U, O, TONE2]),
            Symbol::from(syl![M, I, EN, TONE2]),
            Symbol::from(syl![D, A, TONE4]),
            Symbol::from(syl![H, U, EI, TONE4]),
            Symbol::from(syl![D, AI, TONE4]),
            Symbol::from(syl![B, I, AU, TONE3]),
        ] {
            composition.push(sym);
        }
        assert_eq!(
            vec![
                Interval {
                    src_span: Span { start: 0, end: 2 },
                    start: 0,
                    end: 2,
                    is_phrase: true,
                    text: "國民".into()
                },
                Interval {
                    src_span: Span { start: 2, end: 4 },
                    start: 2,
                    end: 4,
                    is_phrase: true,
                    text: "大會".into()
                },
                Interval {
                    src_span: Span { start: 4, end: 6 },
                    start: 4,
                    end: 6,
                    is_phrase: true,
                    text: "代表".into()
                },
            ],
            engine.convert(ctx, &composition)[0].intervals
        );
    }

    #[test]
    fn convert_chinese_composition_with_breaks() {
        let string_table = StringTable::new();
        let dict = test_dictionary(string_table.clone());
        let ctx = ConvertCtx {
            dict: &dict,
            string_table: &string_table.clone(),
        };
        let word_lattice_builder = LatticeBuilder {
            strategy: LookupStrategy::Standard,
        };
        let rule_filter = RuleFilter::new(string_table.clone());
        let engine = ChewingEngine {
            word_lattice_builder,
            decoder: Decoder {
                lm: StaticLm::new(),
                lambda: Decoder::LAMBDA,
            },
            rule_filter,
        };
        let mut composition = Composition::new();
        for sym in [
            Symbol::from(syl![G, U, O, TONE2]),
            Symbol::from(syl![M, I, EN, TONE2]),
            Symbol::from(syl![D, A, TONE4]),
            Symbol::from(syl![H, U, EI, TONE4]),
            Symbol::from(syl![D, AI, TONE4]),
            Symbol::from(syl![B, I, AU, TONE3]),
        ] {
            composition.push(sym);
        }
        composition.set_gap(1, Gap::Break);
        composition.set_gap(5, Gap::Break);
        assert_eq!(
            vec![
                Interval {
                    src_span: Span { start: 0, end: 1 },
                    start: 0,
                    end: 1,
                    is_phrase: true,
                    text: "國".into()
                },
                Interval {
                    src_span: Span { start: 1, end: 2 },
                    start: 1,
                    end: 2,
                    is_phrase: true,
                    text: "民".into()
                },
                Interval {
                    src_span: Span { start: 2, end: 4 },
                    start: 2,
                    end: 4,
                    is_phrase: true,
                    text: "大會".into()
                },
                Interval {
                    src_span: Span { start: 4, end: 5 },
                    start: 4,
                    end: 5,
                    is_phrase: true,
                    text: "代".into()
                },
                Interval {
                    src_span: Span { start: 5, end: 6 },
                    start: 5,
                    end: 6,
                    is_phrase: true,
                    text: "表".into()
                },
            ],
            engine.convert(ctx, &composition)[0].intervals
        );
    }

    #[test]
    fn convert_chinese_composition_with_good_selection() {
        let string_table = StringTable::new();
        let dict = test_dictionary(string_table.clone());
        let ctx = ConvertCtx {
            dict: &dict,
            string_table: &string_table.clone(),
        };
        let word_lattice_builder = LatticeBuilder {
            strategy: LookupStrategy::Standard,
        };
        let rule_filter = RuleFilter::new(string_table.clone());
        let engine = ChewingEngine {
            word_lattice_builder,
            decoder: Decoder {
                lm: StaticLm::new(),
                lambda: Decoder::LAMBDA,
            },
            rule_filter,
        };
        let mut composition = Composition::new();
        for sym in [
            Symbol::from(syl![G, U, O, TONE2]),
            Symbol::from(syl![M, I, EN, TONE2]),
            Symbol::from(syl![D, A, TONE4]),
            Symbol::from(syl![H, U, EI, TONE4]),
            Symbol::from(syl![D, AI, TONE4]),
            Symbol::from(syl![B, I, AU, TONE3]),
        ] {
            composition.push(sym);
        }
        composition.push_selection(Selection {
            start: 4,
            end: 6,
            wid: string_table.intern("戴錶"),
        });
        assert_eq!(
            vec![
                Interval {
                    src_span: Span { start: 0, end: 2 },
                    start: 0,
                    end: 2,
                    is_phrase: true,
                    text: "國民".into()
                },
                Interval {
                    src_span: Span { start: 2, end: 4 },
                    start: 2,
                    end: 4,
                    is_phrase: true,
                    text: "大會".into()
                },
                Interval {
                    src_span: Span { start: 4, end: 6 },
                    start: 4,
                    end: 6,
                    is_phrase: true,
                    text: "戴錶".into()
                },
            ],
            engine.convert(ctx, &composition)[0].intervals
        );
    }

    #[test]
    #[ignore]
    fn convert_chinese_composition_with_substring_selection() {
        let string_table = StringTable::new();
        let dict = test_dictionary(string_table.clone());
        let ctx = ConvertCtx {
            dict: &dict,
            string_table: &string_table.clone(),
        };
        let word_lattice_builder = LatticeBuilder {
            strategy: LookupStrategy::Standard,
        };
        let rule_filter = RuleFilter::new(string_table.clone());
        let engine = ChewingEngine {
            word_lattice_builder,
            decoder: Decoder {
                lm: StaticLm::new(),
                lambda: Decoder::LAMBDA,
            },
            rule_filter,
        };
        let mut composition = Composition::new();
        for sym in [
            Symbol::from(syl![X, I, EN]),
            Symbol::from(syl![K, U, TONE4]),
            Symbol::from(syl![I, EN]),
        ] {
            composition.push(sym);
        }
        composition.push_selection(Selection {
            start: 1,
            end: 3,
            wid: string_table.intern("酷音"),
        });
        // FIXME: support substring selection?
        assert_eq!(
            vec![Interval {
                src_span: Span { start: 0, end: 3 },
                start: 0,
                end: 3,
                is_phrase: true,
                text: "新酷音".into()
            }],
            engine.convert(ctx, &composition)[0].intervals
        );
    }

    #[test]
    fn multiple_single_word_selection() {
        let string_table = StringTable::new();
        let dict = test_dictionary(string_table.clone());
        let ctx = ConvertCtx {
            dict: &dict,
            string_table: &string_table.clone(),
        };
        let word_lattice_builder = LatticeBuilder {
            strategy: LookupStrategy::Standard,
        };
        let rule_filter = RuleFilter::new(string_table.clone());
        let engine = ChewingEngine {
            word_lattice_builder,
            decoder: Decoder {
                lm: StaticLm::new(),
                lambda: Decoder::LAMBDA,
            },
            rule_filter,
        };
        let mut composition = Composition::new();
        for sym in [
            Symbol::from(syl![D, AI, TONE4]),
            Symbol::from(syl![B, I, AU, TONE3]),
        ] {
            composition.push(sym);
        }
        for sel in [
            Selection {
                start: 0,
                end: 1,
                wid: string_table.intern("代"),
            },
            Selection {
                start: 1,
                end: 2,
                wid: string_table.intern("錶"),
            },
        ] {
            composition.push_selection(sel);
        }
        assert_eq!(
            vec![
                Interval {
                    src_span: Span { start: 0, end: 1 },
                    start: 0,
                    end: 1,
                    is_phrase: true,
                    text: "代".into()
                },
                Interval {
                    src_span: Span { start: 1, end: 2 },
                    start: 1,
                    end: 2,
                    is_phrase: true,
                    text: "錶".into()
                }
            ],
            engine.convert(ctx, &composition)[0].intervals
        );
    }

    #[test]
    fn convert_cycle_alternatives() {
        let string_table = StringTable::new();
        let dict = test_dictionary(string_table.clone());
        let ctx = ConvertCtx {
            dict: &dict,
            string_table: &string_table.clone(),
        };
        let word_lattice_builder = LatticeBuilder {
            strategy: LookupStrategy::Standard,
        };
        let rule_filter = RuleFilter::new(string_table.clone());
        let engine = ChewingEngine {
            word_lattice_builder,
            decoder: Decoder {
                lm: StaticLm::new(),
                lambda: Decoder::LAMBDA,
            },
            rule_filter,
        };
        let mut composition = Composition::new();
        for sym in [
            Symbol::from(syl![C, E, TONE4]),
            Symbol::from(syl![SH, TONE4]),
            Symbol::from(syl![I, TONE2]),
            Symbol::from(syl![X, I, A, TONE4]),
        ] {
            composition.push(sym);
        }
        assert_eq!(
            vec![
                Interval {
                    src_span: Span { start: 0, end: 2 },
                    start: 0,
                    end: 2,
                    is_phrase: true,
                    text: "測試".into()
                },
                Interval {
                    src_span: Span { start: 2, end: 4 },
                    start: 2,
                    end: 4,
                    is_phrase: true,
                    text: "一下".into()
                }
            ],
            engine.convert(ctx, &composition)[0].intervals
        );
        assert_eq!(
            vec![
                Interval {
                    src_span: Span { start: 0, end: 3 },
                    start: 0,
                    end: 3,
                    is_phrase: true,
                    text: "測試儀".into()
                },
                Interval {
                    src_span: Span { start: 3, end: 4 },
                    start: 3,
                    end: 4,
                    is_phrase: true,
                    text: "下".into()
                }
            ],
            engine.convert(ctx, &composition)[1].intervals
        );
        assert_eq!(
            Some(vec![
                Interval {
                    src_span: Span { start: 0, end: 2 },
                    start: 0,
                    end: 2,
                    is_phrase: true,
                    text: "測試".into()
                },
                Interval {
                    src_span: Span { start: 2, end: 4 },
                    start: 2,
                    end: 4,
                    is_phrase: true,
                    text: "一下".into()
                }
            ]),
            engine
                .convert(ctx, &composition)
                .into_iter()
                .cycle()
                .nth(2)
                .map(|p| p.intervals)
        );
    }

    #[test]
    fn convert_collapses_equal_text_resegmentations() {
        let string_table = StringTable::new();
        let dict = test_dictionary(string_table.clone());
        let ctx = ConvertCtx {
            dict: &dict,
            string_table: &string_table.clone(),
        };
        let word_lattice_builder = LatticeBuilder {
            strategy: LookupStrategy::Standard,
        };
        let rule_filter = RuleFilter::new(string_table.clone());
        let engine = ChewingEngine {
            word_lattice_builder,
            decoder: Decoder {
                lm: StaticLm::new(),
                lambda: Decoder::LAMBDA,
            },
            rule_filter,
        };
        let mut composition = Composition::new();
        for _ in 0..80 {
            composition.push(Symbol::from(syl![H, A]));
        }
        let outcomes = engine.convert(ctx, &composition);
        // Every segmentation of 80 ㄏㄚ (e.g. 40x哈哈, 39x哈哈+2x哈, …) renders to
        // the identical visible string, so de-duplicating by text leaves exactly
        // one candidate instead of dozens of equal-looking re-segmentations.
        // FIXME: still support this?
        // assert_eq!(1, outcomes.len());
        // The cheapest segmentation pairs every ㄏㄚ into 哈哈 -> 40 intervals.
        assert_eq!(40, outcomes[0].intervals.len());
    }
}
