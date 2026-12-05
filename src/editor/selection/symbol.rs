use std::{
    fs::File,
    io::{BufRead, BufReader, Result},
    path::Path,
};

use bstr::ByteSlice;

use crate::conversion::Symbol;

#[derive(Debug, Default, Clone)]
pub struct SymbolSelector {
    category: Vec<(String, usize)>,
    table: Vec<String>,
    cursor: Option<u8>,
}

impl SymbolSelector {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<SymbolSelector> {
        let file = File::open(path)?;
        let reader = BufReader::new(file);
        SymbolSelector::new(reader)
    }
    pub fn new<R: BufRead>(reader: R) -> Result<SymbolSelector> {
        let mut category = Vec::new();
        let mut table = Vec::new();
        for line in reader.lines() {
            let line = line?;
            if line.contains('=') {
                let (cat, tab) = line.split_once('=').expect("at last one separator");
                category.push((cat.to_owned(), table.len()));
                table.push(tab.to_owned());
            } else {
                category.push((line, usize::MAX));
            }
        }

        Ok(SymbolSelector {
            category,
            table,
            cursor: None,
        })
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.category.is_empty()
    }
    pub(crate) fn menu(&self) -> Vec<String> {
        match self.cursor {
            Some(cursor) => self.table[cursor as usize]
                .as_bytes()
                .graphemes()
                .map(|c| c.to_string())
                .collect(),
            None => self.category.iter().map(|cat| cat.0.clone()).collect(),
        }
    }
    pub(crate) fn select(&mut self, n: usize) -> Option<String> {
        match self.cursor {
            None => {
                if self.category.len() <= n {
                    return None;
                }
                let cat = &self.category[n];
                // not really a category but a single select
                if cat.1 == usize::MAX {
                    self.cursor = None;
                    if cat.0.is_empty() {
                        None
                    } else {
                        Some(cat.0.clone())
                    }
                } else {
                    self.cursor = Some(cat.1 as u8);
                    None
                }
            }
            Some(cursor) => {
                self.cursor = None;
                self.table[cursor as usize]
                    .as_bytes()
                    .graphemes()
                    .nth(n)
                    .map(String::from)
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct SpecialSymbolSelector {
    symbol: Symbol,
}

impl SpecialSymbolSelector {
    pub(crate) fn new(symbol: Symbol) -> SpecialSymbolSelector {
        SpecialSymbolSelector { symbol }
    }
    pub(crate) fn menu(&self) -> Vec<String> {
        match self.find_category() {
            Some(cat) => cat
                .as_bytes()
                .graphemes()
                .skip(1)
                .map(|c| c.to_string())
                .collect(),
            None => Vec::new(),
        }
    }
    pub(crate) fn select(&self, n: usize) -> Option<String> {
        self.find_category()
            .and_then(|cat| cat.as_bytes().graphemes().skip(1).nth(n).map(String::from))
    }
    fn find_category(&self) -> Option<&str> {
        let my_cat = self.symbol.to_char()?;
        Self::TABLE
            .iter()
            .find(|cat| cat.contains(&my_cat))
            .copied()
    }
    const TABLE: &'static [&'static str; 55] = &[
        "0ø",
        "[「『《〈【〔",
        "]」』》〉】〕",
        "{｛",
        "}｝",
        "<，←",
        ">。→．",
        "?？¿",
        "!！Ⅰ¡",
        "@＠Ⅱ⊕⊙㊣﹫",
        "#＃Ⅲ﹟",
        "$＄Ⅳ€﹩￠∮￡￥",
        "%％Ⅴ",
        "^︿Ⅵ﹀︽︾",
        "&＆Ⅶ﹠",
        "*＊Ⅷ×※╳﹡☯☆★",
        "(（Ⅸ",
        ")）Ⅹ",
        "_-—－―–←→＿￣﹍﹉﹎﹊﹏﹋…‥¯⋯",
        "+＋±﹢",
        "=＝≒≠≡≦≧﹦",
        "`』『′‵",
        "~～",
        ":：；︰﹕",
        "\"；",
        "\'、＂＇…‥",
        "\\＼↖↘﹨",
        "/／÷↗↙∕",
        "|↑↓∣∥｜︳︴",
        "AÅΑα├╠╟╞",
        "BΒβ∵",
        "CΧχ┘╯╝╜╛㏄℃㎝♣©",
        "DΔδ◇◆┤╣╢╡♦",
        "EΕε┐╮╗╓╕",
        "FΦψ│║♀",
        "GΓγ",
        "HΗη♥",
        "IΙι",
        "Jφ",
        "KΚκ㎞㏎",
        "LΛλ㏒㏑",
        "MΜμ♂ℓ㎎㏕㎜㎡",
        "NΝν№",
        "OΟο",
        "PΠπ",
        "QΘθД┌╭╔╓╒",
        "RΡρ─═®",
        "SΣσ∴□■┼╬╪╫∫§♠",
        "TΤτθ△▲▽▼™⊿™",
        "UΥυμ∪∩",
        "Vν",
        "WΩω┬╦╤╥",
        "XΞξ┴╩╧╨",
        "YΨ",
        "ZΖζ└╰╚╙╘",
    ];
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::SpecialSymbolSelector;
    use super::SymbolSelector;
    use crate::conversion::Symbol;
    use crate::syl;
    use crate::zhuyin::Bopomofo;

    #[test]
    fn select_level_one_leaf() {
        let reader = io::Cursor::new("…\n※\n常用符號=，、。\n快速\n");
        let mut sel = SymbolSelector::new(reader).expect("should parse");

        assert_eq!(vec!["…", "※", "常用符號", "快速"], sel.menu());
        assert_eq!(String::from('…'), sel.select(0).unwrap());
        assert_eq!(String::from("快速"), sel.select(3).unwrap());
    }

    #[test]
    fn select_level_two_leaf() {
        let reader = io::Cursor::new("…\n※\n常用符號=，、。\n");
        let mut sel = SymbolSelector::new(reader).expect("should parse");

        assert_eq!(vec!["…", "※", "常用符號"], sel.menu());
        assert_eq!(None, sel.select(2));
        assert_eq!(vec!["，", "、", "。"], sel.menu());
        assert_eq!(String::from('，'), sel.select(0).unwrap());
    }

    #[test]
    fn select_empty_level_two_leaf() {
        let reader = io::Cursor::new("…\n※\n常用符號=，、。\n\n");
        let mut sel = SymbolSelector::new(reader).expect("should parse");

        assert_eq!(vec!["…", "※", "常用符號", ""], sel.menu());
        assert_eq!(None, sel.select(3));
        assert_eq!(vec!["…", "※", "常用符號", ""], sel.menu());
    }

    #[test]
    fn special_symbol_of_multi_codepoint_character_has_no_category() {
        // No category holds an emoji sequence, so the menu is empty rather
        // than the lookup panicking
        let symbol = Symbol::Grapheme("\u{1F468}\u{200D}\u{1F469}".to_owned());
        let sel = SpecialSymbolSelector::new(symbol);

        assert!(sel.menu().is_empty());
        assert_eq!(None, sel.select(0));
    }

    #[test]
    fn special_symbol_of_syllable_has_no_category() {
        let sel = SpecialSymbolSelector::new(Symbol::from(syl![Bopomofo::C, Bopomofo::E]));

        assert!(sel.menu().is_empty());
        assert_eq!(None, sel.select(0));
    }

    #[test]
    fn special_symbol_of_plain_character_still_works() {
        let sel = SpecialSymbolSelector::new(Symbol::Grapheme('('.to_string()));

        assert_eq!(vec!["（", "Ⅸ"], sel.menu());
        assert_eq!(Some(String::from('（')), sel.select(0));
    }

    #[test]
    fn select_multi_codepoint_level_one_leaf() {
        let reader =
            io::Cursor::new("\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\n\u{1F1F9}\u{1F1FC}\n");
        let mut sel = SymbolSelector::new(reader).expect("should parse");

        assert_eq!(
            vec![
                "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}",
                "\u{1F1F9}\u{1F1FC}"
            ],
            sel.menu()
        );
        assert_eq!(
            String::from("\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}"),
            sel.select(0).unwrap()
        );
    }

    #[test]
    fn select_multi_codepoint_level_two_leaf() {
        // A row of a keycap sequence, an ideographic variation sequence and a
        // plain character
        let reader = io::Cursor::new("符號=1\u{FE0F}\u{20E3}\u{908A}\u{E0100}\u{908A}\n");
        let mut sel = SymbolSelector::new(reader).expect("should parse");

        assert_eq!(None, sel.select(0));
        assert_eq!(
            vec!["1\u{FE0F}\u{20E3}", "\u{908A}\u{E0100}", "\u{908A}"],
            sel.menu()
        );
        assert_eq!(String::from("\u{908A}\u{E0100}"), sel.select(1).unwrap());
    }
}
