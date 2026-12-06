//! `db` in the app's package: everything `codeg-core`'s `db` has, plus the
//! startup entry point `init_database`, which applies a pending backup restore
//! before it opens the database through `init_database_with` (the restore
//! reaches far above the database layer, so it cannot live in core).

pub use codeg_core::db::*;

mod bootstrap;
pub use bootstrap::init_database;
