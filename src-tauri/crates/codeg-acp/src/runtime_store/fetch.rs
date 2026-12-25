//! The network seam: every read of a vendor's release data and every
//! download goes through [`Fetch`].

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;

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

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("{url} answered HTTP {status}")]
    Status { url: String, status: u16 },
    #[error("cannot reach {url}: {message}")]
    Network { url: String, message: String },
    #[error("{url} is larger than {limit} bytes")]
    TooLarge { url: String, limit: u64 },
    #[error("cannot write {}: {source}", .path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Reads from the network. [`HttpFetch`] in production; tests serve fixture
/// bytes.
#[async_trait]
pub trait Fetch: Send + Sync {
    /// A small document of at most `limit` bytes.
    async fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>, FetchError>;

    /// Downloads `url` into `dest` (created or truncated), calling
    /// `progress(done, total)` as bytes arrive. Returns the size written.
    async fn download(
        &self,
        url: &str,
        dest: &Path,
        progress: &(dyn Fn(u64, Option<u64>) + Send + Sync),
    ) -> Result<u64, FetchError>;
}

/// [`Fetch`] over HTTPS. The proxy variables Codeg exports apply: a client
/// reads them once, when it is built, so each request builds its own and a
/// proxy set in the settings counts for the next one.
#[derive(Debug, Clone, Copy, Default)]
pub struct HttpFetch;

impl HttpFetch {
    async fn send(
        &self,
        url: &str,
        timeout: Option<Duration>,
    ) -> Result<reqwest::Response, FetchError> {
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .build()
            .map_err(|err| network(url, &err))?;
        let mut request = client.get(url);
        if let Some(timeout) = timeout {
            request = request.timeout(timeout);
        }
        let response = request.send().await.map_err(|err| network(url, &err))?;
        let status = response.status();
        if !status.is_success() {
            return Err(FetchError::Status {
                url: url.to_owned(),
                status: status.as_u16(),
            });
        }
        Ok(response)
    }
}

#[async_trait]
impl Fetch for HttpFetch {
    async fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>, FetchError> {
        let response = self.send(url, Some(DOCUMENT_TIMEOUT)).await?;
        if response.content_length().is_some_and(|length| length > limit) {
            return Err(too_large(url, limit));
        }
        let mut body = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|err| network(url, &err))?;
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
        progress: &(dyn Fn(u64, Option<u64>) + Send + Sync),
    ) -> Result<u64, FetchError> {
        let response = self.send(url, None).await?;
        let total = response.content_length();
        let write_error = |source| FetchError::Io {
            path: dest.to_path_buf(),
            source,
        };
        let mut file = std::fs::File::create(dest).map_err(write_error)?;
        let mut done = 0_u64;
        progress(done, total);
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|err| network(url, &err))?;
            file.write_all(&chunk).map_err(write_error)?;
            done += chunk.len() as u64;
            progress(done, total);
        }
        file.sync_all().map_err(write_error)?;
        Ok(done)
    }
}

fn network(url: &str, err: &reqwest::Error) -> FetchError {
    FetchError::Network {
        url: url.to_owned(),
        message: err.to_string(),
    }
}

fn too_large(url: &str, limit: u64) -> FetchError {
    FetchError::TooLarge {
        url: url.to_owned(),
        limit,
    }
}
