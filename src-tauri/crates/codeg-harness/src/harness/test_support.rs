//! A stand-in for the SpaceRing Harness catalog on loopback, and the
//! package helpers its tests share (plan deltas D19). Built for this
//! crate's tests and, with the `test-utils` feature, for other crates'
//! (SRN source I1, the fixtures FX, root crate tests).
//!
//! Moved here from `harness::skills::tests` unchanged in behavior; that
//! module re-exports everything for the tests that import it from there.
//!
//! - [`Site`]: an HTTP server on `127.0.0.1:0` answering `/items/{ref}`,
//!   `/config`, `/items/{ref}/versions/{n}`, `POST /resolve` and any blob by
//!   path from its [`Catalog`]. One item per site.
//! - [`harness_at`] / [`harness_factory`]: a `Harness` pointed at a site,
//!   with its own cache directory and 429 pause (so tests do not share
//!   them); other crates cannot build one otherwise (its fields are
//!   private).
//! - [`file`], [`sha`], [`zip_of`], [`listing`]: packages and their
//!   install-info listing; [`drain`]: the events a test emitter saw.
//!
//! Test scaffolding: `unwrap` and `expect` are fine here.

use std::collections::BTreeMap;
use std::io::{self, Write as _};
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::extract::Request;
use axum::http::{header, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::cache::Cache;
use super::client::{Backoff, Limits};
use super::extensions::HarnessFactory;
use super::{Harness, Origin};
use crate::web::event_bridge::WebEvent;

/// The item a [`Catalog`] serves when its `item` is `None`: its id.
pub const DEFAULT_ITEM_ID: &str = "0199b0aa-0000-7000-8000-0000000000bb";

/// The item a [`Catalog`] serves when its `item` is `None`: its ref.
pub const DEFAULT_ITEM_REF: &str = "acme.dev/pdf";

// ─── The package ────────────────────────────────────────────────────────

/// One file of a package.
#[derive(Debug, Clone)]
pub struct File {
    pub path: String,
    pub bytes: Vec<u8>,
    pub executable: bool,
}

/// A text file.
pub fn file(path: &str, text: &str, executable: bool) -> File {
    File {
        path: path.to_string(),
        bytes: text.as_bytes().to_vec(),
        executable,
    }
}

/// SHA-256, lowercase hex.
pub fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// The files as one zip (execute bits as Unix permissions).
pub fn zip_of(files: &[File]) -> Vec<u8> {
    let mut out = io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut out);
        for file in files {
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .unix_permissions(if file.executable { 0o755 } else { 0o644 });
            zip.start_file(file.path.as_str(), options).unwrap();
            zip.write_all(&file.bytes).unwrap();
        }
        zip.finish().unwrap();
    }
    out.into_inner()
}

/// `InstallInfo.files` for the files.
pub fn listing(files: &[File]) -> Value {
    Value::Array(
        files
            .iter()
            .map(|file| {
                json!({ "path": file.path, "sha256": sha(&file.bytes),
                        "size": file.bytes.len(), "executable": file.executable })
            })
            .collect(),
    )
}

// ─── The stand-in ───────────────────────────────────────────────────────

/// What the stand-in serves. The plugin install's tests use it too, for an
/// item of their own (`item`).
#[derive(Default)]
pub struct Catalog {
    /// The item served, `(ref, id)`; [`DEFAULT_ITEM_REF`] /
    /// [`DEFAULT_ITEM_ID`] when `None`.
    pub item: Option<(String, String)>,
    pub latest: u64,
    pub versions: BTreeMap<u64, Value>,
    pub resolved: BTreeMap<u64, Value>,
    /// Files served as they are, by path (archives here, the source's files
    /// on the raw host).
    pub blobs: BTreeMap<String, Vec<u8>>,
    pub config: Value,
    pub seen: Vec<(Method, String)>,
    /// Run once, when `/resolve` is next asked.
    pub on_resolve: Option<Box<dyn FnOnce() + Send>>,
    /// Answer `/resolve` as a site that does not serve it: 404, with a
    /// missing item's body.
    pub resolve_missing: bool,
}

fn json_reply(value: &Value) -> Response {
    (
        [(header::CONTENT_TYPE, "application/json")],
        value.to_string(),
    )
        .into_response()
}

fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        json_reply(&json!({ "error": "not_found" })),
    )
        .into_response()
}

