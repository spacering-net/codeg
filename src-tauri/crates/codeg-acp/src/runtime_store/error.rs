use std::path::{Path, PathBuf};

use super::cli::Cli;
use super::fetch::FetchError;
use super::install::{HeldBackReason, SignatureError};

/// Why a store operation failed. Local paths stay in the message.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("cannot access {}: {source}", .path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("cannot read {}: {source}", .path.display())]
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error(transparent)]
    Fetch(#[from] FetchError),
    /// The vendor's release data is missing something or doesn't parse.
    #[error("unexpected release data from {url}: {reason}")]
    Vendor { url: String, reason: String },
    #[error("{what}: sha256 {actual} does not match the published {expected}")]
    Checksum {
        what: String,
        expected: String,
        actual: String,
    },
    #[error("{what}: {actual} bytes, the release says {expected}")]
    Size {
        what: String,
        expected: u64,
        actual: u64,
    },
    /// The signature of the vendor's release data was not accepted.
    #[error("{cli} {version} was not installed and nothing was changed: {reason}")]
    Signature {
        cli: Cli,
        version: String,
        reason: SignatureError,
    },
    /// The package itself is damaged or not what it should be. A disk that
    /// can't take it is [`StoreError::Io`].
    #[error("cannot unpack the download: {0}")]
    Unpack(String),
    /// The installed copy doesn't start or doesn't say the expected version.
    #[error("{cli} {version} does not run: {reason}")]
    Validate {
        cli: Cli,
        version: String,
        reason: String,
        /// It ran to its end and said so itself; otherwise it didn't start,
        /// or not in time.
        ran: bool,
    },
    #[error("{cli} {version} is marked broken")]
    Broken { cli: Cli, version: String },
    /// Below the catalog floor: Codeg doesn't launch it, so doesn't install
    /// it either.
    #[error("{cli} {version} is older than {floor}, the oldest Codeg runs")]
    BelowFloor {
        cli: Cli,
        version: String,
        floor: String,
    },
    /// An automatic upgrade the store moved past while it downloaded (a
    /// newer activation, a rollback, a failed start), or a takeover whose CLI
    /// was removed meanwhile: not committed.
    #[error("{cli} {version} was not activated: {reason}")]
    Superseded {
        cli: Cli,
        version: String,
        reason: HeldBackReason,
    },
    /// Codeg's copy of `version` is damaged but a running session uses it:
    /// it is replaced once that session ends.
    #[error("{cli} {version} needs repairing but is in use; try again once its sessions end")]
    InUse { cli: Cli, version: String },
    /// The user stopped the install: not a failure.
    #[error("the install was cancelled")]
    Cancelled,
    #[error("{cli} {version} is not installed")]
    NotInstalled { cli: Cli, version: String },
    #[error("{cli} has no build for this platform")]
    UnsupportedPlatform { cli: Cli },
    #[error("no version of {cli} to install")]
    NoVersion { cli: Cli },
    #[error("not a version: {0:?}")]
    BadVersion(String),
    #[error("{0}")]
    Other(String),
}

pub(crate) fn io(path: &Path, source: std::io::Error) -> StoreError {
    StoreError::Io {
        path: path.to_path_buf(),
        source,
    }
}
