//! Fetching a file into the cache: decoded and verified while it streams to
//! the page, written to a temporary file, and moved into the content store
//! only once it is complete.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use bytes::Bytes;
use flate2::write::GzDecoder;
use futures_util::StreamExt;
use http::header;
use http::StatusCode;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

use super::fetch::{ByteStream, Fetched};
use super::index::{self, Entry};
use super::{gzip_encoded, is_html, CacheState, Claim, Disk, StaticCache, Tier, TARGET};
use crate::proxy::BoxError;

/// The largest file kept. A plain file larger than this is passed through
/// without being kept; a gzipped one that decodes to more fails (see
/// [`Inflater`]).
pub(super) const MAX_FILE: u64 = 64 * 1024 * 1024;
/// The largest file kept in memory (plain-HTTP routes).
const MAX_MEMORY_FILE: u64 = 8 * 1024 * 1024;
/// Gzip input fed to the decoder at a time. Deflate turns one input byte
/// into at most about a kilobyte, so whatever the computer (or someone on
/// its network path) sends, one slice decodes to well under 100 KB.
const INFLATE_SLICE: usize = 64;
/// Decoded bytes passed on (to the page and the store) at a time.
const PIECE: usize = 64 * 1024;

impl StaticCache {
    /// Reads a file from the computer into the cache, passing it on to the
    /// page (`page`) as it arrives. The page's going away does not stop it:
    /// the file is kept for next time.
    pub(super) async fn fill(
        self,
        claim: Claim,
        tier: Tier,
        storable: Storable,
        mut body: ByteStream,
        mut page: Option<mpsc::Sender<Result<Bytes, BoxError>>>,
    ) {
        let limit = self.inner.max_file.load(Ordering::Relaxed);
        let mut sink = Sink::open(self.inner.disk.as_ref(), tier, limit).await;
        let mut inflater = storable.gzip.then(|| Inflater::new(limit));
        let mut received = 0u64;
        let result: Result<(), String> = async {
            while let Some(chunk) = body.next().await {
                let chunk = chunk.map_err(|err| err.to_string())?;
                received += chunk.len() as u64;
                if storable
                    .declared
                    .is_some_and(|declared| received > declared)
                {
                    return Err("longer than its Content-Length".to_string());
                }
                let mut pos = 0;
                while pos < chunk.len() {
                    let piece = match inflater.as_mut() {
                        Some(inflater) => inflater.inflate(&chunk, &mut pos)?,
                        None => {
                            pos = chunk.len();
                            chunk.to_vec()
                        }
                    };
                    deliver(&mut sink, &mut page, piece).await;
                    if sink.is_none() && page.is_none() {
                        return Err("neither kept nor read".to_string());
                    }
                }
            }
            if storable
                .declared
                .is_some_and(|declared| received != declared)
            {
                return Err("shorter than its Content-Length".to_string());
            }
            if let Some(mut inflater) = inflater.take() {
                let rest = inflater.finish()?;
                deliver(&mut sink, &mut page, rest).await;
            }
            Ok(())
        }
        .await;
        match result {
            Err(reason) => {
                tracing::debug!(
                    target: TARGET,
                    "not keeping {} of {}: {reason}",
                    claim.path,
                    claim.host
                );
                if let Some(page) = page {
                    let _ = page.send(Err(reason.into())).await;
                }
            }
            Ok(()) => {
                // The page has all of it; keeping it can follow.
                drop(page);
                if let Some(sink) = sink {
                    self.commit(&claim, sink, storable.content_type).await;
                }
            }
        }
        // `claim` goes now, after the commit: requests that waited for this
        // fill find the file.
    }

    async fn commit(&self, claim: &Claim, sink: Sink, content_type: String) {
        let host = claim.host.clone();
        let path = claim.path.clone();
        match sink {
            Sink::Memory { bytes, .. } => {
                let mut state = self.lock();
                if !state.removed.contains(&host) {
                    tracing::debug!(target: TARGET, "keeping {path} of {host} in memory");
                    state
                        .memory
                        .insert(host, path, Bytes::from(bytes), content_type);
                }
            }
            Sink::Disk(disk) => {
                let DiskSink {
                    mut file,
                    temp,
                    hasher,
                    size,
                    ..
                } = *disk;
                if let Err(err) = file.flush().await {
                    tracing::warn!(target: TARGET, "could not write {path}: {err}");
                    return;
                }
                drop(file);
                let sha256 = format!("{:x}", hasher.finalize());
                let cache = self.clone();
                let stored = StoredFile {
                    temp,
                    sha256,
                    size,
                    content_type,
                };
                let _ =
                    tokio::task::spawn_blocking(move || cache.commit_blob(&host, &path, stored))
                        .await;
                self.schedule_flush();
            }
        }
    }

