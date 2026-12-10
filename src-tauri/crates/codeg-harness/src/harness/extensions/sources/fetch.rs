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
//!
//! Status codes, for [`download`] and [`get_json`] alike: 404 is
//! `NotFound`; 429, and 403 with `x-ratelimit-remaining: 0`, are
//! `RateLimited` (`Retry-After`, else `x-ratelimit-reset` minus now); any
//! other 401 or 403 is `AuthRequired` for the host that answered; any other
//! failure is `Network`. Redirects (301, 302, 303, 307, 308) are followed
//! here, at most [`MAX_REDIRECTS`] of them; the bearer token goes with a hop
//! only when its scheme, host and port are those of the URL first asked
//! for. Error messages and log lines name a URL by its host and path only:
//! never its query (a redirect's temporary signature) nor the token.

use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use codeg_extension::install::SourceError;
use codeg_extension::settings::SecretValue;
use codeg_extension::unpack::UnpackError;
use reqwest::header::{HeaderMap, ACCEPT, CONTENT_TYPE, LOCATION, RETRY_AFTER};
use serde_json::Value;
use sha2::{Digest, Sha256, Sha512};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;
use url::Url;

/// Connect timeout of every request.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Default stall timeout of a download.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(60);

/// Default overall timeout of a metadata request.
pub const METADATA_TIMEOUT: Duration = Duration::from_secs(30);

/// Default size cap of a metadata answer (npm packuments can be large).
pub const METADATA_CAP: u64 = 32 * 1024 * 1024;

/// The most redirects one request follows.
pub const MAX_REDIRECTS: usize = 10;

/// `codeg/<version>`, like the rest of Codeg's HTTP clients.
const USER_AGENT: &str = concat!("codeg/", env!("CARGO_PKG_VERSION"));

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

// ---------------------------------------------------------------------------
// The client
// ---------------------------------------------------------------------------

/// The proxy variables a client was built under.
type ProxyFingerprint = Vec<(String, String)>;

/// One cached client and the proxy settings it was built under.
struct ClientCache {
    slot: Mutex<Option<(ProxyFingerprint, reqwest::Client)>>,
    /// How many clients this cache built (tests tell a rebuild from a reuse
    /// by it; clients cannot be compared).
    #[cfg(test)]
    builds: std::sync::atomic::AtomicUsize,
}

