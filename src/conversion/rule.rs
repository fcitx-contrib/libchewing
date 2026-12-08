//! Rules Engine

use bstr::ByteSlice;

use crate::{
    conversion::{Hypothesis, OrderedF64},
    dictionary::StringTable,
};

/// Rule based filter
#[derive(Debug)]
pub struct RuleFilter {
    enabled: bool,
}

#[rustfmt::skip]
const NUMBERS: &[&str] = &[
    "1", "2", "3", "4", "5", "6", "7", "8", "9", "0",
    "１", "２", "３", "４", "５", "６", "７", "８", "９", "０",
    "一", "二", "三", "四", "五", "六", "七", "八", "九", "十",
    "零", "百", "千", "萬", "億"
];

#[rustfmt::skip]
const NUM_X: &[&str] = &[
    "年", "月", "日", "路", "巷", "弄", "鄰", "里", "號", "樓", "個", "隻",
];

#[rustfmt::skip]
const ADDR_CTX: &[&str] = &[
    "區", "路", "巷", "弄", "鄰", "里", "號", "樓",
];

impl RuleFilter {
    pub fn new() -> RuleFilter {
        RuleFilter { enabled: false }
    }

    pub fn enable(&mut self) {
        self.enabled = true;
    }

    pub fn rerank(&self, st: &StringTable, hyp: Vec<Hypothesis>) -> Vec<Hypothesis> {
        if !self.enabled {
            return hyp;
        }
        let mut adjusted: Vec<Hypothesis> = hyp
            .into_iter()
            .map(|mut hyp| {
                let surface = self.to_surface(st, &hyp);
                for start in 0..surface.len() {
                    hyp.cost -= self.match_num_x(&surface[start..]);
                    hyp.cost -= self.match_nth(&surface[start..]);
                }
                hyp.cost -= self.match_more_more(&surface);
                hyp.cost -= self.match_address(&surface);
                hyp
            })
            .collect();
        adjusted.sort_by_key(|hyp| OrderedF64(hyp.cost));
        adjusted
    }

    fn to_surface(&self, st: &StringTable, hyp: &Hypothesis) -> Vec<String> {
        hyp.candidates
            .iter()
            .map(|cand| {
                st.get_text(cand.wid)
                    .map(str::to_owned)
                    .unwrap_or(String::new())
            })
            .collect::<String>()
            .as_bytes()
            .graphemes()
            .map(|s| s.to_owned())
            .collect()
    }

    fn match_num_x(&self, cand: &[String]) -> f64 {
        if cand.len() < 2 {
            return 0.0;
        }
        if !NUMBERS.iter().any(|&n| n == cand[0]) {
            return 0.0;
        }
        if NUM_X.iter().any(|&n| n == cand[1]) {
            return 2.0;
        }
        0.0
    }
    fn match_address(&self, cand: &[String]) -> f64 {
        if cand.iter().any(|w| ADDR_CTX.iter().any(|a| a == w)) {
            let score = cand
                .windows(2)
                .filter(|w| {
                    ADDR_CTX.iter().all(|a| *a != w[0]) && ADDR_CTX.iter().any(|a| *a == w[1])
                })
                .count() as f64;
            if score > 1.0 {
                return score * 2.0;
            }
        }
        0.0
    }
    fn match_nth(&self, cand: &[String]) -> f64 {
        if cand.len() < 2 {
            return 0.0;
        }
        if cand[0] != "第" {
            return 0.0;
        }
        if NUM_X.iter().any(|&n| n == cand[1]) {
            return 2.0;
        }
        0.0
    }
    fn match_more_more(&self, cand: &[String]) -> f64 {
        if cand.iter().filter(|&n| n == "越").count() >= 2 {
            return 2.0;
        }
        0.0
    }
}
