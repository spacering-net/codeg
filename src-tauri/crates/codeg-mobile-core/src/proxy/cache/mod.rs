//! The proxy's own cache of the computers' static files (`/_next/static/**`),
//! so a computer opened through a slow relay loads its UI from the phone
//! after the first time, and the phone keeps the files of several Codeg
//! versions at once (its computers often run different ones).
//!
//! - **One index per computer, one content store for all.** A computer's
//!   index maps a path to the SHA-256 of its content ([`index`]); the content
//!   is stored once per hash (`blobs/<aa>/<sha256>`), shared by every
//!   computer and build that has the same file. A computer (or someone on
//!   its network path) can only ever change what its own page is served:
//!   another computer that has the same file fetched it itself before its
//!   index points at the shared copy.
//! - **Looked up by computer and path, whatever the build.** A lazily loaded
//!   chunk's path does not name the build, and a page still open after its
//!   computer was updated asks for chunks of the build it was loaded with.
//!   The build (read from the `/mobile` document, [`html`]) only decides
//!   what is kept and what is fetched ahead of time.
//! - **Only whole, verified answers are kept.** A complete `GET 200` (no
//!   range) whose length matches its `Content-Length` and, when gzipped,
//!   whose gzip checksum matches; it is written to a temporary file while it
//!   streams to the page and renamed into the store once complete, so a
//!   file cut short is never a hit.
//! - **Plain `http://` stays in memory.** What came over a route anyone on
//!   the network can change is never written to disk, and the WebView is
//!   told not to keep it either (`no-store`): a tampered file lives no
//!   longer than this run of the app. Everything else is answered with a
//!   year's `immutable` freshness (its name is its content's hash).
//! - **Eviction.** The files each computer's current `/mobile` document
//!   references (at most [`html::MAX_ASSETS`] per computer) are kept; every
//!   other file, lazily loaded chunks and older builds' files included, goes
//!   least recently used first once the store is over its budget. Only the
//!   document decides what is kept, so a page asking for ever more paths
//!   cannot grow the store past its budget. Removing a computer drops its
//!   index and the content no other index references.
//! - **The document itself is kept too**, for the routes whose files are
//!   written to disk, to open a computer with before it answers
//!   ([`StaticCache::kept_page`]): only while it is the last one seen, by an
//!   app of the same contract, and with every file it references here.

mod fetch;
mod fill;
mod html;
mod index;
mod memory;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{stream, StreamExt, TryStreamExt};
use http::header::{self, HeaderMap, HeaderValue};
use http::{Method, StatusCode, Uri};
use http_body_util::{BodyDataStream, BodyExt, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::{Request, Response};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, watch};

use fetch::Fetched;
pub(crate) use fetch::Fetcher;
use fill::Storable;
use html::{is_asset_path, PageScan, STATIC_PREFIX};
use index::{HostIndex, KeptPage};
use memory::MemoryStore;

use super::guard::is_websocket_upgrade;
use super::{full, AppInfo, Body, BoxError, Target, Upstream};

const TARGET: &str = "codeg_mobile::proxy::cache";

/// The content store's size before files no current build references go.
pub const DEFAULT_BUDGET: u64 = 300 * 1024 * 1024;
/// A `/mobile` document is about 60 KB (11 KB gzipped).
const MAX_PAGE_BYTES: usize = 4 * 1024 * 1024;
/// Files fetched ahead of time at once. A relay tunnel carries 128 streams
/// and the bandwidth is shared: the page's own requests keep most of both.
const PREWARM_CONCURRENCY: usize = 4;
/// The same while the person waits for a computer's first page: nothing
/// else uses the connection.
const DOWNLOAD_CONCURRENCY: usize = 12;
/// How long a request waits for the same file another request is fetching
/// before fetching it itself.
const WAIT_FOR_FILL: Duration = Duration::from_secs(60);
/// Indexes are written at most this often (every hit updates a last use).
const FLUSH_DELAY: Duration = Duration::from_secs(2);
/// Decoded chunks a fill holds for a page reading slower than the computer
/// sends.
const FILL_CHANNEL: usize = 16;
const READ_CHUNK: usize = 64 * 1024;
const IMMUTABLE: &str = "public, max-age=31536000, immutable";
const PAGE_PATH: &str = "/mobile";
const PAGE_PATHS: &[&str] = &["/mobile", "/mobile/", "/mobile.html"];

/// How a request of the page is treated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Route {
    /// A static file: answered from the cache, or fetched into it.
    Asset,
    /// A static file asked for in a way that cannot be cached (a range, a
    /// method other than GET): forwarded.
    UncachedAsset,
    /// The `/mobile` document, which names the build.
    Page,
    Other,
}

/// Where a computer's files are kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tier {
    Disk,
    Memory,
}

#[derive(Clone)]
pub struct StaticCache {
    inner: Arc<CacheInner>,
}

