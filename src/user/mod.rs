//! User history and dictionary.

pub(crate) mod dict;
pub(crate) mod history_dict;
pub(crate) mod migrate;
pub(crate) mod session;

pub use self::dict::{UserDict, UserDictError};
pub use self::history_dict::{HistoryDict, HistoryDictError, HistoryKind};
pub use self::migrate::MigrateV4Error;
pub use self::migrate::migrate_v3_to_v4;
pub use self::migrate::should_migrate_from_v3;
pub use self::session::SessionHistoryDict;
