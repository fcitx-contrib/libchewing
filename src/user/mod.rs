//! User history and dictionary.

pub mod corrections;
pub mod dict;
pub mod history;
pub mod migrate;

#[doc(inline)]
pub use self::dict::UserDict;
#[doc(inline)]
pub use self::history::UserHistory;
#[doc(inline)]
pub use self::migrate::migrate_v3_to_v4;
#[doc(inline)]
pub use self::migrate::should_migrate_from_v3;