struct CacheInner {
    /// `None`: no cache directory (or it could not be made); every file is
    /// kept in memory only.
    disk: Option<Disk>,
    budget: u64,
    /// The largest file kept, plain or decoded ([`fill::MAX_FILE`]; lower
    /// in tests).
    max_file: AtomicU64,
    state: Mutex<CacheState>,
    flush_scheduled: AtomicBool,
    /// One flush (or removal of an index file) at a time.
    flush_lock: Mutex<()>,
    /// The tests' fake computers speak plain HTTP; they stand in for HTTPS
    /// and relay computers with this.
    #[cfg(test)]
    trust_plain_http: AtomicBool,
}

#[derive(Default)]
struct CacheState {
    hosts: HashMap<String, HostIndex>,
    /// Indexes changed since they were last written.
    dirty: HashSet<String>,
    /// Computers removed in this run: a fill that was under way keeps
    /// nothing for them.
    removed: HashSet<String>,
    memory: MemoryStore,
    /// Files being fetched into the cache, `(computer, path)`; the receiver
    /// wakes when the fetch is over.
    filling: HashMap<(String, String), watch::Receiver<()>>,
    /// The current builds alone are over the budget (logged once).
    over_budget: bool,
}

struct Disk {
    root: PathBuf,
}

impl Disk {
    fn blob(&self, sha256: &str) -> PathBuf {
        blob_path(&self.root, sha256)
    }

    fn index(&self, host: &str) -> PathBuf {
        self.root.join("hosts").join(format!("{host}.json"))
    }

    fn tmp(&self) -> PathBuf {
        self.root.join("tmp")
    }

    /// The computer's `/mobile` document ([`KeptPage`]).
    fn page(&self, host: &str) -> PathBuf {
        page_path(&self.root, host)
    }
}

fn page_path(root: &Path, host: &str) -> PathBuf {
    root.join("pages").join(format!("{host}.html"))
}

fn blob_path(root: &Path, sha256: &str) -> PathBuf {
    root.join("blobs").join(&sha256[..2]).join(sha256)
}

/// Record ids are random hex; anything else is not made a file name.
fn is_host_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Reads the indexes kept in `root`, dropping entries whose content is gone
/// and content no index references (a fill finished after the indexes were
/// last written).
fn load_disk(root: &Path) -> std::io::Result<HashMap<String, HostIndex>> {
    // Fills the app's end cut short.
    let _ = std::fs::remove_dir_all(root.join("tmp"));
    for dir in ["tmp", "hosts", "blobs", "pages"] {
        std::fs::create_dir_all(root.join(dir))?;
    }
    let mut hosts = HashMap::new();
    for item in std::fs::read_dir(root.join("hosts"))? {
        let path = item?.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let host = match name.strip_suffix(".json") {
            Some(host) if is_host_id(host) => host.to_string(),
            // A write the app's end cut short.
            _ => {
                let _ = std::fs::remove_file(&path);
                continue;
            }
        };
        let mut host_index = index::load(&path);
        let before = host_index.entries.len();
        host_index.entries.retain(|_, entry| {
            std::fs::metadata(blob_path(root, &entry.sha256)).is_ok_and(|m| m.len() == entry.size)
        });
        if host_index.entries.len() != before {
            let _ = index::save(&path, &host_index);
        }
        hosts.insert(host, host_index);
    }
    sweep_blobs(root, &hosts);
    for item in std::fs::read_dir(root.join("pages"))?.flatten() {
        let name = item.file_name();
        let known = name
            .to_str()
            .and_then(|n| n.strip_suffix(".html"))
            .and_then(|host| hosts.get(host))
            .is_some_and(|index| index.page.is_some());
        if !known {
            let _ = std::fs::remove_file(item.path());
        }
    }
    Ok(hosts)
}

fn sweep_blobs(root: &Path, hosts: &HashMap<String, HostIndex>) {
    let referenced: HashSet<&str> = hosts
        .values()
        .flat_map(|index| index.entries.values().map(|e| e.sha256.as_str()))
        .collect();
    let Ok(dirs) = std::fs::read_dir(root.join("blobs")) else {
        return;
    };
    let mut swept = 0usize;
    for dir in dirs.flatten() {
        let Ok(files) = std::fs::read_dir(dir.path()) else {
            let _ = std::fs::remove_file(dir.path());
            continue;
        };
        for file in files.flatten() {
            let name = file.file_name();
            let keep = name.to_str().is_some_and(|n| {
                referenced.contains(n) && dir.file_name().to_str() == Some(&n[..2])
            });
            if !keep && std::fs::remove_file(file.path()).is_ok() {
                swept += 1;
            }
        }
    }
    if swept > 0 {
        tracing::info!(target: TARGET, "removed {swept} cached files no index referenced");
    }
}