    /// Moves a verified file into the content store (unless the store has
    /// it already) and points the computer's index at it.
    fn commit_blob(&self, host: &str, path: &str, mut stored: StoredFile) {
        let Some(disk) = self.inner.disk.as_ref() else {
            return;
        };
        let mut state = self.lock();
        let state = &mut *state;
        if state.removed.contains(host) {
            return;
        }
        let blob = disk.blob(&stored.sha256);
        let shared = std::fs::metadata(&blob).is_ok_and(|m| m.len() == stored.size);
        if !shared {
            let placed = blob
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::rename(stored.temp.path(), &blob));
            if let Err(err) = placed {
                tracing::warn!(target: TARGET, "could not keep {path}: {err}");
                return;
            }
            stored.temp.disarm();
        }
        let host_index = state.hosts.entry(host.to_string()).or_default();
        // Only a file the current document references belongs to the
        // current build (and is kept from eviction); any other path the
        // page asks for, lazy chunks included, is evicted as usual.
        let builds = match &host_index.current_build {
            Some(build) if host_index.current_assets.contains(path) => vec![build.clone()],
            _ => Vec::new(),
        };
        let entry = Entry {
            sha256: stored.sha256.clone(),
            size: stored.size,
            content_type: stored.content_type,
            builds,
            last_used: crate::now_ms(),
        };
        let replaced = host_index.entries.insert(path.to_string(), entry);
        state.dirty.insert(host.to_string());
        tracing::debug!(
            target: TARGET,
            "kept {path} of {host} ({} bytes{})",
            stored.size,
            if shared { ", content already stored" } else { "" }
        );
        // The same path with new content: the old content may be orphaned.
        if let Some(old) = replaced.filter(|old| old.sha256 != stored.sha256) {
            for sha in index::unreferenced(&state.hosts, vec![old.sha256]) {
                let _ = std::fs::remove_file(disk.blob(&sha));
            }
        }
        self.evict(state, disk);
    }

    fn evict(&self, state: &mut CacheState, disk: &Disk) {
        let plan = index::plan_eviction(&state.hosts, self.inner.budget);
        if !plan.entries.is_empty() {
            for (host, path) in &plan.entries {
                if let Some(host_index) = state.hosts.get_mut(host) {
                    host_index.entries.remove(path);
                }
                state.dirty.insert(host.clone());
            }
            for sha in &plan.blobs {
                let _ = std::fs::remove_file(disk.blob(sha));
            }
            tracing::info!(
                target: TARGET,
                "evicted {} cached files ({} bytes freed)",
                plan.entries.len(),
                plan.freed
            );
        }
        match plan.over_budget {
            Some(total) if !state.over_budget => {
                tracing::info!(
                    target: TARGET,
                    "the computers' current builds take {total} bytes, over the {} byte budget: kept",
                    self.inner.budget
                );
                state.over_budget = true;
            }
            Some(_) => {}
            None => state.over_budget = false,
        }
    }
}

/// What makes the computer's answer one to keep, and how to read it.
pub(super) struct Storable {
    pub gzip: bool,
    /// `Content-Length`, of the bytes as sent.
    pub declared: Option<u64>,
    pub content_type: String,
}

impl Storable {
    pub(super) fn of(fetched: &Fetched) -> Option<Self> {
        let headers = &fetched.headers;
        if fetched.status != StatusCode::OK || headers.contains_key(header::CONTENT_RANGE) {
            return None;
        }
        // A file the computer does not have is answered with its index.html.
        if is_html(headers) {
            return None;
        }
        let no_store = headers
            .get_all(header::CACHE_CONTROL)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|v| v.to_ascii_lowercase().contains("no-store"));
        if no_store {
            return None;
        }
        let gzip = gzip_encoded(headers)?;
        let declared = match headers.get(header::CONTENT_LENGTH) {
            Some(value) => Some(value.to_str().ok()?.trim().parse::<u64>().ok()?),
            None => None,
        };
        let content_type = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_string();
        Some(Self {
            gzip,
            declared,
            content_type,
        })
    }
}

/// Decodes gzip a little at a time, and gives up once the output passes
/// `limit`: a small body that inflates without end (a gzip bomb) is stopped
/// long before it is held in memory, and the fill fails.
pub(super) struct Inflater {
    decoder: GzDecoder<Vec<u8>>,
    decoded: u64,
    limit: u64,
}

impl Inflater {
    pub(super) fn new(limit: u64) -> Self {
        Self {
            decoder: GzDecoder::new(Vec::new()),
            decoded: 0,
            limit,
        }
    }

    /// Decodes `input[*pos..]` until about [`PIECE`] bytes came out or the
    /// input is used up; advances `pos` past what it read.
    pub(super) fn inflate(&mut self, input: &[u8], pos: &mut usize) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        while *pos < input.len() && out.len() < PIECE {
            let end = (*pos + INFLATE_SLICE).min(input.len());
            self.decoder
                .write_all(&input[*pos..end])
                .map_err(|err| format!("gzip: {err}"))?;
            *pos = end;
            self.drain(&mut out)?;
        }
        Ok(out)
    }

    /// The end of the input: checks gzip's trailer (checksum and length).
    pub(super) fn finish(&mut self) -> Result<Vec<u8>, String> {
        self.decoder
            .try_finish()
            .map_err(|err| format!("gzip: {err}"))?;
        let mut out = Vec::new();
        self.drain(&mut out)?;
        Ok(out)
    }

    fn drain(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        let produced = self.decoder.get_mut();
        self.decoded += produced.len() as u64;
        if self.decoded > self.limit {
            produced.clear();
            return Err(format!("decodes to more than {} bytes", self.limit));
        }
        out.extend_from_slice(produced);
        produced.clear();
        Ok(())
    }
}

