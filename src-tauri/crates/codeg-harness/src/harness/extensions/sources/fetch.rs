//! The one download path of the self-installed sources (extensions plan
//! §10.1 "通用规则"; plan deltas D28; `code-map/harness.md` §8). Stream I4;
//! npm (I2), GitHub (I3), archive URLs (I4) and indexes (I5) call it, so
//! these signatures are fixed.
//!
//! Rules:
//!
//! - **Proxy**: Codeg's proxy settings are process environment variables
//!   read when a `reqwest::Client` is built; [`http_client`] caches its
//!   client with the proxy fingerprint
//!   (`network::proxy::current_proxy_env_vars` + `current_no_proxy_env_vars`)
//!   and rebuilds it when that changes.
//! - **No transparent decompression** (`.gzip(false)`, `.brotli(false)`):
//!   checksums are of the file's own bytes; a server labelling a `.tgz`
//!   `Content-Encoding: gzip` must not change them.
//! - **Streaming**: the body is written to `dest` as it arrives while its
//!   SHA-256 (and SHA-512, for npm's SRI) are computed; nothing is buffered
//!   whole, no size limit unless the caller sets one.
//! - **Timeouts**: a connect timeout, a stall timeout (no byte for
//!   [`FetchRequest::stall_timeout`]) and an overall one; cancellation
//!   through the `CancellationToken` ([`SourceError::Cancelled`], `dest`
//!   removed).
//! - **Rate limits**: 429, and GitHub's 403 with `x-ratelimit-remaining: 0`,
//!   are `SourceError::RateLimited` with the server's retry hint.
//! - **Credentials**: a bearer token goes only to the request's own origin;
//!   redirects to another origin drop it (custom redirect policy), and the
//!   token never appears in an error or a log line.
//! - **No allow-list**: any host, `http://` too (the user chose it).

use std::path::{Path, PathBuf};
use std::time::Duration;

use codeg_extension::install::SourceError;
use codeg_extension::settings::SecretValue;
use codeg_extension::ExtError;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// Connect timeout of every request.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Default stall timeout of a download.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(60);

/// Default overall timeout of a metadata request.
pub const METADATA_TIMEOUT: Duration = Duration::from_secs(30);

/// Default size cap of a metadata answer (npm packuments can be large).
pub const METADATA_CAP: u64 = 32 * 1024 * 1024;

/// One download.
#[derive(Debug, Clone)]
pub struct FetchRequest<'a> {
    /// The URL (`http` or `https`).
    pub url: &'a str,
    /// `Authorization: Bearer …`, sent only to the URL's own origin.
    pub bearer: Option<&'a SecretValue>,
    /// An `Accept` header (GitHub asset downloads need
    /// `application/octet-stream`).
    pub accept: Option<&'a str>,
    /// Where to write the body (a file inside the operation's staging
    /// directory; created, or replaced).
    pub dest: &'a Path,
    /// Refuse when the body exceeds this many bytes (`None`: no limit).
    pub max_bytes: Option<u64>,
    /// Fail when no byte arrives for this long.
    pub stall_timeout: Duration,
    /// Fail when the whole download takes longer (`None`: no limit).
    pub total_timeout: Option<Duration>,
}

/// A finished download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Downloaded {
    /// The file written.
    pub path: PathBuf,
    /// Its size.
    pub bytes: u64,
    /// SHA-256 of the bytes, lowercase hex.
    pub sha256: String,
    /// SHA-512 of the bytes, standard base64 (for SRI `sha512-…`).
    pub sha512_base64: String,
    /// The final URL after redirects.
    pub final_url: String,
    /// The `Content-Type`, when given.
    pub content_type: Option<String>,
}

/// The shared client (proxy fingerprint cache, no decompression, connect
/// timeout, UA `codeg/<version>`).
pub fn http_client() -> Result<reqwest::Client, SourceError> {
    // NOT_IMPLEMENTED(I4)
    Err(ExtError::not_implemented("I4").into())
}

/// Downloads `request.url` into `request.dest` (see the module docs).
pub async fn download(
    request: FetchRequest<'_>,
    cancel: &CancellationToken,
) -> Result<Downloaded, SourceError> {
    // NOT_IMPLEMENTED(I4)
    let _ = (request, cancel);
    Err(ExtError::not_implemented("I4").into())
}

/// A JSON GET (npm packuments, the GitHub API, index files): at most `cap`
/// bytes, `timeout` overall. 404 is `SourceError::NotFound`, 401/403
/// (without a rate limit) `AuthRequired`.
pub async fn get_json(
    url: &str,
    bearer: Option<&SecretValue>,
    timeout: Duration,
    cap: u64,
    cancel: &CancellationToken,
) -> Result<Value, SourceError> {
    // NOT_IMPLEMENTED(I4)
    let _ = (url, bearer, timeout, cap, cancel);
    Err(ExtError::not_implemented("I4").into())
}

/// Checks an SRI string (`sha512-…`, also `sha256-…`/`sha1-…`, several
/// space-separated: the strongest known one must match) against a
/// download. Errors with `SourceError::Integrity`.
pub fn check_sri(integrity: &str, downloaded: &Downloaded) -> Result<(), SourceError> {
    // NOT_IMPLEMENTED(I4)
    let _ = (integrity, downloaded);
    Err(ExtError::not_implemented("I4").into())
}

/// Checks a download's SHA-256 against an expected lowercase or uppercase
/// hex digest. Errors with `SourceError::Integrity`.
pub fn check_sha256(expected: &str, downloaded: &Downloaded) -> Result<(), SourceError> {
    // NOT_IMPLEMENTED(I4)
    let _ = (expected, downloaded);
    Err(ExtError::not_implemented("I4").into())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "I4: pending"]
    async fn fetch_streams_to_disk_and_hashes() {
        // A local server (127.0.0.1:0) serving 5 MB: dest holds the bytes,
        // sha256 and sha512 match a direct computation.
    }

    #[tokio::test]
    #[ignore = "I4: pending"]
    async fn fetch_does_not_decompress_gzip_labelled_archives() {
        // The server answers a .tgz with `Content-Encoding: gzip`: the file
        // written is the gzip bytes as served, and the hash is theirs.
    }

    #[tokio::test]
    #[ignore = "I4: pending"]
    async fn fetch_cancel_removes_the_partial_file() {
        // Cancel mid-body: `Cancelled`, dest does not exist.
    }

    #[tokio::test]
    #[ignore = "I4: pending"]
    async fn fetch_stall_timeout_fails_the_download() {
        // A server that stops sending (paused time past stall_timeout):
        // `Network` naming the timeout.
    }

    #[tokio::test]
    #[ignore = "I4: pending"]
    async fn fetch_rate_limit_is_reported_with_retry_after() {
        // 429 with Retry-After: 30 → RateLimited { retry_after_secs: 30 }.
    }

    #[tokio::test]
    #[ignore = "I4: pending"]
    async fn fetch_bearer_is_not_sent_across_origins() {
        // A redirect to another port: the second server sees no
        // Authorization header.
    }

    #[test]
    #[ignore = "I4: pending"]
    fn fetch_sri_and_sha256_checks() {
        // sha512-<base64> matching passes, a different one is Integrity;
        // check_sha256 accepts upper-case hex.
    }

    #[test]
    #[ignore = "I4: pending"]
    fn fetch_client_is_rebuilt_when_the_proxy_changes() {
        // Two http_client calls with a changed HTTPS_PROXY in between (under
        // temp-env): different clients; unchanged: the cached one.
    }
}