impl ClientCache {
    const fn new() -> Self {
        Self {
            slot: Mutex::new(None),
            #[cfg(test)]
            builds: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// The cached client when it was built under `fingerprint`, else a new
    /// one, cached in its place. The lock is never held across an await
    /// (building a client does not wait).
    fn client(&self, fingerprint: ProxyFingerprint) -> Result<reqwest::Client, SourceError> {
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((cached, client)) = slot.as_ref() {
            if *cached == fingerprint {
                return Ok(client.clone());
            }
        }
        let client = build_client()?;
        #[cfg(test)]
        self.builds
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        *slot = Some((fingerprint, client.clone()));
        Ok(client)
    }
}

static CLIENT: ClientCache = ClientCache::new();

/// Every variable a reqwest client samples its proxy decision from when it
/// is built: the proxy addresses and the bypass list.
fn proxy_fingerprint() -> ProxyFingerprint {
    let mut fingerprint = crate::network::proxy::current_proxy_env_vars();
    fingerprint.extend(crate::network::proxy::current_no_proxy_env_vars());
    fingerprint
}

fn build_client() -> Result<reqwest::Client, SourceError> {
    // `no_*` rather than `gzip(false)`/`brotli(false)`: they exist whatever
    // decompression features another crate turns on, and switch all of them
    // off.
    reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .user_agent(USER_AGENT)
        .build()
        .map_err(|error| SourceError::Network {
            message: format!(
                "cannot set up the HTTP client: {}",
                error_chain(&error.without_url())
            ),
        })
}

/// The shared client (proxy fingerprint cache, no decompression, connect
/// timeout, UA `codeg/<version>`).
pub fn http_client() -> Result<reqwest::Client, SourceError> {
    CLIENT.client(proxy_fingerprint())
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

fn parse_url(url: &str) -> Result<Url, SourceError> {
    // The input may carry a token in its query: never echo it.
    let parsed = Url::parse(url).map_err(|error| SourceError::InvalidSpec {
        message: format!("not a URL ({error})"),
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(SourceError::InvalidSpec {
            message: format!(
                "only http and https URLs can be downloaded, not {}:",
                parsed.scheme()
            ),
        });
    }
    if parsed.host_str().is_none() {
        return Err(SourceError::InvalidSpec {
            message: "the URL has no host".to_owned(),
        });
    }
    Ok(parsed)
}

/// `host[:port]` of a URL (the port only when it is not the scheme's
/// default).
fn host_label(url: &Url) -> String {
    let host = url.host_str().unwrap_or("?");
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

/// How errors and logs name a URL: host and path, never the query, the
/// fragment or user information.
fn location(url: &Url) -> String {
    format!("{}{}", host_label(url), url.path())
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// An error and its causes on one line.
fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(inner) = source {
        let line = inner.to_string();
        if !text.contains(&line) {
            text.push_str(": ");
            text.push_str(&line);
        }
        source = inner.source();
    }
    text
}

/// A failure below HTTP (connect, TLS, reset). reqwest's own message names
/// the full URL, so it is dropped (`without_url`) and the host and path
/// written instead.
fn transport_error(url: &Url, error: reqwest::Error) -> SourceError {
    let what = if error.is_connect() {
        "cannot connect to"
    } else if error.is_timeout() {
        "timed out talking to"
    } else {
        "the request failed for"
    };
    SourceError::Network {
        message: format!(
            "{what} {}: {}",
            location(url),
            error_chain(&error.without_url())
        ),
    }
}

fn stalled(url: &Url, stall: Duration) -> SourceError {
    SourceError::Network {
        message: format!(
            "{} sent nothing for {} ms (stall timeout)",
            location(url),
            stall.as_millis()
        ),
    }
}

fn too_large(url: &Url, max: u64) -> SourceError {
    SourceError::Network {
        message: format!("the answer from {} exceeds {max} bytes", location(url)),
    }
}

fn io_at(path: &Path) -> impl FnOnce(io::Error) -> SourceError + '_ {
    move |source| SourceError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
}

/// When to retry, from `Retry-After` (seconds or an HTTP date), else from
/// GitHub's `x-ratelimit-reset` (a Unix time).
fn retry_after(headers: &HeaderMap) -> Option<u64> {
    if let Some(value) = header_text(headers, RETRY_AFTER.as_str()) {
        if let Ok(seconds) = value.parse::<u64>() {
            return Some(seconds);
        }
        if let Ok(date) = chrono::DateTime::parse_from_rfc2822(value) {
            let wait = date.timestamp() - chrono::Utc::now().timestamp();
            return Some(u64::try_from(wait).unwrap_or(0));
        }
    }
    let reset = header_text(headers, "x-ratelimit-reset")?
        .parse::<u64>()
        .ok()?;
    Some(reset.saturating_sub(unix_now()))
}

/// The error for a non-2xx answer from `url` (see the module docs).
fn status_error(url: &Url, response: &reqwest::Response) -> Option<SourceError> {
    let status = response.status();
    if status.is_success() {
        return None;
    }
    let headers = response.headers();
    let code = status.as_u16();
    let message = format!("HTTP {code} from {}", location(url));
    let rate_limit_spent = header_text(headers, "x-ratelimit-remaining") == Some("0");
    Some(match code {
        404 => SourceError::NotFound { message },
        429 => SourceError::RateLimited {
            retry_after_secs: retry_after(headers),
            message,
        },
        403 if rate_limit_spent => SourceError::RateLimited {
            retry_after_secs: retry_after(headers),
            message,
        },
        401 | 403 => SourceError::AuthRequired {
            host: host_label(url),
            hint: None,
        },
        _ => SourceError::Network { message },
    })
}

/// `future`, failing (`None`) when it takes longer than `limit`.
async fn within<F: Future>(limit: Option<Duration>, future: F) -> Option<F::Output> {
    match limit {
        Some(limit) => tokio::time::timeout(limit, future).await.ok(),
        None => Some(future.await),
    }
}

/// Sends a GET to `url`, following redirects (see the module docs), and
/// returns the first non-redirect answer with the URL that gave it. `wait`
/// bounds each answer's arrival (the stall timeout of a download).
async fn open(
    client: &reqwest::Client,
    url: &Url,
    bearer: Option<&SecretValue>,
    accept: Option<&str>,
    wait: Option<Duration>,
    cancel: &CancellationToken,
) -> Result<(reqwest::Response, Url), SourceError> {
    let mut current = url.clone();
    for _ in 0..=MAX_REDIRECTS {
        let mut builder = client.get(current.clone());
        if let Some(accept) = accept {
            builder = builder.header(ACCEPT, accept);
        }
        if let Some(bearer) = bearer {
            if same_origin(url, &current) {
                builder = builder.bearer_auth(bearer.expose());
            }
        }
        let answer = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(SourceError::Cancelled),
            answer = within(wait, builder.send()) => answer,
        };
        let response = match answer {
            Some(Ok(response)) => response,
            Some(Err(error)) => return Err(transport_error(&current, error)),
            None => return Err(stalled(&current, wait.unwrap_or_default())),
        };
        let status = response.status().as_u16();
        if !matches!(status, 301 | 302 | 303 | 307 | 308) {
            return Ok((response, current));
        }
        let next = response
            .headers()
            .get(LOCATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|target| current.join(target).ok())
            .filter(|next| matches!(next.scheme(), "http" | "https"));
        let Some(next) = next else {
            return Err(SourceError::Network {
                message: format!(
                    "HTTP {status} from {} without a usable Location",
                    location(&current)
                ),
            });
        };
        tracing::debug!(
            target: "codeg_lib::extensions::sources",
            from = %location(&current),
            to = %location(&next),
            "following a redirect"
        );
        current = next;
    }
    Err(SourceError::Network {
        message: format!("more than {MAX_REDIRECTS} redirects from {}", location(url)),
    })
}

// ---------------------------------------------------------------------------
// Downloads
// ---------------------------------------------------------------------------

/// Where the body goes while it arrives: `<dest>.part`, renamed to `dest`
/// once complete.
fn partial_path(dest: &Path) -> Result<PathBuf, SourceError> {
    let name = dest.file_name().ok_or_else(|| SourceError::InvalidSpec {
        message: format!("{} is not a file path", dest.display()),
    })?;
    let mut partial = name.to_os_string();
    partial.push(".part");
    Ok(dest.with_file_name(partial))
}

/// Downloads `request.url` into `request.dest` (see the module docs).
pub async fn download(
    request: FetchRequest<'_>,
    cancel: &CancellationToken,
) -> Result<Downloaded, SourceError> {
    let url = parse_url(request.url)?;
    if cancel.is_cancelled() {
        return Err(SourceError::Cancelled);
    }
    let dest = request.dest;
    let partial = partial_path(dest)?;
    let mut file = tokio::fs::File::create(&partial)
        .await
        .map_err(io_at(&partial))?;
    // The total timeout covers the request, the body and getting it onto
    // the disk; the rename after it is checked against the same deadline.
    let deadline = request
        .total_timeout
        .map(|limit| tokio::time::Instant::now() + limit);
    let took_too_long = || SourceError::Network {
        message: format!(
            "downloading {} took longer than {} s",
            location(&url),
            request.total_timeout.unwrap_or_default().as_secs()
        ),
    };
    let received = within(request.total_timeout, async {
        let downloaded = receive(&request, &url, &mut file, cancel).await?;
        persist(&mut file, &partial).await?;
        Ok::<Downloaded, SourceError>(downloaded)
    })
    .await
    .unwrap_or_else(|| Err(took_too_long()));
    let outcome = match received {
        Ok(downloaded) => {
            // Closed before the rename (Windows renames open files poorly).
            drop(file);
            // The rename is awaited to the end, so nothing is in flight when
            // a late cancel or the deadline removes the file below.
            match tokio::fs::rename(&partial, dest).await {
                Err(error) => Err(io_at(dest)(error)),
                // A cancel that came while the file was synced or renamed
                // still wins, and so does the deadline.
                Ok(()) if cancel.is_cancelled() => Err(SourceError::Cancelled),
                Ok(()) if deadline.is_some_and(|end| tokio::time::Instant::now() >= end) => {
                    Err(took_too_long())
                }
                Ok(()) => Ok(downloaded),
            }
        }
        Err(error) => {
            // A write the timeout cut off may still be in flight: wait for it
            // before the file goes, so nothing lands after the removal.
            let _ = file.flush().await;
            drop(file);
            Err(error)
        }
    };
    match outcome {
        Ok(downloaded) => {
            tracing::debug!(
                target: "codeg_lib::extensions::sources",
                from = %location(&url),
                bytes = downloaded.bytes,
                dest = %dest.display(),
                "downloaded"
            );
            Ok(downloaded)
        }
        Err(error) => {
            remove_quietly(&partial).await;
            remove_quietly(dest).await;
            Err(error)
        }
    }
}

/// The request, the status check and the body, written to `file` while the
/// digests are computed.
async fn receive(
    request: &FetchRequest<'_>,
    url: &Url,
    file: &mut tokio::fs::File,
    cancel: &CancellationToken,
) -> Result<Downloaded, SourceError> {
    let client = http_client()?;
    let stall = request.stall_timeout;
    let (mut response, final_url) = open(
        &client,
        url,
        request.bearer,
        request.accept,
        Some(stall),
        cancel,
    )
    .await?;
    if let Some(error) = status_error(&final_url, &response) {
        return Err(error);
    }
    if let (Some(max), Some(length)) = (request.max_bytes, response.content_length()) {
        if length > max {
            return Err(too_large(&final_url, max));
        }
    }
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let mut sha256 = Sha256::new();
    let mut sha512 = Sha512::new();
    let mut bytes: u64 = 0;
    loop {
        let next = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(SourceError::Cancelled),
            next = tokio::time::timeout(stall, response.chunk()) => next,
        };
        let chunk = match next {
            Err(_) => return Err(stalled(&final_url, stall)),
            Ok(Err(error)) => return Err(transport_error(&final_url, error)),
            Ok(Ok(None)) => break,
            Ok(Ok(Some(chunk))) => chunk,
        };
        bytes += chunk.len() as u64;
        if let Some(max) = request.max_bytes {
            if bytes > max {
                return Err(too_large(&final_url, max));
            }
        }
        sha256.update(&chunk);
        sha512.update(&chunk);
        file.write_all(&chunk).await.map_err(io_at(request.dest))?;
    }
    Ok(Downloaded {
        path: request.dest.to_path_buf(),
        bytes,
        sha256: to_hex(&sha256.finalize()),
        sha512_base64: STANDARD.encode(sha512.finalize()),
        final_url: final_url.to_string(),
        content_type,
    })
}

/// Flushes the partial file and syncs it to the disk.
async fn persist(file: &mut tokio::fs::File, partial: &Path) -> Result<(), SourceError> {
    file.flush().await.map_err(io_at(partial))?;
    file.sync_all().await.map_err(io_at(partial))
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    let digit = |byte: u8| {
        char::from(byte)
            .to_digit(16)
            .and_then(|d| u8::try_from(d).ok())
    };
    text.as_bytes()
        .chunks(2)
        .map(|pair| match pair {
            [high, low] => Some((digit(*high)? << 4) | digit(*low)?),
            _ => None,
        })
        .collect()
}

/// Removes a file or a directory tree; a missing one is fine, any other
/// failure is logged (the caller deletes the staging directory anyway).
pub(super) async fn remove_quietly(path: &Path) {
    let removed = match tokio::fs::symlink_metadata(path).await {
        Ok(meta) if meta.is_dir() => tokio::fs::remove_dir_all(path).await,
        Ok(_) => tokio::fs::remove_file(path).await,
        Err(error) => Err(error),
    };
    if let Err(error) = removed {
        if error.kind() != io::ErrorKind::NotFound {
            tracing::warn!(
                target: "codeg_lib::extensions::sources",
                path = %path.display(),
                %error,
                "cannot remove a partial download"
            );
        }
    }
}

/// Runs blocking unpack or copy work (and `StagedPackage::inspect`) off the
/// async threads. An unpack stopped by the cancel token is
/// [`SourceError::Cancelled`]; a task that panicked is an I/O error on
/// `path`.
pub(super) async fn run_blocking<T, F>(path: &Path, work: F) -> Result<T, SourceError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, SourceError> + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(Err(SourceError::Unpack(UnpackError::Cancelled))) => Err(SourceError::Cancelled),
        Ok(result) => result,
        Err(error) => Err(SourceError::Io {
            path: path.to_path_buf(),
            source: io::Error::other(format!("the unpacking task failed: {error}")),
        }),
    }
}