async fn deliver(
    sink: &mut Option<Sink>,
    page: &mut Option<mpsc::Sender<Result<Bytes, BoxError>>>,
    bytes: Vec<u8>,
) {
    if bytes.is_empty() {
        return;
    }
    if let Some(writing) = sink.as_mut() {
        if let Err(reason) = writing.write(&bytes).await {
            tracing::debug!(target: TARGET, "not keeping a file: {reason}");
            *sink = None;
        }
    }
    if let Some(tx) = page.as_ref() {
        if tx.send(Ok(Bytes::from(bytes))).await.is_err() {
            *page = None;
        }
    }
}

/// Where a file being fetched is written.
enum Sink {
    Disk(Box<DiskSink>),
    Memory { bytes: Vec<u8>, limit: u64 },
}

/// A file being written to `tmp/`, and the hash of what was written.
struct DiskSink {
    file: tokio::fs::File,
    temp: TempFile,
    hasher: Sha256,
    size: u64,
    limit: u64,
}

impl Sink {
    async fn open(disk: Option<&Disk>, tier: Tier, limit: u64) -> Option<Self> {
        match tier {
            Tier::Memory => Some(Self::Memory {
                bytes: Vec::new(),
                limit: limit.min(MAX_MEMORY_FILE),
            }),
            Tier::Disk => {
                let path = disk?.tmp().join(crate::proxy::random_hex(16));
                match tokio::fs::File::create(&path).await {
                    Ok(file) => Some(Self::Disk(Box::new(DiskSink {
                        file,
                        temp: TempFile(Some(path)),
                        hasher: Sha256::new(),
                        size: 0,
                        limit,
                    }))),
                    Err(err) => {
                        tracing::warn!(target: TARGET, "cannot write {}: {err}", path.display());
                        None
                    }
                }
            }
        }
    }

    async fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        match self {
            Self::Disk(disk) => {
                let DiskSink {
                    file,
                    hasher,
                    size,
                    limit,
                    ..
                } = disk.as_mut();
                *size += bytes.len() as u64;
                if *size > *limit {
                    return Err("too large to keep".into());
                }
                hasher.update(bytes);
                file.write_all(bytes).await.map_err(|err| err.to_string())
            }
            Self::Memory { bytes: kept, limit } => {
                if (kept.len() + bytes.len()) as u64 > *limit {
                    return Err("too large to keep".into());
                }
                kept.extend_from_slice(bytes);
                Ok(())
            }
        }
    }
}

/// A file in `tmp/`, deleted when dropped unless it was moved into the
/// store.
struct TempFile(Option<PathBuf>);

impl TempFile {
    fn path(&self) -> &Path {
        self.0.as_deref().unwrap_or_else(|| Path::new(""))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

struct StoredFile {
    temp: TempFile,
    sha256: String,
    size: u64,
    content_type: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    /// Feeds `body` as a computer's 16 KB chunks would arrive; returns the
    /// largest piece handed on, what came out, and how it ended.
    fn inflate_all(body: &[u8], limit: u64) -> (usize, usize, Result<(), String>) {
        let mut inflater = Inflater::new(limit);
        let (mut largest, mut total) = (0, 0);
        let result = (|| {
            for chunk in body.chunks(16 * 1024) {
                let mut pos = 0;
                while pos < chunk.len() {
                    let piece = inflater.inflate(chunk, &mut pos)?;
                    largest = largest.max(piece.len());
                    total += piece.len();
                }
            }
            total += inflater.finish()?.len();
            Ok(())
        })();
        (largest, total, result)
    }

    #[test]
    fn decodes_in_small_pieces() {
        let content: Vec<u8> = (0..300_000u32).flat_map(|n| n.to_le_bytes()).collect();
        let (largest, total, result) = inflate_all(&gzip(&content), MAX_FILE);
        assert_eq!(result, Ok(()));
        assert_eq!(total, content.len());
        assert!(largest <= PIECE + 128 * 1024, "{largest}");
    }

    #[test]
    fn a_gzip_bomb_stops_at_the_limit_without_being_held() {
        // 16 MB of zeros, about 16 KB gzipped: the limit is a megabyte.
        let bomb = gzip(&vec![0u8; 16 * 1024 * 1024]);
        assert!(bomb.len() < 64 * 1024);
        let (largest, total, result) = inflate_all(&bomb, 1024 * 1024);
        assert_eq!(
            result,
            Err("decodes to more than 1048576 bytes".to_string())
        );
        assert!(total <= 1024 * 1024);
        // No step decoded more than a small piece at once.
        assert!(largest <= PIECE + 128 * 1024, "{largest}");
    }
}
