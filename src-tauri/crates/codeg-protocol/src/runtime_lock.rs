//! What `codeg-cli --standalone` and the private server it starts agree on
//! about the data directory's runtime lock. The lock itself is the app's
//! `runtime_lock`.

/// Set to `1` by `codeg-cli --standalone` for the server it starts: take the
/// data directory exclusively, or not at all.
pub const EXCLUSIVE_ENV: &str = "CODEG_REQUIRE_EXCLUSIVE_DATA_DIR";

/// How a private server ends when another runtime is alive on its data
/// directory: before any migration, any write. `EX_TEMPFAIL` of sysexits.
pub const BUSY_EXIT_CODE: u8 = 75;

/// Set to `1` by `codeg-cli --standalone` too: the server ends when its stdin
/// does — when the `codeg-cli` that started it is gone, however it went, a
/// `kill -9` included. No pid to watch, so none to mistake for another.
pub const EXIT_ON_STDIN_EOF_ENV: &str = "CODEG_EXIT_ON_STDIN_EOF";