// ---------------------------------------------------------------------------
// JSON
// ---------------------------------------------------------------------------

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
    get_json_accepting(url, bearer, "application/json", timeout, cap, cancel).await
}

/// [`get_json`] with another `Accept` header (npm's abbreviated packument).
pub async fn get_json_accepting(
    url: &str,
    bearer: Option<&SecretValue>,
    accept: &str,
    timeout: Duration,
    cap: u64,
    cancel: &CancellationToken,
) -> Result<Value, SourceError> {
    let parsed = parse_url(url)?;
    if cancel.is_cancelled() {
        return Err(SourceError::Cancelled);
    }
    match tokio::time::timeout(timeout, read_json(&parsed, bearer, accept, cap, cancel)).await {
        Ok(result) => result,
        Err(_) => Err(SourceError::Network {
            message: format!(
                "{} did not answer within {} s",
                location(&parsed),
                timeout.as_secs()
            ),
        }),
    }
}

async fn read_json(
    url: &Url,
    bearer: Option<&SecretValue>,
    accept: &str,
    cap: u64,
    cancel: &CancellationToken,
) -> Result<Value, SourceError> {
    let client = http_client()?;
    let (mut response, final_url) = open(&client, url, bearer, Some(accept), None, cancel).await?;
    if let Some(error) = status_error(&final_url, &response) {
        return Err(error);
    }
    if response.content_length().is_some_and(|length| length > cap) {
        return Err(too_large(&final_url, cap));
    }
    let mut body: Vec<u8> = Vec::new();
    loop {
        let next = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(SourceError::Cancelled),
            next = response.chunk() => next,
        };
        let chunk = match next {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(error) => return Err(transport_error(&final_url, error)),
        };
        if body.len() as u64 + chunk.len() as u64 > cap {
            return Err(too_large(&final_url, cap));
        }
        body.extend_from_slice(&chunk);
    }
    // Parsed off the async threads: a packument can be tens of megabytes,
    // long enough to stall every other task on the worker.
    let location = location(&final_url);
    match tokio::task::spawn_blocking(move || serde_json::from_slice::<Value>(&body)).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(SourceError::Network {
            message: format!("{location} did not answer with JSON: {error}"),
        }),
        Err(error) => Err(SourceError::Network {
            message: format!("reading the answer of {location} failed: {error}"),
        }),
    }
}

