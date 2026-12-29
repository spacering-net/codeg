//! Getting one file: resumed where it stopped, from the source that answers,
//! and only taken when its checksum is right.

use std::fs;
use std::future::Future;
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use futures::StreamExt;
use reqwest::header::{CONTENT_RANGE, RANGE};
use reqwest::StatusCode;
use tokio::time::{timeout, Instant};
use tokio_util::sync::CancellationToken;

use super::disk::{self, Place};
use crate::voice::types::{VoiceError, VoiceErrorCode};

/// Attempts in a row that brought nothing before a download fails.
const MAX_FRUITLESS: u32 = 4;

#[derive(Debug, Clone)]
pub(super) struct Limits {
    pub connect: Duration,
    /// Until the first line of an answer.
    pub answer: Duration,
    /// Without a byte this long, the connection counts as lost.
    pub idle: Duration,
    /// Slower than `slow_bytes` in `slow_window`: try the other source.
    pub slow_window: Duration,
    pub slow_bytes: u64,
    /// Doubled with every fruitless attempt.
    pub retry: Duration,
    /// Left free on the disk.
    pub reserve: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(15),
            answer: Duration::from_secs(30),
            idle: Duration::from_secs(120),
            slow_window: Duration::from_secs(20),
            // 256 KB/s: the default model would take over half an hour.
            slow_bytes: 20 * 256 * 1024,
            retry: Duration::from_secs(1),
            reserve: 500 * 1024 * 1024,
        }
    }
}

pub(super) enum Step {
    Received(u64),
    Verifying,
}

pub(super) type Report<'a> = &'a (dyn Fn(Step) + Send + Sync);

enum Attempt {
    Complete,
    Slow,
    /// Over before the end; why, for the log.
    Broken(String),
}

pub(super) struct Fetcher<'a> {
    client: reqwest::Client,
    sources: &'a [String],
    /// Index of the source in use.
    at: usize,
    /// How often a source may still be left for being slow: once for each of
    /// the others, so that two slow ones do not pass the download to and fro.
    slow_switches: usize,
    limits: &'a Limits,
    free_space: fn(&Path) -> Option<u64>,
    cancel: CancellationToken,
}

impl<'a> Fetcher<'a> {
    /// Builds a client of its own, so that the proxy settings (codeg keeps
    /// them in its environment) apply as they are now.
    pub fn new(
        sources: &'a [String],
        limits: &'a Limits,
        free_space: fn(&Path) -> Option<u64>,
        cancel: CancellationToken,
    ) -> Result<Self, VoiceError> {
        // Compressed on the way, a part of the body is not a part of the file.
        let mut builder = reqwest::Client::builder()
            .connect_timeout(limits.connect)
            .no_gzip()
            .no_brotli()
            .user_agent(concat!("codeg/", env!("CARGO_PKG_VERSION")));
        // The proxy would look for a mirror on this machine on its own.
        if sources.iter().all(|source| is_loopback(source)) {
            builder = builder.no_proxy();
        }
        let client = builder
            .build()
            .map_err(|e| VoiceError::new(VoiceErrorCode::Internal, format!("HTTP client: {e}")))?;
        Ok(Self {
            client,
            sources,
            at: 0,
            slow_switches: sources.len().saturating_sub(1),
            limits,
            free_space,
            cancel,
        })
    }

    /// Have the file at its place and marked as verified.
    pub async fn obtain(&mut self, place: &Place, report: Report<'_>) -> Result<(), VoiceError> {
        if place.is_verified() {
            return Ok(());
        }
        fs::create_dir_all(&place.dir).map_err(disk::write_error)?;
        // Its marker is gone or stale, e.g. after the directory was copied.
        if place.is_whole() {
            report(Step::Verifying);
            if self.has_checksum(place, &place.file).await? {
                return place.mark_verified().map_err(disk::write_error);
            }
            disk::remove_if_there(&place.file).map_err(disk::write_error)?;
        }

        self.download(place, report).await?;
        report(Step::Verifying);
        if !self.has_checksum(place, &place.part).await? {
            disk::remove_if_there(&place.part).map_err(disk::write_error)?;
            return Err(VoiceError::new(
                VoiceErrorCode::ChecksumMismatch,
                format!("{} has the wrong checksum", place.artifact.file),
            ));
        }
        fs::rename(&place.part, &place.file).map_err(disk::write_error)?;
        place.mark_verified().map_err(disk::write_error)
    }