fn answer(catalog: &Mutex<Catalog>, method: Method, path: &str, body: &[u8]) -> Response {
    let mut catalog = catalog.lock().unwrap();
    catalog.seen.push((method.clone(), path.to_string()));
    if let Some(bytes) = catalog.blobs.get(path) {
        return (
            [(header::CONTENT_TYPE, "application/octet-stream")],
            bytes.clone(),
        )
            .into_response();
    }
    let (item_ref, item_id) = catalog
        .item
        .clone()
        .unwrap_or_else(|| (DEFAULT_ITEM_REF.to_string(), DEFAULT_ITEM_ID.to_string()));
    let item = format!("/api/harness/v1/items/{item_ref}");
    if path == item {
        return json_reply(
            &json!({ "id": item_id, "ref": item_ref, "latest": { "revision": catalog.latest } }),
        );
    }
    if path == "/api/harness/v1/config" {
        return json_reply(&catalog.config);
    }
    if let Some(revision) = path
        .strip_prefix(&format!("{item}/versions/"))
        .and_then(|rest| rest.parse::<u64>().ok())
    {
        return match catalog.versions.get(&revision) {
            Some(version) => json_reply(version),
            None => not_found(),
        };
    }
    if path == "/api/harness/v1/resolve" && method == Method::POST {
        if let Some(meanwhile) = catalog.on_resolve.take() {
            meanwhile();
        }
        if catalog.resolve_missing {
            return not_found();
        }
        let asked: Value = serde_json::from_slice(body).unwrap();
        let items: Vec<Value> = asked["installed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|asked| {
                let revision = asked["revision"].as_u64().unwrap();
                let mut item = catalog
                    .resolved
                    .get(&revision)
                    .cloned()
                    .unwrap_or_else(|| json!({ "status": "unavailable" }));
                item["id"] = asked["id"].clone();
                item
            })
            .collect();
        return json_reply(&json!({ "items": items }));
    }
    not_found()
}

/// The stand-in server. Stops when dropped.
pub struct Site {
    pub origin: String,
    pub catalog: Arc<Mutex<Catalog>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Site {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Site {
    /// Starts a site on `127.0.0.1:0` serving an empty catalog.
    pub async fn start() -> Self {
        let catalog: Arc<Mutex<Catalog>> = Arc::new(Mutex::new(Catalog {
            config: json!({}),
            ..Catalog::default()
        }));
        let app = axum::Router::new().fallback({
            let catalog = catalog.clone();
            move |request: Request| {
                let catalog = catalog.clone();
                async move {
                    let (parts, body) = request.into_parts();
                    let body = axum::body::to_bytes(body, usize::MAX)
                        .await
                        .unwrap_or_default();
                    answer(&catalog, parts.method, parts.uri.path(), &body)
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            origin,
            catalog,
            task,
        }
    }

    /// Every request seen, in order.
    pub fn seen(&self) -> Vec<(Method, String)> {
        self.catalog.lock().unwrap().seen.clone()
    }
}

/// A `Harness` pointed at `origin` (a [`Site`]'s), with its cache under
/// `data_dir` and a 429 pause of its own.
pub fn harness_at(origin: &str, data_dir: &Path) -> Harness {
    Harness {
        enabled: true,
        origin: Origin::parse(origin).expect("a loopback origin"),
        cache: Cache::in_data_dir(data_dir),
        limits: Limits::default(),
        backoff: Box::leak(Box::new(Backoff::default())),
    }
}

/// A factory of [`harness_at`] for the extension installer and the SRN
/// source. Every call shares one 429 pause.
pub fn harness_factory(origin: &str, data_dir: &Path) -> HarnessFactory {
    let origin = Origin::parse(origin).expect("a loopback origin");
    let data_dir = data_dir.to_path_buf();
    let backoff: &'static Backoff = Box::leak(Box::new(Backoff::default()));
    Arc::new(move || Harness {
        enabled: true,
        origin: origin.clone(),
        cache: Cache::in_data_dir(&data_dir),
        limits: Limits::default(),
        backoff,
    })
}

/// The events a test emitter's broadcaster saw: `(channel, payload)`.
pub fn drain(events: &mut tokio::sync::broadcast::Receiver<WebEvent>) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    while let Ok(event) = events.try_recv() {
        out.push((event.channel, (*event.payload).clone()));
    }
    out
}
