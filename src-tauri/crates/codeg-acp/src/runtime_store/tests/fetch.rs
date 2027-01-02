//! Downloads against a local HTTP server that breaks off, forgets and changes
//! its files, and what an install makes of each.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::runtime_store::install::{download_verified, InstallLog};
use crate::runtime_store::vendor::{Artifact, ArtifactKind};

const NO_WAITS: [Duration; 3] = [Duration::ZERO; 3];
const FILE: &[u8] = b"0123456789abcdef";
const MIB: usize = 1024 * 1024;

/// What the server says and sends before it closes the connection.
#[derive(Clone)]
struct Answer {
    head: String,
    body: Vec<u8>,
}

/// `length` is what the answer claims to be long, `body` what is sent of it.
fn answer(status: &str, headers: &[(&str, &str)], length: usize, body: &[u8]) -> Answer {
    let mut head = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    head.push_str(&format!("Content-Length: {length}\r\n"));
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    Answer {
        head,
        body: body.to_vec(),
    }
}

fn whole(body: &[u8]) -> Answer {
    answer("200 OK", &[], body.len(), body)
}

/// Gives one answer per connection, in order, and keeps the requests.
struct Server {
    base: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Server {
    async fn start(answers: Vec<Answer>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        tokio::spawn(async move {
            let mut answers = answers.into_iter();
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = Vec::new();
                let mut buffer = [0_u8; 4096];
                while !request.windows(4).any(|end| end == b"\r\n\r\n") {
                    match socket.read(&mut buffer).await {
                        Ok(read) if read > 0 => request.extend_from_slice(&buffer[..read]),
                        _ => break,
                    }
                }
                let request = String::from_utf8_lossy(&request).to_lowercase();
                seen.lock().unwrap().push(request);
                // More requests than the test expects end at once.
                let Answer { head, body } = answers
                    .next()
                    .unwrap_or_else(|| answer("410 Gone", &[], 0, b""));
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&body).await;
                let _ = socket.shutdown().await;
            }
        });
        Self { base, requests }
    }

    fn url(&self) -> String {
        format!("{}/claude", self.base)
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    /// The `Range` of each request.
    fn ranges(&self) -> Vec<Option<String>> {
        self.requests()
            .iter()
            .map(|request| header(request, "range"))
            .collect()
    }
}

fn header(request: &str, name: &str) -> Option<String> {
    request
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{name}: ")))
        .map(str::to_owned)
}

fn range(from: usize) -> Option<String> {
    Some(format!("bytes={from}-"))
}

fn dest() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("claude");
    (dir, dest)
}

async fn fetch(server: &Server, dest: &Path, size: usize) -> Result<Downloaded, FetchError> {
    HttpFetch::with_waits(&NO_WAITS)
        .download(&server.url(), dest, Some(size as u64), &|_: Transfer| {})
        .await
}

fn artifact(url: String, fallback_url: Option<String>) -> Artifact {
    Artifact {
        version: "2.1.400".to_owned(),
        url,
        fallback_url,
        sha256: sha256_bytes(FILE),
        size: Some(FILE.len() as u64),
        kind: ArtifactKind::Binary,
        file_name: "claude".to_owned(),
    }
}