// ---------------------------------------------------------------------------
// Checksums
// ---------------------------------------------------------------------------

/// The SRI hash functions this module knows, weakest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SriAlgorithm {
    Sha1,
    Sha256,
    Sha512,
}

impl SriAlgorithm {
    fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "sha1" => Some(SriAlgorithm::Sha1),
            "sha256" => Some(SriAlgorithm::Sha256),
            "sha512" => Some(SriAlgorithm::Sha512),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            SriAlgorithm::Sha1 => "sha1",
            SriAlgorithm::Sha256 => "sha256",
            SriAlgorithm::Sha512 => "sha512",
        }
    }
}

/// Checks an SRI string (`sha512-…`, also `sha256-…`/`sha1-…`, several
/// space-separated: the strongest known one must match) against a
/// download. Errors with `SourceError::Integrity`.
///
/// Only SHA-512 and SHA-256 are computed: an SRI whose strongest known
/// algorithm is SHA-1 (an old npm package with only `shasum`), or that
/// names no known algorithm at all, is an `Integrity` error with
/// `actual: "unsupported algorithm"`, never accepted unchecked.
pub fn check_sri(integrity: &str, downloaded: &Downloaded) -> Result<(), SourceError> {
    let fail = |actual: String| SourceError::Integrity {
        expected: integrity.to_owned(),
        actual,
    };
    let candidates: Vec<(SriAlgorithm, &str)> = integrity
        .split_ascii_whitespace()
        .filter_map(|token| {
            let (name, rest) = token.split_once('-')?;
            // SRI allows options after `?`; they do not change the digest.
            let digest = rest.split_once('?').map_or(rest, |(digest, _)| digest);
            Some((SriAlgorithm::parse(name)?, digest))
        })
        .collect();
    let Some(strongest) = candidates.iter().map(|(algorithm, _)| *algorithm).max() else {
        return Err(fail("unsupported algorithm".to_owned()));
    };
    let actual = match strongest {
        SriAlgorithm::Sha512 => STANDARD.decode(&downloaded.sha512_base64).ok(),
        SriAlgorithm::Sha256 => from_hex(&downloaded.sha256),
        SriAlgorithm::Sha1 => return Err(fail("unsupported algorithm".to_owned())),
    };
    let Some(actual) = actual else {
        return Err(fail(format!("an unreadable {} digest", strongest.name())));
    };
    let matched = candidates
        .iter()
        .filter(|(algorithm, _)| *algorithm == strongest)
        .any(|(_, digest)| STANDARD.decode(digest).is_ok_and(|bytes| bytes == actual));
    if matched {
        Ok(())
    } else {
        Err(fail(format!(
            "{}-{}",
            strongest.name(),
            STANDARD.encode(&actual)
        )))
    }
}

