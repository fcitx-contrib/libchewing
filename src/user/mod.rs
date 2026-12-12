//! User history and dictionary.

pub(crate) mod corrections;
pub(crate) mod dict;
pub(crate) mod history;
pub(crate) mod migrate;

pub use self::corrections::{CorrectionIter, CorrectionMarks, CorrectionRecord, CorrectionView};
pub use self::dict::{UserDict, UserDictEntry, UserDictError, UserDictIter};
pub use self::history::{
    BiEntry, BiEntryIter, UniEntry, UniEntryIter, UserHistory, UserHistoryError, UserHistoryParam,
};
pub use self::migrate::migrate_v3_to_v4;
pub use self::migrate::migrate_windows_datadir;
pub use self::migrate::should_migrate_from_v3;
pub use self::migrate::should_migrate_windows_datadir;
