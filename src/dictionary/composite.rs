use crate::{
    conversion::{Candidate, Span},
    dictionary::{LookupStrategy, WordId, WordVariant},
    lm::StaticDict,
    user::{UserDict, UserHistory, corrections::CorrectionMarks},
    zhuyin::Syllable,
};

/// Combines the result from static, user, and runtime dictionary lookup.
#[derive(Debug)]
pub struct CompositeDict {
    pub(crate) static_dict: StaticDict,
    pub(crate) user_history: UserHistory,
    pub(crate) user_dict: UserDict,
}

/// Result from combined dictionary lookup.
#[derive(Debug, Clone, Default)]
pub struct CompositeEntry {
    /// Entry word.
    pub wid: WordId,
    /// Entry log10 probability from [UserHistory].
    pub hist_prob: f64,
    /// Corrections
    pub corr: CorrectionMarks,
    /// User preference from [UserDict].
    pub user_pref: Option<i8>,
}

// TODO: move this to Candidate
impl CompositeEntry {
    /// Combine the dictionary entry with a [Span] to form a [Candidate].
    pub(crate) fn to_candidate(&self, span: Span) -> Candidate {
        Candidate {
            wid: self.wid,
            hist_prob: self.hist_prob,
            corr: self.corr.clone(),
            user_pref: self.user_pref,
            src: span,
        }
    }
}

impl CompositeDict {
    /// Returns a new `CompositeDict`.
    pub fn new(
        static_dict: StaticDict,
        user_history: UserHistory,
        user_dict: UserDict,
    ) -> CompositeDict {
        CompositeDict {
            static_dict,
            user_history,
            user_dict,
        }
    }

    /// Looks up `syllables` from all dictionaries and returns the combined result.
    pub fn lookup(&self, syllables: &[Syllable], strategy: LookupStrategy) -> Vec<CompositeEntry> {
        const SECONDARY_BOOST: i8 = -1;
        const UNCOMMON_BOOST: i8 = UserDict::MIN + 1;
        const SUPPRESSION: i8 = UserDict::MIN / 2;
        // base value
        let mut res: Vec<_> = self
            .static_dict
            .lookup(syllables, strategy)
            .into_iter()
            .map(|ent| {
                let boost = match ent.variant {
                    WordVariant::Primary => None,
                    WordVariant::Secondary => Some(SECONDARY_BOOST),
                    WordVariant::Uncommon => Some(UNCOMMON_BOOST),
                };
                (ent.wid, f64::NEG_INFINITY, boost)
            })
            .collect();
        // history boost
        for (wid, hist_prob) in self.user_history.unigram(syllables, strategy) {
            if let Some(pos) = res.iter().position(|cand| cand.0 == wid) {
                res[pos].1 = hist_prob;
            } else {
                res.push((wid, hist_prob, None));
            }
        }
        // history suppression
        for wid in self.user_history.suppressed(syllables, strategy) {
            if let Some(pos) = res.iter().position(|cand| cand.0 == wid) {
                res[pos].2 = Some(SUPPRESSION);
            } else {
                res.push((wid, f64::NEG_INFINITY, Some(SUPPRESSION)));
            }
        }
        // user boost
        for (wid, user_pref) in self.user_dict.lookup(syllables, strategy) {
            if let Some(pos) = res.iter().position(|w| w.0 == wid) {
                res[pos].2 = Some(user_pref);
            } else {
                res.push((wid, f64::NEG_INFINITY, Some(user_pref)));
            }
        }
        let banned = self.user_dict.lookup_banned(syllables, strategy);
        let view = self.user_history.corrections_for(syllables);
        res.into_iter()
            .filter(|cand| !banned.contains(&cand.0))
            .map(|cand| CompositeEntry {
                wid: cand.0,
                hist_prob: cand.1,
                corr: view.marks(cand.0),
                user_pref: cand.2,
            })
            .collect()
    }
}