/// Checks a download's SHA-256 against an expected lowercase or uppercase
/// hex digest. Errors with `SourceError::Integrity`.
pub fn check_sha256(expected: &str, downloaded: &Downloaded) -> Result<(), SourceError> {
    if expected.trim().eq_ignore_ascii_case(&downloaded.sha256) {
        Ok(())
    } else {
        Err(SourceError::Integrity {
            expected: expected.to_owned(),
            actual: downloaded.sha256.clone(),
        })
    }
}

/// A local HTTP server for the sources' tests (`127.0.0.1:0`): answers each
/// request with a script and records what it was sent.
#[cfg(test)]
pub(crate) mod test_server {
    use std::future::Future;
    use std::sync::{Arc, Mutex};

    use axum::body::{Body, Bytes};
    use axum::extract::Request;
    use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
    use axum::response::Response;
    use futures::StreamExt;
    use tokio_util::sync::CancellationToken;

    /// One request, as the server received it.
    #[derive(Debug, Clone)]
    pub struct Seen {
        /// Path and query.
        pub target: String,
        /// Its headers.
        pub headers: HeaderMap,
    }

    impl Seen {
        /// A header's value.
        pub fn header(&self, name: &str) -> Option<&str> {
            self.headers.get(name).and_then(|value| value.to_str().ok())
        }

        /// The path, without the query.
        pub fn path(&self) -> &str {
            self.target
                .split_once('?')
                .map_or(self.target.as_str(), |(path, _)| path)
        }
    }