    async fn download(&mut self, place: &Place, report: Report<'_>) -> Result<(), VoiceError> {
        let size = place.artifact.size;
        let mut have = disk::file_len(&place.part).unwrap_or(0);
        if have > size {
            disk::remove_if_there(&place.part).map_err(disk::write_error)?;
            have = 0;
        }
        if have < size {
            let needed = size - have + self.limits.reserve;
            if (self.free_space)(&place.dir).is_some_and(|free| free < needed) {
                return Err(VoiceError::new(
                    VoiceErrorCode::DiskFull,
                    format!("{needed} bytes of free disk space are needed"),
                ));
            }
        }

        let sources = self.sources;
        let mut fruitless = 0;
        while have < size {
            // From the source's own address every time: the signed one it
            // redirects to expires.
            let source = sources[self.at].as_str();
            let outcome = self.attempt(source, place, have, report).await?;
            let had = std::mem::replace(&mut have, disk::file_len(&place.part).unwrap_or(0));
            match outcome {
                Attempt::Complete => {}
                Attempt::Slow => {
                    tracing::info!(
                        target: "codeg_lib::voice::models::fetch",
                        "[voice] {source} is slow for {}, trying the next source",
                        place.artifact.file
                    );
                    self.slow_switches -= 1;
                    self.next_source();
                }
                Attempt::Broken(why) => {
                    tracing::warn!(
                        target: "codeg_lib::voice::models::fetch",
                        "[voice] download of {} from {source} stopped at {have} of {size}: {why}",
                        place.artifact.file
                    );
                    if have > had {
                        fruitless = 0;
                    } else {
                        fruitless += 1;
                        if fruitless == MAX_FRUITLESS {
                            return Err(VoiceError::new(
                                VoiceErrorCode::Network,
                                format!("cannot download {}: {why}", place.artifact.file),
                            ));
                        }
                        self.next_source();
                    }
                    let pause = self.limits.retry * 2u32.pow(fruitless);
                    self.unless_cancelled(tokio::time::sleep(pause)).await?;
                }
            }
        }
        Ok(())
    }

    fn next_source(&mut self) {
        self.at = (self.at + 1) % self.sources.len();
    }

