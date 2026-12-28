//! The network seam: every read of a vendor's release data and every
//! download goes through [`Fetch`].

use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::header::{
    HeaderValue, ACCEPT_ENCODING, CONTENT_RANGE, ETAG, IF_RANGE, RANGE, RETRY_AFTER,
};
use reqwest::StatusCode;

/// The most a release document (JSON, manifest, checksum list) may weigh.
pub(crate) const DOCUMENT_LIMIT: u64 = 4 * 1024 * 1024;

/// GitHub's API refuses a request without one.
const USER_AGENT: &str = "codeg";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a transfer may stall. A download has no overall limit: the CLIs
/// weigh hundreds of megabytes, which a slow line takes many minutes for.
const READ_TIMEOUT: Duration = Duration::from_secs(120);
/// The whole request of a release document.
const DOCUMENT_TIMEOUT: Duration = Duration::from_secs(30);
/// How long to wait before each further try of a request that failed for a
/// reason that may pass.
const RETRY_WAITS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(9),
];
/// The longest `Retry-After` that is honoured.
const RETRY_AFTER_LIMIT: Duration = Duration::from_secs(60);
/// The tries are counted anew once a download got this far past the furthest
/// point it ever reached: a slow line that moves on finishes, one that always
/// breaks at the same place doesn't start over for ever.
const REAL_PROGRESS: u64 = 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("{url} answered HTTP {status}")]
    Status { url: String, status: u16 },
    #[error("cannot reach {url}: {message}")]
    Network { url: String, message: String },
    #[error("the certificate of {url} was refused: {message}")]
    Certificate { url: String, message: String },
    /// The server ended the file early and called it complete.
    #[error("{url} sent {done} of {total} bytes")]
    Short { url: String, done: u64, total: u64 },
    #[error("{url} is larger than {limit} bytes")]
    TooLarge { url: String, limit: u64 },
    #[error("cannot write {}: {source}", .path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

impl FetchError {
    /// Whether the same request may work a moment later. Anything else needs
    /// another address, or (a file that can't be written) the user.
    pub(crate) fn may_pass(&self) -> bool {
        match self {
            FetchError::Network { .. } | FetchError::Short { .. } => true,
            FetchError::Status { status, .. } => {
                matches!(status, 408 | 425 | 429 | 500 | 502 | 503 | 504)
            }
            FetchError::Certificate { .. }
            | FetchError::TooLarge { .. }
            | FetchError::Io { .. } => false,
        }
    }
}

/// Where a running download is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transfer {
    pub done: u64,
    /// `None` when neither the release nor the server says.
    pub total: Option<u64>,
    /// The connection was lost: the next try is about to start.
    pub retrying: bool,
}

/// A finished download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Downloaded {
    pub size: u64,
    /// The file was put together from more than one answer.
    pub resumed: bool,
}

/// Reads from the network. [`HttpFetch`] in production; tests serve fixture
/// bytes.
#[async_trait]
pub trait Fetch: Send + Sync {
    /// A small document of at most `limit` bytes.
    async fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>, FetchError>;

    /// Downloads `url` into `dest` (created or truncated), calling `progress`
    /// as bytes arrive. `size` is what the release says the file weighs: one
    /// that ends earlier isn't finished. Dropping the call leaves the part
    /// written so far.
    async fn download(
        &self,
        url: &str,
        dest: &Path,
        size: Option<u64>,
        progress: &(dyn Fn(Transfer) + Send + Sync),
    ) -> Result<Downloaded, FetchError>;

    /// How long to wait before each further try of a request that failed for
    /// a reason that may pass ([`FetchError::may_pass`]).
    fn retry_waits(&self) -> &[Duration] {
        &RETRY_WAITS
    }
}

/// The client of every download: it gives up on a server that doesn't take
/// the connection or stops sending. The proxy variables Codeg exports apply:
/// a client reads them once, when it is built, so each request builds its own
/// and a proxy set in the settings counts for the next one.
pub(crate) fn client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .build()
}

/// [`Fetch`] over HTTPS. A download that breaks off is tried again after 1, 3
/// and 9 s, from where it stopped when the server can (`Range`, on condition
/// that the file is still the same one), always at the address it was given:
/// a redirect's target may have expired meanwhile. Part of a file is never
/// kept for a later call.
#[derive(Debug, Clone, Copy)]
pub struct HttpFetch {
    waits: &'static [Duration],
}

