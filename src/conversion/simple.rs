use crate::{
    conversion::{Composition, ConversionEngine, ConvertCtx, Interval, Outcome, Span},
    dictionary::LookupStrategy,
};

/// Simple engine does not perform any intelligent conversion.
#[derive(Debug)]
pub struct SimpleEngine;

impl ConversionEngine for SimpleEngine {
    fn convert<'a>(&'a self, ctx: ConvertCtx<'a>, comp: &'a Composition) -> Vec<Outcome> {
        let mut intervals = vec![];

        for (i, sym) in comp.symbols().iter().enumerate() {
            if comp
                .selections()
                .iter()
                .any(|selection| selection.intersect_range(i, i + 1))
            {
                continue;
            }
            if sym.is_char() {
                intervals.push(Interval {
                    src: Span {
                        start: i,
                        end: i + 1,
                    },
                    start: i,
                    end: i + 1,
                    text: sym.to_char().unwrap().to_string().into_boxed_str(),
                });
            } else {
                let phrase = ctx
                    .dict
                    .lookup(&[sym.to_syllable().unwrap()], LookupStrategy::Standard)
                    .first()
                    .cloned();
                let phrase_str = phrase.map_or_else(
                    || sym.to_syllable().unwrap().to_string(),
                    |cand| {
                        ctx.string_table
                            .get_text(cand.wid)
                            .unwrap_or("".into())
                            .to_string()
                    },
                );
                intervals.push(Interval {
                    src: Span {
                        start: i,
                        end: i + 1,
                    },
                    start: i,
                    end: i + 1,
                    text: phrase_str.into_boxed_str(),
                })
            }
        }
        intervals.extend(comp.selections().into_iter().filter_map(|s| {
            if let Some(text) = ctx.string_table.get_text(s.wid) {
                Some(Interval {
                    src: Span {
                        start: s.start,
                        end: s.end,
                    },
                    start: s.start,
                    end: s.end,
                    text: text.to_owned().into_boxed_str(),
                })
            } else {
                None
            }
        }));
        intervals.sort_by_key(|int| int.start);
        vec![Outcome {
            intervals,
            cost: 0.0,
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::SimpleEngine;
    use crate::{
        conversion::{Composition, ConversionEngine, ConvertCtx, Interval, Outcome, Span, Symbol},
        dictionary::{CompositeDict, StringTable},
        lm::StaticDict,
        syl,
        user::{UserDict, UserHistory},
        zhuyin::Bopomofo::*,
    };

    fn test_dictionary(st: &mut StringTable) -> CompositeDict {
        let mut user_dict = UserDict::new();

        user_dict.insert(&[syl![G, U, O, TONE2]], st.intern("國"));
        user_dict.insert(&[syl![M, I, EN, TONE2]], st.intern("民"));
        user_dict.insert(&[syl![D, A, TONE4]], st.intern("大"));
        user_dict.insert(&[syl![H, U, EI, TONE4]], st.intern("會"));
        user_dict.insert(&[syl![D, AI, TONE4]], st.intern("代"));
        user_dict.insert(&[syl![B, I, AU, TONE3]], st.intern("表"));
        user_dict.insert(&[syl![B, I, AU, TONE3]], st.intern("錶"));
        user_dict.insert(
            &[syl![G, U, O, TONE2], syl![M, I, EN, TONE2]],
            st.intern("國民"),
        );
        user_dict.insert(
            &[syl![D, A, TONE4], syl![H, U, EI, TONE4]],
            st.intern("大會"),
        );
        user_dict.insert(
            &[syl![D, AI, TONE4], syl![B, I, AU, TONE3]],
            st.intern("代表"),
        );
        user_dict.insert(
            &[syl![D, AI, TONE4], syl![B, I, AU, TONE3]],
            st.intern("戴錶"),
        );
        user_dict.insert(&[syl![X, I, EN]], st.intern("心"));
        user_dict.insert(&[syl![K, U, TONE4], syl![I, EN]], st.intern("庫音"));
        user_dict.insert(
            &[syl![X, I, EN], syl![K, U, TONE4], syl![I, EN]],
            st.intern("新酷音"),
        );
        user_dict.insert(
            &[syl![C, E, TONE4], syl![SH, TONE4], syl![I, TONE2]],
            st.intern("測試儀"),
        );
        user_dict.insert(&[syl![C, E, TONE4], syl![SH, TONE4]], st.intern("測試"));
        user_dict.insert(&[syl![I, TONE2], syl![X, I, A, TONE4]], st.intern("一下"));
        user_dict.insert(&[syl![X, I, A, TONE4]], st.intern("下"));
        user_dict.insert(&[syl![H, A]], st.intern("哈"));
        user_dict.insert(&[syl![H, A], syl![H, A]], st.intern("哈哈"));

        CompositeDict::new(StaticDict::new(), UserHistory::new(), user_dict)
    }

    #[test]
    fn convert_simple_chinese_composition() {
        let mut string_table = StringTable::new();
        let dict = test_dictionary(&mut string_table);
        let ctx = ConvertCtx {
            dict: &dict,
            string_table: &string_table,
        };
        let engine = SimpleEngine;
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
            vec![Outcome {
                intervals: vec![
                    Interval {
                        src: Span { start: 0, end: 1 },
                        start: 0,
                        end: 1,
                        text: "國".into()
                    },
                    Interval {
                        src: Span { start: 1, end: 2 },
                        start: 1,
                        end: 2,
                        text: "民".into()
                    },
                    Interval {
                        src: Span { start: 2, end: 3 },
                        start: 2,
                        end: 3,
                        text: "大".into()
                    },
                    Interval {
                        src: Span { start: 3, end: 4 },
                        start: 3,
                        end: 4,
                        text: "會".into()
                    },
                    Interval {
                        src: Span { start: 4, end: 5 },
                        start: 4,
                        end: 5,
                        text: "代".into()
                    },
                    Interval {
                        src: Span { start: 5, end: 6 },
                        start: 5,
                        end: 6,
                        text: "表".into()
                    },
                ],
                cost: 0.0
            }],
            engine.convert(ctx, &composition)
        );
    }
}