    /// One request, appending what comes after the first `have` bytes.
    async fn attempt(
        &self,
        source: &str,
        place: &Place,
        have: u64,
        report: Report<'_>,
    ) -> Result<Attempt, VoiceError> {
        let size = place.artifact.size;
        let request = self
            .client
            .get(place.artifact.url(source))
            .header(RANGE, format!("bytes={have}-"));
        let answer = self
            .unless_cancelled(timeout(self.limits.answer, request.send()))
            .await?;
        let response = match answer {
            Ok(Ok(response)) => response,
            Ok(Err(e)) => return Ok(Attempt::Broken(describe(e))),
            Err(_) => return Ok(Attempt::Broken("no answer".into())),
        };
        let Some(start) = body_start(&response, have, size) else {
            return Ok(Attempt::Broken(format!(
                "HTTP {} without the file",
                response.status()
            )));
        };

        // From a server that does not know ranges, the file comes from its
        // beginning: drop what is here already.
        let mut skip = have - start;
        let mut at = have;
        let mut part = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&place.part)
            .map_err(disk::write_error)?;
        let watch_speed = self.slow_switches > 0;
        let patience = if watch_speed {
            self.limits.idle.min(self.limits.slow_window)
        } else {
            self.limits.idle
        };
        let (mut window, mut in_window) = (Instant::now(), 0u64);
        let mut body = response.bytes_stream();
        while at < size {
            let next = self
                .unless_cancelled(timeout(patience, body.next()))
                .await?;
            let chunk = match next {
                Ok(Some(Ok(chunk))) => chunk,
                Ok(Some(Err(e))) => return Ok(Attempt::Broken(describe(e))),
                Ok(None) => return Ok(Attempt::Broken("ended early".into())),
                Err(_) if watch_speed => return Ok(Attempt::Slow),
                Err(_) => return Ok(Attempt::Broken("no data".into())),
            };
            in_window += chunk.len() as u64;
            let known = skip.min(chunk.len() as u64);
            skip -= known;
            let fresh = &chunk[known as usize..];
            let fresh = &fresh[..fresh.len().min((size - at) as usize)];
            part.write_all(fresh).map_err(disk::write_error)?;
            at += fresh.len() as u64;
            report(Step::Received(at));

            if watch_speed && window.elapsed() >= self.limits.slow_window {
                if in_window < self.limits.slow_bytes && at < size {
                    return Ok(Attempt::Slow);
                }
                (window, in_window) = (Instant::now(), 0);
            }
        }
        Ok(Attempt::Complete)
    }

    async fn has_checksum(&self, place: &Place, path: &Path) -> Result<bool, VoiceError> {
        let (path, sha256) = (path.to_path_buf(), place.artifact.sha256);
        let cancel = self.cancel.clone();
        // Waited for also when cancelled, so that nobody deletes or appends
        // to a file still being read.
        tokio::task::spawn_blocking(move || {
            // On the disk before it is trusted: the marker would outlive a
            // power cut that the file's last blocks did not.
            fs::OpenOptions::new()
                .append(true)
                .open(&path)?
                .sync_all()?;
            disk::has_checksum(&path, sha256, &cancel)
        })
        .await
        .unwrap_or_else(|e| Err(io::Error::other(e)))
        .map_err(disk::write_error)?
        .ok_or_else(cancelled)
    }

    async fn unless_cancelled<T>(&self, work: impl Future<Output = T>) -> Result<T, VoiceError> {
        unless_cancelled(&self.cancel, work).await
    }
}

pub(super) async fn unless_cancelled<T>(
    cancel: &CancellationToken,
    work: impl Future<Output = T>,
) -> Result<T, VoiceError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(cancelled()),
        out = work => Ok(out),
    }
}

fn cancelled() -> VoiceError {
    VoiceError::new(VoiceErrorCode::Cancelled, "the download was cancelled")
}

/// Which byte of the file the body begins with. `None`: this is not the file,
/// but e.g. an error, or the sign-in page of a network.
fn body_start(response: &reqwest::Response, have: u64, size: u64) -> Option<u64> {
    match response.status() {
        StatusCode::PARTIAL_CONTENT => {
            let range = response.headers().get(CONTENT_RANGE)?.to_str().ok()?;
            (range.starts_with(&format!("bytes {have}-")) && range.ends_with(&format!("/{size}")))
                .then_some(have)
        }
        StatusCode::OK => (response.content_length() == Some(size)).then_some(0),
        _ => None,
    }
}

/// With its causes, which reqwest's `Display` leaves out, and without the
/// address, which may be a signed one.
fn describe(e: reqwest::Error) -> String {
    format!("{:?}", e.without_url())
}

fn is_loopback(source: &str) -> bool {
    match url::Url::parse(source).as_ref().map(url::Url::host) {
        Ok(Some(url::Host::Domain(name))) => name.eq_ignore_ascii_case("localhost"),
        Ok(Some(url::Host::Ipv4(ip))) => ip.is_loopback(),
        Ok(Some(url::Host::Ipv6(ip))) => ip.is_loopback(),
        _ => false,
    }
}