impl Default for HttpFetch {
    fn default() -> Self {
        Self {
            waits: &RETRY_WAITS,
        }
    }
}

impl HttpFetch {
    /// Tests: with other waits between the tries.
    #[cfg(test)]
    pub(super) fn with_waits(waits: &'static [Duration]) -> Self {
        Self { waits }
    }

    /// One try of a download, continuing `part` when its server told a
    /// version of the file to continue.
    async fn try_download(
        &self,
        url: &str,
        part: &mut Part<'_>,
        size: Option<u64>,
        progress: &(dyn Fn(Transfer) + Send + Sync),
    ) -> Result<(), Failed> {
        // Compressed on the way, the bytes would be neither the published
        // ones nor the ones a range counts.
        let mut request = client()
            .map_err(|err| network(url, err))?
            .get(url)
            .header(ACCEPT_ENCODING, "identity");
        let continued = part.version.as_ref().filter(|_| part.done > 0);
        let continuing = continued.is_some();
        if let Some(version) = continued {
            request = request
                .header(RANGE, format!("bytes={}-", part.done))
                .header(IF_RANGE, version.clone());
        }
        let response = request.send().await.map_err(|err| network(url, err))?;
        let status = response.status();
        if !status.is_success() {
            return Err(Failed {
                retry_after: response.headers().get(RETRY_AFTER).and_then(retry_after),
                error: status_error(url, status),
            });
        }
        if continuing && status == StatusCode::PARTIAL_CONTENT {
            if !continues(response.headers().get(CONTENT_RANGE), part) {
                part.start_over()?;
                return Err(Failed::from(FetchError::Network {
                    url: url.to_owned(),
                    message: "the server sent another part of the file than asked for".to_owned(),
                }));
            }
            part.resumed = true;
        } else {
            part.start_over()?;
            part.version = response.headers().get(ETAG).filter(|tag| is_strong(tag)).cloned();
            part.total = response.content_length();
        }
        let total = size.or(part.total);
        let report = |done| {
            progress(Transfer {
                done,
                total,
                retrying: false,
            })
        };
        report(part.done);
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|err| network(url, err))?;
            part.write(&chunk)?;
            report(part.done);
        }
        match total {
            Some(total) if part.done < total => Err(Failed::from(FetchError::Short {
                url: url.to_owned(),
                done: part.done,
                total,
            })),
            _ => Ok(()),
        }
    }
}

#[async_trait]
impl Fetch for HttpFetch {
    async fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>, FetchError> {
        let response = client()
            .map_err(|err| network(url, err))?
            .get(url)
            .timeout(DOCUMENT_TIMEOUT)
            .send()
            .await
            .map_err(|err| network(url, err))?;
        if !response.status().is_success() {
            return Err(status_error(url, response.status()));
        }
        if response.content_length().is_some_and(|length| length > limit) {
            return Err(too_large(url, limit));
        }
        let mut body = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|err| network(url, err))?;
            if body.len() as u64 + chunk.len() as u64 > limit {
                return Err(too_large(url, limit));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    async fn download(
        &self,
        url: &str,
        dest: &Path,
        size: Option<u64>,
        progress: &(dyn Fn(Transfer) + Send + Sync),
    ) -> Result<Downloaded, FetchError> {
        let mut part = Part::create(dest)?;
        let mut tries = 0;
        let mut furthest = 0;
        let mut refused_a_range = false;
        loop {
            let Failed { error, retry_after } =
                match self.try_download(url, &mut part, size, progress).await {
                    Ok(()) => {
                        part.file.sync_all().map_err(|err| part.unwritable(err))?;
                        return Ok(Downloaded {
                            size: part.done,
                            resumed: part.resumed,
                        });
                    }
                    Err(failed) => failed,
                };
            // The part isn't one of the file the server has now.
            if matches!(error, FetchError::Status { status: 416, .. })
                && part.done > 0
                && !refused_a_range
            {
                refused_a_range = true;
                part.start_over()?;
                continue;
            }
            if !error.may_pass() {
                return Err(error);
            }
            if part.done >= furthest + REAL_PROGRESS {
                tries = 0;
            }
            furthest = furthest.max(part.done);
            let Some(wait) = self.waits.get(tries) else {
                return Err(error);
            };
            tries += 1;
            let wait = retry_after
                .unwrap_or_default()
                .min(RETRY_AFTER_LIMIT)
                .max(*wait);
            tracing::info!(
                target: "codeg_lib::runtime_store::fetch",
                done = part.done,
                wait = wait.as_secs(),
                "a download broke off and is tried again: {error}"
            );
            progress(Transfer {
                done: part.done,
                total: size.or(part.total),
                retrying: true,
            });
            tokio::time::sleep(wait).await;
        }
    }

    fn retry_waits(&self) -> &[Duration] {
        self.waits
    }
}

/// Why one try failed.
struct Failed {
    error: FetchError,
    /// How long the server asked to wait.
    retry_after: Option<Duration>,
}

impl From<FetchError> for Failed {
    fn from(error: FetchError) -> Self {
        Self {
            error,
            retry_after: None,
        }
    }
}

/// The file a download writes, and what its server said about it.
struct Part<'a> {
    path: &'a Path,
    file: std::fs::File,
    done: u64,
    /// The whole file's size.
    total: Option<u64>,
    /// The server's name for this version of the file: only with it can the
    /// rest be asked for without risking a mix of two versions.
    version: Option<HeaderValue>,
    resumed: bool,
}