impl StaticCache {
    /// The cache kept in `dir` (made when missing), with the default
    /// budget. A directory that cannot be used leaves a memory-only cache.
    pub fn open(dir: impl Into<PathBuf>) -> Self {
        Self::open_with_budget(dir, DEFAULT_BUDGET)
    }

    pub fn open_with_budget(dir: impl Into<PathBuf>, budget: u64) -> Self {
        let root = dir.into();
        match load_disk(&root) {
            Ok(hosts) => Self::build(Some(Disk { root }), hosts, budget),
            Err(err) => {
                tracing::warn!(
                    target: TARGET,
                    "cannot use {} ({err}): static files are kept in memory only",
                    root.display()
                );
                Self::build(None, HashMap::new(), budget)
            }
        }
    }

    /// Keeps files in memory only (desktop development, tests).
    pub fn memory_only() -> Self {
        Self::build(None, HashMap::new(), DEFAULT_BUDGET)
    }

    fn build(disk: Option<Disk>, hosts: HashMap<String, HostIndex>, budget: u64) -> Self {
        Self {
            inner: Arc::new(CacheInner {
                disk,
                budget,
                max_file: AtomicU64::new(fill::MAX_FILE),
                state: Mutex::new(CacheState {
                    hosts,
                    ..Default::default()
                }),
                flush_scheduled: AtomicBool::new(false),
                flush_lock: Mutex::new(()),
                #[cfg(test)]
                trust_plain_http: AtomicBool::new(false),
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CacheState> {
        lock(&self.inner.state)
    }

    /// The route reaches the computer over plain HTTP.
    fn plaintext(&self, target: &Target) -> bool {
        #[cfg(test)]
        if self.inner.trust_plain_http.load(Ordering::SeqCst) {
            return false;
        }
        matches!(&target.upstream, Upstream::Direct { base, .. } if base.scheme() == "http")
    }

    fn tier(&self, target: &Target) -> Tier {
        if self.inner.disk.is_some() && !self.plaintext(target) && is_host_id(&target.host_id) {
            Tier::Disk
        } else {
            Tier::Memory
        }
    }

    pub(crate) fn route(
        &self,
        method: &Method,
        uri: &Uri,
        headers: &HeaderMap,
        target: &Target,
    ) -> Route {
        if is_websocket_upgrade(headers) {
            return Route::Other;
        }
        let path = uri.path();
        if path.starts_with(STATIC_PREFIX) {
            let whole_get = method == Method::GET && !headers.contains_key(header::RANGE);
            return if whole_get && is_asset_path(path) {
                Route::Asset
            } else {
                Route::UncachedAsset
            };
        }
        // Over plain HTTP nothing of it is kept, only compared with the one
        // kept from a route that can be trusted.
        let watched =
            self.tier(target) == Tier::Disk || self.page_of(&target.host_id).is_some();
        if method == Method::GET && PAGE_PATHS.contains(&path) && watched {
            Route::Page
        } else {
            Route::Other
        }
    }

    // ---- Static files ------------------------------------------------------

    /// Answers a static file from the cache, or fetches it from the computer
    /// while keeping it.
    pub(crate) async fn serve_asset(
        &self,
        app: &AppInfo,
        fetcher: Fetcher,
        req: Request<Incoming>,
    ) -> Response<Body> {
        let host = fetcher.target.host_id.clone();
        let path = req.uri().path().to_string();
        let tier = self.tier(&fetcher.target);
        let secure = !self.plaintext(&fetcher.target);
        let mut waited = false;
        let claim = loop {
            if let Some(hit) = self.cached_asset(&fetcher.target, &path).await {
                return hit;
            }
            match self.claim(&host, &path) {
                Ok(claim) => break Some(claim),
                // Another request (often pre-warming) is fetching it.
                Err(mut filling) if !waited => {
                    waited = true;
                    let _ = tokio::time::timeout(WAIT_FOR_FILL, filling.changed()).await;
                }
                Err(_) => break None,
            }
        };
        tracing::debug!(target: TARGET, "miss {host} {path}");
        let path_and_query = req
            .uri()
            .path_and_query()
            .map_or(path.as_str(), |p| p.as_str());
        let accept = req
            .headers()
            .get(header::ACCEPT)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("*/*");
        let fetched = match fetcher.get(path_and_query, accept).await {
            Ok(fetched) => fetched,
            Err(err) => {
                return super::forward::unreachable(app, &fetcher.target, req.headers(), err.code)
            }
        };
        match (claim, Storable::of(&fetched)) {
            (Some(claim), Some(storable)) => {
                let (tx, rx) = mpsc::channel(FILL_CHANNEL);
                // Decoded here: the gzipped length says nothing of it.
                let length = if storable.gzip {
                    None
                } else {
                    storable.declared
                };
                let content_type = storable.content_type.clone();
                tokio::spawn(
                    self.clone()
                        .fill(claim, tier, storable, fetched.body, Some(tx)),
                );
                let body = stream::unfold(rx, |mut rx| async move {
                    rx.recv().await.map(|item| (item.map(Frame::data), rx))
                });
                asset_response(
                    &content_type,
                    length,
                    secure,
                    BodyExt::boxed_unsync(StreamBody::new(body)),
                )
            }
            _ => passthrough(fetched, secure),
        }
    }

    /// A static file the phone has. On a plain-HTTP route too, one kept on
    /// disk (it came over a route that can be trusted) goes before what the
    /// network says now.
    pub(crate) async fn cached_asset(&self, target: &Target, path: &str) -> Option<Response<Body>> {
        let host = target.host_id.as_str();
        let hit = match self.lookup(host, path, Tier::Disk).await {
            Some(hit) => hit.into_response(true),
            // What came over plain HTTP is for such a route only.
            None if self.tier(target) == Tier::Memory => self
                .lookup(host, path, Tier::Memory)
                .await?
                .into_response(!self.plaintext(target)),
            None => return None,
        };
        tracing::debug!(target: TARGET, "hit {host} {path}");
        Some(hit)
    }

    /// A static file forwarded as it is: on a plain-HTTP route, the WebView
    /// must not keep it either.
    pub(crate) fn uncached_asset(
        &self,
        target: &Target,
        mut res: Response<Body>,
    ) -> Response<Body> {
        if self.plaintext(target) {
            res.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        }
        res
    }

    async fn lookup(&self, host: &str, path: &str, tier: Tier) -> Option<Hit> {
        match tier {
            Tier::Memory => {
                let (body, content_type) = self.lock().memory.get(host, path)?;
                Some(Hit::Memory { body, content_type })
            }
            Tier::Disk => {
                let disk = self.inner.disk.as_ref()?;
                let entry = {
                    let mut state = self.lock();
                    let state = &mut *state;
                    // A hit only counts as a use: which build a file
                    // belongs to is the document's to say.
                    let entry = state.hosts.get_mut(host)?.entries.get_mut(path)?;
                    entry.last_used = crate::now_ms();
                    let entry = entry.clone();
                    state.dirty.insert(host.to_string());
                    entry
                };
                self.schedule_flush();
                let file = match tokio::fs::File::open(disk.blob(&entry.sha256)).await {
                    Ok(file) => file,
                    Err(_) => {
                        self.drop_entry(host, path, &entry.sha256);
                        return None;
                    }
                };
                if !file.metadata().await.is_ok_and(|m| m.len() == entry.size) {
                    self.drop_entry(host, path, &entry.sha256);
                    return None;
                }
                Some(Hit::Disk {
                    file,
                    size: entry.size,
                    content_type: entry.content_type,
                })
            }
        }
    }

    fn contains(&self, host: &str, path: &str, tier: Tier) -> bool {
        let state = self.lock();
        match tier {
            Tier::Memory => state.memory.contains(host, path),
            Tier::Disk => state
                .hosts
                .get(host)
                .is_some_and(|index| index.entries.contains_key(path)),
        }
    }

    /// An entry whose content went missing (or is damaged): a miss from now.
    fn drop_entry(&self, host: &str, path: &str, sha256: &str) {
        tracing::warn!(target: TARGET, "the cached {path} of {host} is gone; fetching it again");
        let mut state = self.lock();
        let state = &mut *state;
        if let Some(index) = state.hosts.get_mut(host) {
            if index.entries.get(path).is_some_and(|e| e.sha256 == sha256) {
                index.entries.remove(path);
                state.dirty.insert(host.to_string());
            }
        }
        if let Some(disk) = self.inner.disk.as_ref() {
            for sha in index::unreferenced(&state.hosts, vec![sha256.to_string()]) {
                let _ = std::fs::remove_file(disk.blob(&sha));
            }
        }
    }

    /// Marks `(host, path)` as being fetched, or returns what wakes when the
    /// fetch under way is over.
    fn claim(&self, host: &str, path: &str) -> Result<Claim, watch::Receiver<()>> {
        let mut state = self.lock();
        let key = (host.to_string(), path.to_string());
        if let Some(filling) = state.filling.get(&key) {
            return Err(filling.clone());
        }
        let (done, filling) = watch::channel(());
        state.filling.insert(key, filling);
        Ok(Claim {
            cache: self.clone(),
            host: host.to_string(),
            path: path.to_string(),
            _done: done,
        })
    }

    // ---- The document -----------------------------------------------------

    fn page_of(&self, host: &str) -> Option<KeptPage> {
        self.lock().hosts.get(host)?.page.clone()
    }

    /// Whether the computer's page can be shown from the phone alone
    /// ([`Self::kept_page`] still checks the file).
    pub fn has_page(&self, host: &str) -> bool {
        let state = self.lock();
        state.hosts.get(host).is_some_and(|index| {
            index
                .page
                .as_ref()
                .is_some_and(|page| page.contract == crate::NATIVE_CONTRACT)
                && index.missing_assets().is_empty()
        })
    }

    /// The computer's `/mobile` document, when [`Self::has_page`].
    pub(crate) async fn kept_page(&self, host: &str) -> Option<Response<Body>> {
        if !self.has_page(host) {
            return None;
        }
        let kept = self.page_of(host)?;
        let path = self.inner.disk.as_ref()?.page(host);
        let page = tokio::fs::read(&path).await.unwrap_or_default();
        if sha256_hex(&page) != kept.sha256 {
            tracing::warn!(target: TARGET, "the kept document of {host} is damaged");
            self.forget_page(host);
            return None;
        }
        Some(
            Response::builder()
                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-cache")
                .header(header::CONTENT_LENGTH, page.len())
                .body(full(page))
                .expect("valid headers"),
        )
    }

    /// The computer's page is asked of the computer next time (the kept one
    /// did not load, or is not its page any more).
    pub fn forget_page(&self, host: &str) {
        {
            let mut state = self.lock();
            let state = &mut *state;
            let Some(index) = state.hosts.get_mut(host) else {
                return;
            };
            if index.page.take().is_none() {
                return;
            }
            state.dirty.insert(host.to_string());
            if let Some(disk) = self.inner.disk.as_ref() {
                let _ = std::fs::remove_file(disk.page(host));
            }
        }
        self.schedule_flush();
    }

    /// Writes the document down ([`Tier::Disk`] only); its index entry
    /// follows ([`Self::switch_build`]).
    fn keep_page(&self, host: &str, page: &[u8]) -> Option<KeptPage> {
        let disk = self.inner.disk.as_ref()?;
        let kept = KeptPage {
            sha256: sha256_hex(page),
            contract: crate::NATIVE_CONTRACT,
        };
        if self.page_of(host).as_ref() == Some(&kept) {
            return Some(kept);
        }
        match crate::secrets::write_private_atomically(&disk.page(host), page) {
            Ok(()) => Some(kept),
            Err(err) => {
                tracing::warn!(target: TARGET, "could not keep the document of {host}: {err}");
                None
            }
        }
    }

    // ---- Builds and pre-warming ------------------------------------------

    /// Reads the build of the `/mobile` document on its way to the page.
    pub(crate) fn watch_page(&self, fetcher: Fetcher, res: Response<Body>) -> Response<Body> {
        if res.status() != StatusCode::OK
            || res
                .extensions()
                .get::<super::forward::NotFromComputer>()
                .is_some()
            || !is_html(res.headers())
        {
            return res;
        }
        let Some(gzip) = gzip_encoded(res.headers()) else {
            return res;
        };
        let expected = res
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        let (parts, body) = res.into_parts();
        let start = PageTee {
            body: BodyDataStream::new(body),
            kept: Some(Vec::new()),
            expected,
            then: Some((self.clone(), fetcher, gzip)),
        };
        let tee = stream::unfold(Some(start), |tee| async move {
            let mut tee = tee?;
            match tee.body.next().await {
                Some(Ok(chunk)) => {
                    tee.keep(&chunk);
                    Some((Ok(Frame::data(chunk)), Some(tee)))
                }
                Some(Err(err)) => Some((Err(err), None)),
                None => {
                    tee.finish();
                    None
                }
            }
        });
        Response::from_parts(parts, BodyExt::boxed_unsync(StreamBody::new(tee)))
    }

    /// Back in the foreground, or the page shown from the phone: asks the
    /// computer for its `/mobile` document, and fetches the files of a build
    /// not seen before, so a reload of the page finds them.
    pub(crate) async fn prewarm(&self, fetcher: Fetcher) {
        self.fetch_build(fetcher, PREWARM_CONCURRENCY, |_, _| {}).await;
    }

    /// Before the computer's page is shown for the first time: its document
    /// and files, telling `progress` how many of how many are here. What
    /// cannot be fetched is left to the page.
    pub(crate) async fn download(
        &self,
        fetcher: Fetcher,
        progress: impl Fn(usize, usize) + Send + Sync,
    ) {
        self.fetch_build(fetcher, DOWNLOAD_CONCURRENCY, progress).await;
    }

    async fn fetch_build(
        &self,
        fetcher: Fetcher,
        concurrency: usize,
        progress: impl Fn(usize, usize) + Send + Sync,
    ) {
        if self.tier(&fetcher.target) != Tier::Disk
            && self.page_of(&fetcher.target.host_id).is_none()
        {
            return;
        }
        let fetched = match fetcher.get(PAGE_PATH, "text/html").await {
            Ok(fetched) => fetched,
            Err(err) => {
                tracing::debug!(target: TARGET, "no document to pre-warm from: {}", err.code);
                return;
            }
        };
        if fetched.status != StatusCode::OK || !is_html(&fetched.headers) {
            return;
        }
        let Some(gzip) = gzip_encoded(&fetched.headers) else {
            return;
        };
        let mut body = fetched.body;
        let mut page = Vec::new();
        while let Some(chunk) = body.next().await {
            let Ok(chunk) = chunk else { return };
            if page.len() + chunk.len() > MAX_PAGE_BYTES {
                return;
            }
            page.extend_from_slice(&chunk);
        }
        self.saw_page(fetcher, page, gzip, concurrency, progress).await;
    }

    async fn saw_page(
        &self,
        fetcher: Fetcher,
        body: Vec<u8>,
        gzip: bool,
        concurrency: usize,
        progress: impl Fn(usize, usize) + Send + Sync,
    ) {
        let page = if gzip {
            let mut out = Vec::new();
            let read = flate2::read::GzDecoder::new(body.as_slice())
                .take(MAX_PAGE_BYTES as u64 + 1)
                .read_to_end(&mut out);
            if let Err(err) = read {
                tracing::debug!(target: TARGET, "the document is not readable gzip: {err}");
                return;
            }
            if out.len() > MAX_PAGE_BYTES {
                return;
            }
            out
        } else {
            body
        };
        let host = fetcher.target.host_id.clone();
        if self.tier(&fetcher.target) != Tier::Disk {
            // The computer runs another build than the kept page: opening
            // with that one again would only have the person reload it.
            let differs = self
                .page_of(&host)
                .is_some_and(|kept| kept.sha256 != sha256_hex(&page));
            if differs {
                self.forget_page(&host);
            }
            return;
        }
        let scan = html::scan(&page);
        // Off the runtime's threads: a write of a few dozen kilobytes.
        let kept = {
            let (cache, host) = (self.clone(), host.clone());
            tokio::task::spawn_blocking(move || cache.keep_page(&host, &page))
                .await
                .ok()
                .flatten()
        };
        let missing = self.switch_build(&host, &scan, kept);
        if missing.is_empty() {
            return;
        }
        tracing::info!(
            target: TARGET,
            "{host} runs build {}: fetching {} of its {} files ahead",
            scan.build_id,
            missing.len(),
            scan.assets.len()
        );
        let fetcher = &fetcher;
        let total = scan.assets.len();
        let here = AtomicUsize::new(total.saturating_sub(missing.len()));
        progress(here.load(Ordering::Relaxed), total);
        let (here, progress) = (&here, &progress);
        stream::iter(missing)
            .for_each_concurrent(concurrency, |path| async move {
                self.prefetch(fetcher, path).await;
                progress(here.fetch_add(1, Ordering::Relaxed) + 1, total);
            })
            .await;
    }

    /// Notes the computer's build, its document and the files that
    /// references (only those are kept from eviction). The files cached
    /// already are marked as the build's own; the others are returned to
    /// fetch ahead (also those an earlier try did not get).
    fn switch_build(&self, host: &str, scan: &PageScan, page: Option<KeptPage>) -> Vec<String> {
        let missing = {
            let mut state = self.lock();
            let state = &mut *state;
            if state.removed.contains(host) {
                // Written while the computer was being removed.
                if let Some(disk) = self.inner.disk.as_ref() {
                    let _ = std::fs::remove_file(disk.page(host));
                }
                return Vec::new();
            }
            let host_index = state.hosts.entry(host.to_string()).or_default();
            if host_index.page == page
                && host_index.current_build.as_deref() == Some(scan.build_id.as_str())
            {
                return host_index.missing_assets();
            }
            host_index.page = page;
            host_index.current_build = Some(scan.build_id.clone());
            host_index.current_assets = scan.assets.iter().cloned().collect();
            let mut missing = Vec::new();
            for path in &scan.assets {
                match host_index.entries.get_mut(path) {
                    Some(entry) => {
                        entry.add_build(&scan.build_id);
                    }
                    None => missing.push(path.clone()),
                }
            }
            state.dirty.insert(host.to_string());
            missing
        };
        self.schedule_flush();
        missing
    }

    async fn prefetch(&self, fetcher: &Fetcher, path: String) {
        let host = fetcher.target.host_id.as_str();
        let tier = self.tier(&fetcher.target);
        let mut waited = false;
        let claim = loop {
            if self.contains(host, &path, tier) {
                return;
            }
            match self.claim(host, &path) {
                Ok(claim) => break claim,
                // The page (or an earlier look at the document) is at it.
                Err(mut filling) if !waited => {
                    waited = true;
                    let _ = tokio::time::timeout(WAIT_FOR_FILL, filling.changed()).await;
                }
                Err(_) => return,
            }
        };
        let fetched = match fetcher.get(&path, "*/*").await {
            Ok(fetched) => fetched,
            Err(_) => return,
        };
        let Some(storable) = Storable::of(&fetched) else {
            tracing::debug!(target: TARGET, "not fetching {path} of {host} ahead: {}", fetched.status);
            return;
        };
        self.clone()
            .fill(claim, tier, storable, fetched.body, None)
            .await;
    }

    // ---- Computers ---------------------------------------------------------

    /// Forgets a removed computer: its index, its files in memory, and the
    /// content no other computer's index references.
    pub async fn remove_host(&self, host_id: &str) {
        let cache = self.clone();
        let host = host_id.to_string();
        let _ = tokio::task::spawn_blocking(move || cache.remove_host_now(&host)).await;
    }

    fn remove_host_now(&self, host: &str) {
        // Before the state: a flush under way must not write the index back.
        let _serial = lock(&self.inner.flush_lock);
        let mut state = self.lock();
        let state = &mut *state;
        state.removed.insert(host.to_string());
        state.dirty.remove(host);
        state.memory.remove_host(host);
        let removed = state.hosts.remove(host);
        let Some(disk) = self.inner.disk.as_ref() else {
            return;
        };
        if is_host_id(host) {
            let _ = std::fs::remove_file(disk.index(host));
            let _ = std::fs::remove_file(disk.page(host));
        }
        let hashes: Vec<String> = removed
            .map(|index| index.entries.into_values().map(|e| e.sha256).collect())
            .unwrap_or_default();
        let unreferenced = index::unreferenced(&state.hosts, hashes);
        for sha in &unreferenced {
            let _ = std::fs::remove_file(disk.blob(sha));
        }
        tracing::info!(
            target: TARGET,
            "forgot the static files of {host}: {} files removed from the store",
            unreferenced.len()
        );
    }

    /// Forgets the computers not in `known` (removed while a removal could
    /// not finish).
    pub async fn retain_hosts(&self, known: &[String]) {
        let stale: Vec<String> = self
            .lock()
            .hosts
            .keys()
            .filter(|host| !known.contains(host))
            .cloned()
            .collect();
        for host in stale {
            self.remove_host(&host).await;
        }
    }

    // ---- Writing the indexes ----------------------------------------------

    fn schedule_flush(&self) {
        if self.inner.disk.is_none() || self.inner.flush_scheduled.swap(true, Ordering::SeqCst) {
            return;
        }
        let cache = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(FLUSH_DELAY).await;
            cache.flush().await;
        });
    }

    /// Writes the indexes changed since they were last written (the app is
    /// going to the background, where it may be ended).
    pub async fn flush(&self) {
        let cache = self.clone();
        let _ = tokio::task::spawn_blocking(move || cache.flush_now()).await;
    }

    fn flush_now(&self) {
        let Some(disk) = self.inner.disk.as_ref() else {
            return;
        };
        let _serial = lock(&self.inner.flush_lock);
        self.inner.flush_scheduled.store(false, Ordering::SeqCst);
        let changed: Vec<(String, HostIndex)> = {
            let mut state = self.lock();
            let names: Vec<String> = state.dirty.drain().collect();
            names
                .into_iter()
                .filter_map(|host| state.hosts.get(&host).cloned().map(|index| (host, index)))
                .collect()
        };
        for (host, host_index) in changed {
            if !is_host_id(&host) {
                continue;
            }
            if let Err(err) = index::save(&disk.index(&host), &host_index) {
                tracing::warn!(target: TARGET, "could not write the index of {host}: {err}");
                self.lock().dirty.insert(host);
            }
        }
    }
}

/// The `/mobile` document on its way to the page, and a copy of it.
struct PageTee {
    body: BodyDataStream<Body>,
    /// `None` once it is too long to read.
    kept: Option<Vec<u8>>,
    /// `Content-Length`: the WebView's connection does not ask for more
    /// once it has that much, so the end is never seen as such.
    expected: Option<u64>,
    then: Option<(StaticCache, Fetcher, bool)>,
}

impl PageTee {
    fn keep(&mut self, chunk: &[u8]) {
        let Some(kept) = self.kept.as_mut() else {
            return;
        };
        if kept.len() + chunk.len() > MAX_PAGE_BYTES {
            self.kept = None;
            return;
        }
        kept.extend_from_slice(chunk);
        let len = kept.len() as u64;
        match self.expected {
            Some(expected) if len == expected => self.finish(),
            Some(expected) if len > expected => self.kept = None,
            _ => {}
        }
    }

    /// The whole document is here: its build is read in the background.
    fn finish(&mut self) {
        let (Some(page), Some((cache, fetcher, gzip))) = (self.kept.take(), self.then.take())
        else {
            return;
        };
        tokio::spawn(async move {
            cache
                .saw_page(fetcher, page, gzip, PREWARM_CONCURRENCY, |_, _| {})
                .await
        });
    }
}

/// A fetch into the cache under way; dropping it wakes the requests that
/// wait for it.
struct Claim {
    cache: StaticCache,
    host: String,
    path: String,
    _done: watch::Sender<()>,
}

impl Drop for Claim {
    fn drop(&mut self) {
        let key = (
            std::mem::take(&mut self.host),
            std::mem::take(&mut self.path),
        );
        self.cache.lock().filling.remove(&key);
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn is_html(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().to_ascii_lowercase().starts_with("text/html"))
}

/// `Some(true)` for gzip, `Some(false)` for none; `None` for an encoding
/// the cache does not read.
fn gzip_encoded(headers: &HeaderMap) -> Option<bool> {
    let Some(value) = headers.get(header::CONTENT_ENCODING) else {
        return Some(false);
    };
    match value.to_str().ok()?.trim().to_ascii_lowercase().as_str() {
        "" | "identity" => Some(false),
        "gzip" | "x-gzip" => Some(true),
        _ => None,
    }
}

enum Hit {
    Disk {
        file: tokio::fs::File,
        size: u64,
        content_type: String,
    },
    Memory {
        body: Bytes,
        content_type: String,
    },
}

impl Hit {
    fn into_response(self, secure: bool) -> Response<Body> {
        match self {
            Self::Disk {
                file,
                size,
                content_type,
            } => asset_response(&content_type, Some(size), secure, file_body(file)),
            Self::Memory { body, content_type } => {
                let length = body.len() as u64;
                asset_response(&content_type, Some(length), secure, full(body))
            }
        }
    }
}

fn file_body(file: tokio::fs::File) -> Body {
    let chunks = stream::unfold(Some(file), |file| async move {
        let mut file = file?;
        let mut buf = vec![0u8; READ_CHUNK];
        match file.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(Frame::data(Bytes::from(buf))), Some(file)))
            }
            Err(err) => Some((Err(Box::new(err) as BoxError), None)),
        }
    });
    BodyExt::boxed_unsync(StreamBody::new(chunks))
}