    /// A running server; stops when dropped.
    pub struct TestServer {
        /// `http://127.0.0.1:<port>`.
        pub origin: String,
        seen: Arc<Mutex<Vec<Seen>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl TestServer {
        /// Starts a server answering every request with `answer`.
        pub async fn start(answer: impl Fn(&Seen) -> Response + Send + Sync + 'static) -> Self {
            let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
            let answer = Arc::new(answer);
            let app = axum::Router::new().fallback({
                let seen = seen.clone();
                move |request: Request| {
                    let seen = seen.clone();
                    let answer = answer.clone();
                    async move {
                        let this = Seen {
                            target: request
                                .uri()
                                .path_and_query()
                                .map(|target| target.as_str().to_owned())
                                .unwrap_or_default(),
                            headers: request.headers().clone(),
                        };
                        seen.lock().unwrap().push(this.clone());
                        answer(&this)
                    }
                }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind 127.0.0.1:0");
            let origin = format!("http://{}", listener.local_addr().expect("local address"));
            let task = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            Self { origin, seen, task }
        }

        /// A server answering every request with `bytes`.
        pub async fn serving(bytes: Vec<u8>) -> Self {
            Self::start(move |_| bytes_reply(bytes.clone())).await
        }

        /// `<origin><path>`.
        pub fn url(&self, path: &str) -> String {
            format!("{}{path}", self.origin)
        }

        /// Every request so far, in order.
        pub fn seen(&self) -> Vec<Seen> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    /// `200` with `bytes`.
    pub fn bytes_reply(bytes: Vec<u8>) -> Response {
        Response::new(Body::from(bytes))
    }

    /// `status` with `headers` and an empty body.
    pub fn status_reply(status: u16, headers: &[(&str, String)]) -> Response {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::from_u16(status).expect("status code");
        for (name, value) in headers {
            response.headers_mut().insert(
                HeaderName::from_bytes(name.as_bytes()).expect("header name"),
                HeaderValue::from_str(value).expect("header value"),
            );
        }
        response
    }

    /// `302` to `location`.
    pub fn redirect_reply(location: &str) -> Response {
        status_reply(302, &[("location", location.to_owned())])
    }

    /// `200` sending `first`, then nothing more, ever. Cancels `on_stall`
    /// (when given) once the first part has been handed to the connection.
    pub fn stalling_reply(first: Vec<u8>, on_stall: Option<CancellationToken>) -> Response {
        let head = futures::stream::iter([Ok::<Bytes, std::io::Error>(Bytes::from(first))]);
        let tail = futures::stream::once(async move {
            if let Some(token) = on_stall {
                token.cancel();
            }
            futures::future::pending::<Result<Bytes, std::io::Error>>().await
        });
        Response::new(Body::from_stream(head.chain(tail)))
    }

    /// Runs `work` with loopback exempt from any proxy the environment sets
    /// (a developer machine may export `HTTP_PROXY`; reqwest does not bypass
    /// loopback by itself).
    pub async fn on_loopback<F: Future>(work: F) -> F::Output {
        let loopback = Some("127.0.0.1,localhost,::1");
        temp_env::async_with_vars([("NO_PROXY", loopback), ("no_proxy", loopback)], work).await
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::sync::atomic::Ordering;

    use super::test_server::{
        bytes_reply, on_loopback, redirect_reply, stalling_reply, status_reply, Seen, TestServer,
    };
    use super::*;

    fn request<'a>(url: &'a str, dest: &'a Path) -> FetchRequest<'a> {
        FetchRequest {
            url,
            bearer: None,
            accept: None,
            dest,
            max_bytes: None,
            stall_timeout: STALL_TIMEOUT,
            total_timeout: None,
        }
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        to_hex(&Sha256::digest(bytes))
    }

    fn sha512_base64(bytes: &[u8]) -> String {
        STANDARD.encode(Sha512::digest(bytes))
    }

    fn downloaded_of(bytes: &[u8]) -> Downloaded {
        Downloaded {
            path: PathBuf::from("download"),
            bytes: bytes.len() as u64,
            sha256: sha256_hex(bytes),
            sha512_base64: sha512_base64(bytes),
            final_url: "http://127.0.0.1/download".to_owned(),
            content_type: None,
        }
    }

    fn entries(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .expect("read dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    fn closed_port() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.local_addr().expect("address").port()
    }

    #[tokio::test]
    async fn fetch_streams_to_disk_and_hashes() {
        on_loopback(async {
            let body: Vec<u8> = (0..5 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
            let server = TestServer::start({
                let body = body.clone();
                move |_: &Seen| {
                    let mut reply = bytes_reply(body.clone());
                    reply.headers_mut().insert(
                        "content-type",
                        axum::http::HeaderValue::from_static("application/octet-stream"),
                    );
                    reply
                }
            })
            .await;
            let dir = tempfile::tempdir().expect("tempdir");
            let dest = dir.path().join("download.bin");
            let url = server.url("/files/big.bin");
            let done = download(request(&url, &dest), &CancellationToken::new())
                .await
                .expect("download");
            assert_eq!(std::fs::read(&dest).expect("read"), body);
            assert_eq!(done.path, dest);
            assert_eq!(done.bytes, body.len() as u64);
            assert_eq!(done.sha256, sha256_hex(&body));
            assert_eq!(done.sha512_base64, sha512_base64(&body));
            assert_eq!(done.final_url, url);
            assert_eq!(
                done.content_type.as_deref(),
                Some("application/octet-stream")
            );
            // No partial file is left beside it.
            assert_eq!(entries(dir.path()), vec!["download.bin".to_owned()]);
        })
        .await;
    }

    #[tokio::test]
    async fn fetch_does_not_decompress_gzip_labelled_archives() {
        on_loopback(async {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            encoder
                .write_all(&b"not really a tar, but compressed\n".repeat(64))
                .expect("compress");
            let gzipped = encoder.finish().expect("finish");
            let server = TestServer::start({
                let gzipped = gzipped.clone();
                move |_: &Seen| {
                    let mut reply = bytes_reply(gzipped.clone());
                    let headers = reply.headers_mut();
                    headers.insert(
                        "content-encoding",
                        axum::http::HeaderValue::from_static("gzip"),
                    );
                    headers.insert(
                        "content-type",
                        axum::http::HeaderValue::from_static("application/gzip"),
                    );
                    reply
                }
            })
            .await;
            let dir = tempfile::tempdir().expect("tempdir");
            let dest = dir.path().join("pkg.tgz");
            let url = server.url("/pkg.tgz");
            let done = download(request(&url, &dest), &CancellationToken::new())
                .await
                .expect("download");
            assert_eq!(std::fs::read(&dest).expect("read"), gzipped);
            assert_eq!(done.sha256, sha256_hex(&gzipped));
            assert_eq!(done.bytes, gzipped.len() as u64);
            // Nothing asked the server to compress either.
            assert!(server.seen()[0].header("accept-encoding").is_none());
        })
        .await;
    }

    #[tokio::test]
    async fn fetch_cancel_removes_the_partial_file() {
        on_loopback(async {
            let cancel = CancellationToken::new();
            let server = TestServer::start({
                let cancel = cancel.clone();
                move |_: &Seen| stalling_reply(vec![7u8; 64 * 1024], Some(cancel.clone()))
            })
            .await;
            let dir = tempfile::tempdir().expect("tempdir");
            let dest = dir.path().join("download.zip");
            let url = server.url("/x.zip");
            let outcome = download(request(&url, &dest), &cancel).await;
            assert!(
                matches!(outcome, Err(SourceError::Cancelled)),
                "{outcome:?}"
            );
            assert!(!dest.exists());
            assert!(entries(dir.path()).is_empty(), "{:?}", entries(dir.path()));
        })
        .await;
    }

    #[tokio::test]
    async fn fetch_stall_timeout_fails_the_download() {
        // Real time with a short stall timeout: paused time would let tokio
        // advance the clock while the I/O is idle and trip other timers.
        on_loopback(async {
            let server = TestServer::start(|_| stalling_reply(vec![1u8; 1024], None)).await;
            let dir = tempfile::tempdir().expect("tempdir");
            let dest = dir.path().join("download.tgz");
            let url = server.url("/slow.tgz");
            let mut slow = request(&url, &dest);
            slow.stall_timeout = Duration::from_millis(200);
            let outcome = download(slow, &CancellationToken::new()).await;
            match outcome {
                Err(SourceError::Network { message }) => {
                    assert!(message.contains("stall timeout"), "{message}");
                }
                other => panic!("expected a stall, got {other:?}"),
            }
            assert!(!dest.exists());
            assert!(entries(dir.path()).is_empty());
        })
        .await;
    }

    #[tokio::test]
    async fn fetch_rate_limit_is_reported_with_retry_after() {
        on_loopback(async {
            let server =
                TestServer::start(|_| status_reply(429, &[("retry-after", "30".to_owned())])).await;
            let dir = tempfile::tempdir().expect("tempdir");
            let dest = dir.path().join("download");
            let url = server.url("/limited");
            let outcome = download(request(&url, &dest), &CancellationToken::new()).await;
            assert!(
                matches!(
                    outcome,
                    Err(SourceError::RateLimited {
                        retry_after_secs: Some(30),
                        ..
                    })
                ),
                "{outcome:?}"
            );
            assert!(!dest.exists());
            let json = get_json(
                &url,
                None,
                METADATA_TIMEOUT,
                METADATA_CAP,
                &CancellationToken::new(),
            )
            .await;
            assert!(
                matches!(
                    json,
                    Err(SourceError::RateLimited {
                        retry_after_secs: Some(30),
                        ..
                    })
                ),
                "{json:?}"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn fetch_github_rate_limit_403_reads_the_reset_header() {
        on_loopback(async {
            let reset = unix_now() + 120;
            let server = TestServer::start(move |_| {
                status_reply(
                    403,
                    &[
                        ("x-ratelimit-remaining", "0".to_owned()),
                        ("x-ratelimit-reset", reset.to_string()),
                    ],
                )
            })
            .await;
            let url = server.url("/repos/acme/exts");
            let outcome = get_json(
                &url,
                None,
                METADATA_TIMEOUT,
                METADATA_CAP,
                &CancellationToken::new(),
            )
            .await;
            match outcome {
                Err(SourceError::RateLimited {
                    retry_after_secs: Some(seconds),
                    ..
                }) => assert!((110..=120).contains(&seconds), "{seconds}"),
                other => panic!("expected a rate limit, got {other:?}"),
            }
            // A 403 with requests left is an account problem.
            let forbidden = TestServer::start(|_| {
                status_reply(403, &[("x-ratelimit-remaining", "12".to_owned())])
            })
            .await;
            let outcome = get_json(
                &forbidden.url("/repos/acme/private"),
                None,
                METADATA_TIMEOUT,
                METADATA_CAP,
                &CancellationToken::new(),
            )
            .await;
            assert!(
                matches!(outcome, Err(SourceError::AuthRequired { .. })),
                "{outcome:?}"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn fetch_bearer_is_not_sent_across_origins() {
        on_loopback(async {
            let other = TestServer::serving(b"package bytes".to_vec()).await;
            let elsewhere = other.url("/signed/file");
            let first = TestServer::start(move |seen| match seen.path() {
                "/start" => redirect_reply("/moved"),
                _ => redirect_reply(&elsewhere),
            })
            .await;
            let token = SecretValue::new("tok-123");
            let dir = tempfile::tempdir().expect("tempdir");
            let dest = dir.path().join("download");
            let url = first.url("/start");
            let mut with_token = request(&url, &dest);
            with_token.bearer = Some(&token);
            let done = download(with_token, &CancellationToken::new())
                .await
                .expect("download");
            assert_eq!(std::fs::read(&dest).expect("read"), b"package bytes");
            assert!(done.final_url.starts_with(&other.origin));
            let first_seen = first.seen();
            assert_eq!(first_seen.len(), 2);
            for seen in &first_seen {
                assert_eq!(seen.header("authorization"), Some("Bearer tok-123"));
            }
            let other_seen = other.seen();
            assert_eq!(other_seen.len(), 1);
            assert!(other_seen[0].header("authorization").is_none());
        })
        .await;
    }

    #[tokio::test]
    async fn fetch_errors_never_carry_the_query_or_token() {
        on_loopback(async {
            let failing = TestServer::start(|_| status_reply(500, &[])).await;
            let signed = failing.url("/signed/file?token=SECRET-QUERY&sig=abc");
            let refused = format!("http://127.0.0.1:{}/gone?token=SECRET-QUERY", closed_port());
            let token = SecretValue::new("tok-SECRET-BEARER");
            for target in [signed, refused] {
                let first = TestServer::start(move |_| redirect_reply(&target)).await;
                let dir = tempfile::tempdir().expect("tempdir");
                let dest = dir.path().join("download");
                let url = first.url("/start");
                let mut with_token = request(&url, &dest);
                with_token.bearer = Some(&token);
                let error = download(with_token, &CancellationToken::new())
                    .await
                    .expect_err("the download fails");
                assert!(matches!(error, SourceError::Network { .. }), "{error:?}");
                let text = format!("{error} {error:?}");
                assert!(!text.contains("SECRET-QUERY"), "{text}");
                assert!(!text.contains("sig=abc"), "{text}");
                assert!(!text.contains("SECRET-BEARER"), "{text}");
            }
        })
        .await;
    }

    #[tokio::test]
    async fn fetch_get_json_cap_is_enforced() {
        on_loopback(async {
            let answer = serde_json::json!({ "name": "x".repeat(2000) }).to_string();
            let server = TestServer::start(move |_| bytes_reply(answer.clone().into_bytes())).await;
            let url = server.url("/index.json");
            let small =
                get_json(&url, None, METADATA_TIMEOUT, 100, &CancellationToken::new()).await;
            assert!(
                matches!(small, Err(SourceError::Network { .. })),
                "{small:?}"
            );
            let value = get_json(
                &url,
                None,
                METADATA_TIMEOUT,
                METADATA_CAP,
                &CancellationToken::new(),
            )
            .await
            .expect("within the cap");
            assert_eq!(value["name"].as_str().map(str::len), Some(2000));
            assert_eq!(server.seen()[0].header("accept"), Some("application/json"));
            let missing = TestServer::start(|_| status_reply(404, &[])).await;
            let outcome = get_json(
                &missing.url("/nothing.json"),
                None,
                METADATA_TIMEOUT,
                METADATA_CAP,
                &CancellationToken::new(),
            )
            .await;
            assert!(
                matches!(outcome, Err(SourceError::NotFound { .. })),
                "{outcome:?}"
            );
        })
        .await;
    }

    #[test]
    fn fetch_sri_and_sha256_checks() {
        let bytes = b"the package's own bytes";
        let other = b"something else";
        let done = downloaded_of(bytes);
        let sha512 = sha512_base64(bytes);
        let sha256 = STANDARD.encode(Sha256::digest(bytes));

        assert!(check_sri(&format!("sha512-{sha512}"), &done).is_ok());
        assert!(check_sri(&format!("sha256-{sha256}"), &done).is_ok());
        // Several: the strongest decides, weaker ones are ignored.
        assert!(check_sri(&format!("sha1-AAAA sha512-{sha512}"), &done).is_ok());
        assert!(check_sri(
            &format!("sha256-{sha256} sha512-{}", sha512_base64(other)),
            &done
        )
        .is_err());
        assert!(matches!(
            check_sri(&format!("sha512-{}", sha512_base64(other)), &done),
            Err(SourceError::Integrity { .. })
        ));
        // SHA-1 alone, or nothing known: refused, not waved through.
        match check_sri("sha1-2jmj7l5rSw0yVb/vlWAYkK/YBwk=", &done) {
            Err(SourceError::Integrity { actual, .. }) => {
                assert_eq!(actual, "unsupported algorithm")
            }
            other => panic!("expected Integrity, got {other:?}"),
        }
        assert!(matches!(
            check_sri("md5-abc", &done),
            Err(SourceError::Integrity { .. })
        ));
        assert!(matches!(
            check_sri("", &done),
            Err(SourceError::Integrity { .. })
        ));

        assert!(check_sha256(&done.sha256, &done).is_ok());
        assert!(check_sha256(&done.sha256.to_ascii_uppercase(), &done).is_ok());
        assert!(matches!(
            check_sha256(&sha256_hex(other), &done),
            Err(SourceError::Integrity { .. })
        ));
    }

    #[test]
    fn fetch_client_is_rebuilt_when_the_proxy_changes() {
        // A cache of its own: the shared one is used by tests running in
        // parallel, so its count says nothing here.
        let cache = ClientCache::new();
        let builds = || cache.builds.load(Ordering::SeqCst);
        temp_env::with_var("HTTPS_PROXY", Some("http://127.0.0.1:9"), || {
            cache.client(proxy_fingerprint()).expect("client");
            assert_eq!(builds(), 1);
            cache.client(proxy_fingerprint()).expect("cached client");
            assert_eq!(builds(), 1);
        });
        temp_env::with_var("HTTPS_PROXY", Some("http://127.0.0.1:10"), || {
            cache.client(proxy_fingerprint()).expect("rebuilt client");
            assert_eq!(builds(), 2);
            cache.client(proxy_fingerprint()).expect("cached client");
            assert_eq!(builds(), 2);
            // The shared cache follows the same rule.
            http_client().expect("shared client");
        });
    }
}