impl<'a> Part<'a> {
    fn create(path: &'a Path) -> Result<Self, FetchError> {
        let file = std::fs::File::create(path).map_err(|source| FetchError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(Self {
            path,
            file,
            done: 0,
            total: None,
            version: None,
            resumed: false,
        })
    }

    fn write(&mut self, chunk: &[u8]) -> Result<(), FetchError> {
        self.file
            .write_all(chunk)
            .map_err(|err| self.unwritable(err))?;
        self.done += chunk.len() as u64;
        Ok(())
    }

    fn start_over(&mut self) -> Result<(), FetchError> {
        self.file
            .set_len(0)
            .and_then(|()| self.file.seek(SeekFrom::Start(0)))
            .map_err(|err| self.unwritable(err))?;
        self.done = 0;
        self.total = None;
        self.version = None;
        self.resumed = false;
        Ok(())
    }

    fn unwritable(&self, source: std::io::Error) -> FetchError {
        FetchError::Io {
            path: self.path.to_path_buf(),
            source,
        }
    }
}

/// Whether `content_range` (`bytes 100-199/200`) goes on where `part` ends,
/// in a file of the same size.
fn continues(content_range: Option<&HeaderValue>, part: &Part<'_>) -> bool {
    let Some((span, whole)) = content_range
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().strip_prefix("bytes "))
        .and_then(|value| value.split_once('/'))
    else {
        return false;
    };
    let from = span
        .split_once('-')
        .and_then(|(from, _)| from.trim().parse::<u64>().ok());
    let same_size = match (whole.trim().parse::<u64>().ok(), part.total) {
        (Some(whole), Some(total)) => whole == total,
        _ => true,
    };
    from == Some(part.done) && same_size
}

/// `If-Range` takes no weak tag: that one names a page that reads the same,
/// not the same bytes.
fn is_strong(tag: &HeaderValue) -> bool {
    !tag.as_bytes().starts_with(b"W/")
}

/// `Retry-After`: seconds, or the time to come back.
fn retry_after(value: &HeaderValue) -> Option<Duration> {
    let value = value.to_str().ok()?.trim();
    if let Ok(seconds) = value.parse() {
        return Some(Duration::from_secs(seconds));
    }
    let at = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    (at.to_utc() - chrono::Utc::now()).to_std().ok()
}

fn status_error(url: &str, status: StatusCode) -> FetchError {
    FetchError::Status {
        url: url.to_owned(),
        status: status.as_u16(),
    }
}

/// reqwest's own message names the address it ended up at, which after a
/// redirect may carry a signature: the one asked for is named instead.
fn network(url: &str, err: reqwest::Error) -> FetchError {
    let message = error_chain(&err.without_url());
    let url = url.to_owned();
    // The TLS libraries tell a refused certificate by its text only; Windows'
    // is in the user's language, with one of the certificate error codes.
    let lower = message.to_ascii_lowercase();
    if lower.contains("certificate") || lower.contains("(os error -2146762") {
        FetchError::Certificate { url, message }
    } else {
        FetchError::Network { url, message }
    }
}

/// An error and its causes on one line: reqwest's alone says only "error
/// sending request".
pub(crate) fn error_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        let line = cause.to_string();
        if !text.contains(&line) {
            text.push_str(": ");
            text.push_str(&line);
        }
        source = cause.source();
    }
    text
}

fn too_large(url: &str, limit: u64) -> FetchError {
    FetchError::TooLarge {
        url: url.to_owned(),
        limit,
    }
}