/// A static file as the cache answers it: decoded, with a year's freshness
/// on a trustworthy route and none on a plain-HTTP one.
fn asset_response(
    content_type: &str,
    length: Option<u64>,
    secure: bool,
    body: Body,
) -> Response<Body> {
    let content_type = HeaderValue::from_str(content_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(
            header::CACHE_CONTROL,
            if secure { IMMUTABLE } else { "no-store" },
        );
    if let Some(length) = length {
        builder = builder.header(header::CONTENT_LENGTH, length);
    }
    builder.body(body).expect("valid headers")
}

/// The computer's answer as it is (an error, a file not to keep).
fn passthrough(fetched: Fetched, secure: bool) -> Response<Body> {
    let mut builder = Response::builder().status(fetched.status);
    if let Some(out) = builder.headers_mut() {
        *out = fetched.headers;
        if !secure {
            out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        }
    }
    let body = fetched.body.map_ok(Frame::data);
    builder
        .body(BodyExt::boxed_unsync(StreamBody::new(body)))
        .unwrap_or_else(|_| Response::new(full("")))
}

/// The document is read whole and plain or gzipped (its build is read from
/// it), and not revalidated: a `304` would say nothing of the build. It is
/// about 11 KB gzipped.
pub(crate) fn ask_for_whole_page(headers: &mut HeaderMap) {
    for name in [
        header::IF_NONE_MATCH,
        header::IF_MODIFIED_SINCE,
        header::IF_RANGE,
        header::RANGE,
    ] {
        headers.remove(name);
    }
    headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
}

#[cfg(test)]
impl StaticCache {
    pub(super) fn trust_plain_http(&self) {
        self.inner.trust_plain_http.store(true, Ordering::SeqCst);
    }

    pub(super) fn set_max_file(&self, bytes: u64) {
        self.inner.max_file.store(bytes, Ordering::SeqCst);
    }

    /// Files in the content store.
    pub(super) fn blob_count(&self) -> usize {
        let Some(disk) = self.inner.disk.as_ref() else {
            return 0;
        };
        walk_files(&disk.root.join("blobs"))
    }

    /// Every file under the cache directory.
    pub(super) fn file_count(&self) -> usize {
        self.inner
            .disk
            .as_ref()
            .map_or(0, |disk| walk_files(&disk.root))
    }

    pub(super) fn has(&self, host: &str, path: &str) -> bool {
        self.contains(host, path, Tier::Disk) || self.contains(host, path, Tier::Memory)
    }

    pub(super) fn current_build(&self, host: &str) -> Option<String> {
        self.lock().hosts.get(host)?.current_build.clone()
    }
}

#[cfg(test)]
fn walk_files(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|items| {
            items
                .flatten()
                .map(|item| {
                    let path = item.path();
                    if path.is_dir() {
                        walk_files(&path)
                    } else {
                        1
                    }
                })
                .sum()
        })
        .unwrap_or(0)
}