async fn verified(
    fetch: &dyn Fetch,
    artifact: &Artifact,
    dest: &Path,
) -> Result<(), StoreError> {
    let compat = TestCompat::default();
    let progress = no_progress();
    let ctx = InstallContext {
        fetch,
        compat: &compat,
        platform: linux_x64(),
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    download_verified(artifact, dest, &ctx, &mut InstallLog::default()).await
}

#[tokio::test]
async fn a_dropped_download_resumes_where_it_stopped() {
    let v1 = [("ETag", "\"v1\"")];
    let rest = [("ETag", "\"v1\""), ("Content-Range", "bytes 6-15/16")];
    let server = Server::start(vec![
        answer("200 OK", &v1, FILE.len(), &FILE[..6]),
        answer("206 Partial Content", &rest, 10, &FILE[6..]),
    ])
    .await;
    let (_dir, dest) = dest();
    let seen = Mutex::new(Vec::new());
    let downloaded = HttpFetch::with_waits(&NO_WAITS)
        .download(&server.url(), &dest, None, &|at: Transfer| {
            seen.lock().unwrap().push(at)
        })
        .await
        .unwrap();
    assert_eq!(
        downloaded,
        Downloaded {
            size: 16,
            resumed: true
        }
    );
    assert_eq!(std::fs::read(&dest).unwrap(), FILE);
    assert_eq!(server.ranges(), vec![None, range(6)]);
    let requests = server.requests();
    assert_eq!(header(&requests[1], "if-range").as_deref(), Some("\"v1\""));
    for request in &requests {
        assert_eq!(header(request, "accept-encoding").as_deref(), Some("identity"));
    }
    // Meanwhile it said that it is trying again, and what it has.
    assert!(seen.lock().unwrap().contains(&Transfer {
        done: 6,
        total: Some(16),
        retrying: true
    }));
}

#[tokio::test]
async fn a_server_without_range_restarts() {
    // No name for the version of the file, or one that promises no more than
    // the same page: nothing to go on from.
    for tag in [None, Some(("ETag", "W/\"v1\""))] {
        let headers: Vec<(&str, &str)> = tag.into_iter().collect();
        let server = Server::start(vec![
            answer("200 OK", &headers, FILE.len(), &FILE[..6]),
            whole(FILE),
        ])
        .await;
        let (_dir, dest) = dest();
        let downloaded = fetch(&server, &dest, FILE.len()).await.unwrap();
        assert!(!downloaded.resumed);
        assert_eq!(std::fs::read(&dest).unwrap(), FILE);
        assert_eq!(server.ranges(), vec![None, None]);
    }
}

#[tokio::test]
async fn a_changed_file_restarts() {
    let changed = b"fedcba9876543210";
    let v1 = [("ETag", "\"v1\"")];
    let server = Server::start(vec![
        answer("200 OK", &v1, FILE.len(), &FILE[..6]),
        // Another version than `If-Range` names: all of it.
        whole(changed),
    ])
    .await;
    let (_dir, dest) = dest();
    let downloaded = fetch(&server, &dest, changed.len()).await.unwrap();
    assert!(!downloaded.resumed);
    assert_eq!(std::fs::read(&dest).unwrap(), changed);
    assert_eq!(server.ranges(), vec![None, range(6)]);
}

#[tokio::test]
async fn a_range_that_does_not_fit_is_not_appended() {
    let v1 = [("ETag", "\"v1\"")];
    let other = [("Content-Range", "bytes 0-15/16")];
    let server = Server::start(vec![
        answer("200 OK", &v1, FILE.len(), &FILE[..6]),
        answer("206 Partial Content", &other, FILE.len(), FILE),
        whole(FILE),
    ])
    .await;
    let (_dir, dest) = dest();
    fetch(&server, &dest, FILE.len()).await.unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), FILE);
    assert_eq!(server.ranges(), vec![None, range(6), None]);
}

#[tokio::test]
async fn a_refused_range_starts_over_once() {
    let v1 = [("ETag", "\"v1\"")];
    let cut = answer("200 OK", &v1, FILE.len(), &FILE[..6]);
    let refused = answer("416 Range Not Satisfiable", &[], 0, b"");
    let server = Server::start(vec![cut.clone(), refused.clone(), cut, refused]).await;
    let (_dir, dest) = dest();
    let err = fetch(&server, &dest, FILE.len()).await.unwrap_err();
    assert!(matches!(err, FetchError::Status { status: 416, .. }), "{err}");
    assert_eq!(server.ranges(), vec![None, range(6), None, range(6)]);
}

#[tokio::test]
async fn a_file_that_ends_early_is_tried_again() {
    // Complete by its own account, but shorter than the release says.
    let server = Server::start(vec![whole(&FILE[..6]), whole(FILE)]).await;
    let (_dir, dest) = dest();
    fetch(&server, &dest, FILE.len()).await.unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), FILE);
}

#[tokio::test]
async fn a_resumed_file_with_a_wrong_hash_restarts_once() {
    let v1 = [("ETag", "\"v1\"")];
    let rest = [("Content-Range", "bytes 6-15/16")];
    let mixed = || {
        vec![
            answer("200 OK", &v1, FILE.len(), b"xxxxxx"),
            answer("206 Partial Content", &rest, 10, &FILE[6..]),
        ]
    };
    let fetch = HttpFetch::with_waits(&NO_WAITS);
    let (_dir, dest) = dest();

    let mut answers = mixed();
    answers.push(whole(FILE));
    let server = Server::start(answers).await;
    verified(&fetch, &artifact(server.url(), None), &dest)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), FILE);
    assert_eq!(server.ranges(), vec![None, range(6), None]);

    // Once: a file that is wrong in one piece is wrong.
    let mut answers = mixed();
    answers.extend(mixed());
    let server = Server::start(answers).await;
    let err = verified(&fetch, &artifact(server.url(), None), &dest)
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Checksum { .. }), "{err}");
    assert_eq!(server.requests().len(), 4);

    let server = Server::start(vec![whole(&[b'x'; 16]), whole(FILE)]).await;
    let err = verified(&fetch, &artifact(server.url(), None), &dest)
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Checksum { .. }), "{err}");
    assert_eq!(server.requests().len(), 1);
}

