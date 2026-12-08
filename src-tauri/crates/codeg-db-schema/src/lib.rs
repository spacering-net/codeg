//! Codeg's database schema: the SeaORM entities (`db::entities`) and the
//! migrations that build the tables they map (`db::migration`). The root
//! crate re-exports both at `codeg_lib::db::{entities, migration}`.

pub mod db;