/// A disk that can't take the file.
#[derive(Default)]
struct FullDisk {
    requests: Mutex<Vec<String>>,
}

#[async_trait]
impl Fetch for FullDisk {
    async fn get(&self, url: &str, _limit: u64) -> Result<Vec<u8>, FetchError> {
        Err(FetchError::Status {
            url: url.to_owned(),
            status: 404,
        })
    }

    async fn download(
        &self,
        url: &str,
        dest: &Path,
        _size: Option<u64>,
        _progress: &(dyn Fn(Transfer) + Send + Sync),
    ) -> Result<Downloaded, FetchError> {
        self.requests.lock().unwrap().push(url.to_owned());
        Err(FetchError::Io {
            path: dest.to_path_buf(),
            source: std::io::Error::other("no space left on device"),
        })
    }
}

#[tokio::test]
async fn disk_full_stops_without_fallback() {
    let fetch = FullDisk::default();
    let (_dir, dest) = dest();
    let artifact = artifact("first".to_owned(), Some("second".to_owned()));
    let err = verified(&fetch, &artifact, &dest).await.unwrap_err();
    assert!(err.to_string().contains("no space left on device"), "{err}");
    assert_eq!(*fetch.requests.lock().unwrap(), vec!["first"]);
}

#[tokio::test]
async fn not_found_goes_straight_to_the_fallback() {
    let fetch = HttpFetch::with_waits(&NO_WAITS);
    for status in ["401 Unauthorized", "403 Forbidden", "404 Not Found", "410 Gone"] {
        let server = Server::start(vec![answer(status, &[], 0, b""), whole(FILE)]).await;
        let (_dir, dest) = dest();
        let artifact = artifact(
            format!("{}/first", server.base),
            Some(format!("{}/second", server.base)),
        );
        verified(&fetch, &artifact, &dest).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), FILE);
        let requests = server.requests();
        assert_eq!(requests.len(), 2, "{status}");
        assert!(requests[0].starts_with("get /first "), "{status}");
        assert!(requests[1].starts_with("get /second "), "{status}");
    }
}

#[tokio::test]
async fn a_busy_server_is_asked_again_before_the_fallback() {
    let busy = answer("503 Service Unavailable", &[("Retry-After", "0")], 0, b"");
    let server = Server::start(vec![busy, whole(FILE)]).await;
    let (_dir, dest) = dest();
    let artifact = artifact(
        format!("{}/first", server.base),
        Some(format!("{}/second", server.base)),
    );
    verified(&HttpFetch::with_waits(&NO_WAITS), &artifact, &dest)
        .await
        .unwrap();
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].starts_with("get /first "));
}

#[tokio::test]
async fn failing_at_the_same_offset_gives_up() {
    // Far enough each time to look like progress, but never further.
    let cut = answer("200 OK", &[], 3 * MIB, &vec![0; 2 * MIB]);
    let server = Server::start(vec![cut; 8]).await;
    let (_dir, dest) = dest();
    let err = fetch(&server, &dest, 3 * MIB).await.unwrap_err();
    assert!(matches!(err, FetchError::Network { .. }), "{err}");
    assert_eq!(server.requests().len(), 1 + NO_WAITS.len());
}

#[tokio::test]
async fn a_line_that_keeps_breaking_but_moves_on_finishes() {
    let parts = 6;
    let body: Vec<u8> = (0..parts * MIB).map(|at| (at / 1000) as u8).collect();
    let answers = (0..parts)
        .map(|part| {
            let from = part * MIB;
            let span = format!("bytes {from}-{}/{}", body.len() - 1, body.len());
            let headers = [("ETag", "\"v1\""), ("Content-Range", span.as_str())];
            let status = if part == 0 { "200 OK" } else { "206 Partial Content" };
            answer(status, &headers, body.len() - from, &body[from..from + MIB])
        })
        .collect();
    let server = Server::start(answers).await;
    let (_dir, dest) = dest();
    let downloaded = fetch(&server, &dest, body.len()).await.unwrap();
    assert!(downloaded.resumed);
    assert!(std::fs::read(&dest).unwrap() == body);
    assert_eq!(server.requests().len(), parts);
}

#[tokio::test]
async fn an_unreachable_server_is_named_with_the_reason() {
    // Bound and dropped: nothing listens there.
    let port = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = format!("http://127.0.0.1:{port}/claude");
    let err = HttpFetch::default().get(&url, 10).await.unwrap_err();
    assert!(matches!(err, FetchError::Network { .. }), "{err}");
    let message = err.to_string();
    // Not just "error sending request": what the system said is at the end.
    assert!(message.contains(&url), "{message}");
    assert!(message.contains("os error"), "{message}");
}
