use std::fs;
use std::sync::atomic::AtomicUsize;

use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::web::event_bridge::{WebEvent, WebEventBroadcaster};

const SIZE: usize = 200_000;

/// What a server does with a request for a model.
enum Reply {
    /// The bytes asked for.
    Range,
    /// The bytes asked for, but the connection ends after so many.
    RangeCut(usize),
    /// The bytes asked for, but after so many nothing more comes.
    RangeHang(usize),
    /// The file from its beginning, whatever was asked for, cut after so many.
    WholeCut(usize),
    Status(u16),
    /// Of the file's length, but not the file.
    Garbage,
}

/// The files, laid out like Hugging Face. Requests for the voice activity
/// model are always answered; the others get what `reply` says to the n-th.
struct Server {
    base: String,
    /// The first byte each request for a model asked for.
    asked: Arc<Mutex<Vec<u64>>>,
}

impl Server {
    async fn start(reply: impl Fn(usize) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (log, reply) = (asked.clone(), Arc::new(reply));
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (log, reply) = (log.clone(), reply.clone());
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    while !head.ends_with(b"\r\n\r\n") {
                        head.push(stream.read_u8().await.unwrap());
                    }
                    let head = String::from_utf8(head).unwrap().to_lowercase();
                    let from: u64 = head
                        .split_once("range: bytes=")
                        .and_then(|(_, rest)| rest.split_once('-'))
                        .map(|(from, _)| from.parse().unwrap())
                        .unwrap();
                    let (file, what) = if head.contains("vad.gguf") {
                        (vad_bytes(), Reply::Range)
                    } else {
                        let nth = {
                            let mut log = lock(&log);
                            log.push(from);
                            log.len() - 1
                        };
                        (model_bytes(), reply(nth))
                    };
                    answer(&mut stream, &file, from as usize, what).await;
                });
            }
        });
        Self { base, asked }
    }

    fn asked(&self) -> Vec<u64> {
        lock(&self.asked).clone()
    }
}

async fn answer(stream: &mut tokio::net::TcpStream, file: &[u8], from: usize, what: Reply) {
    let size = file.len();
    let partial = |body: &[u8]| {
        format!(
            "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nContent-Length: {}\r\nContent-Range: bytes {from}-{}/{size}\r\n\r\n",
            body.len(),
            size - 1
        )
    };
    let whole = format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {size}\r\n\r\n");
    let garbage = vec![b'x'; size];
    let (head, body, hang) = match what {
        Reply::Range => (partial(&file[from..]), &file[from..], false),
        Reply::RangeCut(n) => (partial(&file[from..]), &file[from..][..n], false),
        Reply::RangeHang(n) => (partial(&file[from..]), &file[from..][..n], true),
        Reply::WholeCut(n) => (whole, &file[..n], false),
        Reply::Garbage => (whole, &garbage[..], false),
        Reply::Status(code) => (
            format!("HTTP/1.1 {code} No\r\nConnection: close\r\nContent-Length: 4\r\n\r\n"),
            &b"none"[..],
            false,
        ),
    };
    // The other side may be gone already.
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body).await;
    let _ = stream.flush().await;
    if hang {
        std::future::pending::<()>().await;
    }
    let _ = stream.shutdown().await;
}

fn model_bytes() -> Vec<u8> {
    (0..SIZE).map(|i| (i * 7 + i / 251) as u8).collect()
}

fn vad_bytes() -> Vec<u8> {
    b"voice activity".repeat(20)
}

fn artifact(file: &'static str, bytes: &[u8]) -> Artifact {
    Artifact {
        repo: "test-gguf",
        revision: "0123abc",
        file,
        size: bytes.len() as u64,
        sha256: Box::leak(format!("{:x}", Sha256::digest(bytes)).into_boxed_str()),
    }
}

fn model(id: &'static str, file: &'static str) -> Model {
    Model {
        id,
        name: "Test",
        artifact: artifact(file, &model_bytes()),
        languages: &["en"],
        hotwords: false,
        license: "MIT",
    }
}

struct Fixture {
    store: ModelStore,
    dir: TempDir,
    events: tokio::sync::broadcast::Receiver<WebEvent>,
}

fn fixture(sources: &[&Server]) -> Fixture {
    fixture_with(sources, |_| {})
}

fn fixture_with(sources: &[&Server], change: impl FnOnce(&mut Config)) -> Fixture {
    let dir = TempDir::new().unwrap();
    let broadcaster = Arc::new(WebEventBroadcaster::new());
    let events = broadcaster.subscribe();
    let mut config = Config {
        // Not made yet, as on a fresh installation.
        dir: dir.path().join("speech-models"),
        models: vec![model("one", "one.gguf"), model("two", "two.gguf")],
        vad: artifact("vad.gguf", &vad_bytes()),
        sources: sources.iter().map(|s| s.base.clone()).collect(),
        limits: Limits {
            // Long enough that only the tests about slowness meet it.
            slow_window: Duration::from_secs(60),
            idle: Duration::from_secs(60),
            retry: Duration::from_millis(1),
            ..Limits::default()
        },
        free_space: |_| None,
    };
    change(&mut config);
    Fixture {
        store: ModelStore::with_config(EventEmitter::test_web_only(broadcaster), config),
        dir,
        events,
    }
}

impl Fixture {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join("speech-models").join(name)
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.dir.path().join("speech-models"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    async fn until(&self, id: &str, done: impl Fn(&VoiceModel) -> bool) -> VoiceModel {
        for _ in 0..2_000 {
            let model = self.store.get(id).unwrap();
            if done(&model) {
                return model;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("still {:?}", self.store.get(id));
    }

    /// Download `one` and wait for how it ends.
    async fn download(&self) -> VoiceModel {
        self.store.download("one").unwrap();
        self.until("one", settled).await
    }

    fn seen(&mut self) -> Vec<ModelState> {
        let mut states = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            assert_eq!(event.channel, VOICE_MODEL_EVENT);
            let model: VoiceModel = serde_json::from_value((*event.payload).clone()).unwrap();
            states.push(model.state);
        }
        states.dedup();
        states
    }
}

fn settled(model: &VoiceModel) -> bool {
    !matches!(model.state, ModelState::Downloading | ModelState::Verifying)
}

#[tokio::test]
async fn a_download_ends_verified_and_is_not_repeated() {
    let server = Server::start(|_| Reply::Range).await;
    let mut f = fixture(&[&server]);
    let before = f.store.get("one").unwrap();
    assert_eq!((before.state, before.received), (ModelState::Absent, 0));
    assert!(f.store.files("one").is_none());

    let started = f.store.download("one").unwrap();
    assert_eq!(started.state, ModelState::Downloading);
    // Joins the first.
    f.store.download("one").unwrap();
    let model = f.until("one", settled).await;
    assert_eq!(
        (model.state, model.received),
        (ModelState::Ready, SIZE as u64)
    );

    let files = f.store.files("one").unwrap();
    assert_eq!(files.model, f.path("one.gguf"));
    assert_eq!(fs::read(&files.model).unwrap(), model_bytes());
    assert_eq!(fs::read(files.vad.unwrap()).unwrap(), vad_bytes());
    assert_eq!(
        f.names(),
        [
            "one.gguf",
            "one.gguf.verified",
            "vad.gguf",
            "vad.gguf.verified"
        ]
    );
    assert_eq!(f.store.download("one").unwrap().state, ModelState::Ready);
    assert_eq!(server.asked(), [0]);

    // The last event may still be on its way when the state has changed.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        f.seen(),
        [
            ModelState::Downloading,
            ModelState::Verifying,
            ModelState::Ready
        ]
    );
}

#[tokio::test]
async fn a_lost_connection_is_resumed() {
    let server = Server::start(|nth| match nth {
        0 => Reply::RangeCut(80_000),
        1 => Reply::RangeCut(50_000),
        _ => Reply::Range,
    })
    .await;
    let f = fixture(&[&server]);
    assert_eq!(f.download().await.state, ModelState::Ready);
    assert_eq!(server.asked(), [0, 80_000, 130_000]);
    assert_eq!(fs::read(f.path("one.gguf")).unwrap(), model_bytes());
}

#[tokio::test]
async fn a_server_without_ranges_still_adds_to_what_is_here() {
    let server = Server::start(|nth| match nth {
        0 => Reply::WholeCut(80_000),
        1 => Reply::WholeCut(120_000),
        _ => Reply::WholeCut(SIZE),
    })
    .await;
    let f = fixture(&[&server]);
    assert_eq!(f.download().await.state, ModelState::Ready);
    assert_eq!(server.asked(), [0, 80_000, 120_000]);
    assert_eq!(fs::read(f.path("one.gguf")).unwrap(), model_bytes());
}

#[tokio::test]
async fn four_attempts_without_a_byte_are_the_end() {
    // The one in between that brings something starts the count anew.
    let server = Server::start(|nth| match nth {
        2 => Reply::RangeCut(1_000),
        _ => Reply::Status(503),
    })
    .await;
    let f = fixture(&[&server]);
    let model = f.download().await;
    assert_eq!(model.state, ModelState::Failed);
    assert_eq!(model.error, Some(VoiceErrorCode::Network));
    assert_eq!(model.received, 1_000);
    assert_eq!(server.asked(), [0, 0, 0, 1_000, 1_000, 1_000, 1_000]);
}

#[tokio::test]
async fn the_mirror_takes_over_from_a_source_that_fails() {
    let official = Server::start(|_| Reply::Status(404)).await;
    let mirror = Server::start(|_| Reply::Range).await;
    let f = fixture(&[&official, &mirror]);
    assert_eq!(f.download().await.state, ModelState::Ready);
    assert_eq!((official.asked(), mirror.asked()), (vec![0], vec![0]));
}

#[tokio::test]
async fn the_mirror_takes_over_from_a_slow_source() {
    let official = Server::start(|_| Reply::RangeHang(30_000)).await;
    let mirror = Server::start(|_| Reply::Range).await;
    let f = fixture_with(&[&official, &mirror], |config| {
        config.limits.slow_window = Duration::from_millis(300);
        config.limits.slow_bytes = 0;
    });
    assert_eq!(f.download().await.state, ModelState::Ready);
    assert_eq!(official.asked(), [0]);
    assert_eq!(mirror.asked(), [30_000]);
}

#[tokio::test]
async fn silence_counts_as_a_lost_connection() {
    let server = Server::start(|nth| match nth {
        0 => Reply::RangeHang(30_000),
        _ => Reply::Range,
    })
    .await;
    let f = fixture_with(&[&server], |config| {
        config.limits.idle = Duration::from_millis(300);
    });
    assert_eq!(f.download().await.state, ModelState::Ready);
    assert_eq!(server.asked(), [0, 30_000]);
}

#[tokio::test]
async fn a_wrong_checksum_starts_over_the_next_time() {
    let server = Server::start(|nth| match nth {
        0 => Reply::Garbage,
        _ => Reply::Range,
    })
    .await;
    let f = fixture(&[&server]);
    let model = f.download().await;
    assert_eq!(model.state, ModelState::Failed);
    assert_eq!(model.error, Some(VoiceErrorCode::ChecksumMismatch));
    assert_eq!(model.received, 0);
    assert!(f.store.files("one").is_none());

    assert_eq!(f.download().await.state, ModelState::Ready);
    assert_eq!(server.asked(), [0, 0]);
}

#[tokio::test]
async fn a_cancelled_download_goes_on_where_it_was() {
    let server = Server::start(|nth| match nth {
        0 => Reply::RangeHang(90_000),
        _ => Reply::Range,
    })
    .await;
    let mut f = fixture(&[&server]);
    f.store.download("one").unwrap();
    f.until("one", |m| m.received == 90_000).await;
    f.store.cancel("one");
    let model = f.store.get("one").unwrap();
    assert_eq!((model.state, model.received), (ModelState::Absent, 90_000));
    assert_eq!(f.seen(), [ModelState::Downloading, ModelState::Absent]);

    // At once, while the cancelled one is still ending.
    assert_eq!(f.download().await.state, ModelState::Ready);
    assert_eq!(server.asked(), [0, 90_000]);
}

#[tokio::test]
async fn a_touched_file_is_checked_again_and_kept_only_when_right() {
    let server = Server::start(|_| Reply::Range).await;
    let f = fixture(&[&server]);
    f.download().await;
    let path = f.path("one.gguf");
    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000))
        .unwrap();
    drop(file);

    let model = f.store.get("one").unwrap();
    assert_eq!(
        (model.state, model.received),
        (ModelState::Absent, SIZE as u64)
    );
    assert!(f.store.files("one").is_none());
    assert_eq!(f.download().await.state, ModelState::Ready);
    assert_eq!(server.asked(), [0]);

    fs::write(&path, vec![0; SIZE]).unwrap();
    assert_eq!(f.download().await.state, ModelState::Ready);
    assert_eq!(server.asked(), [0, 0]);
    assert_eq!(fs::read(&path).unwrap(), model_bytes());
}

#[tokio::test]
async fn a_full_disk_is_told_before_anything_is_fetched() {
    let server = Server::start(|_| Reply::Range).await;
    let f = fixture_with(&[&server], |config| {
        config.free_space = |_| Some(SIZE as u64);
    });
    let model = f.download().await;
    assert_eq!(model.state, ModelState::Failed);
    assert_eq!(model.error, Some(VoiceErrorCode::DiskFull));
    assert!(server.asked().is_empty());
}

#[tokio::test]
async fn deleting_leaves_nothing_but_what_another_model_needs() {
    let server = Server::start(|_| Reply::Range).await;
    let f = fixture(&[&server]);
    f.download().await;
    f.store.download("two").unwrap();
    f.until("two", settled).await;

    f.store.delete("one").await.unwrap();
    assert_eq!(f.store.get("one").unwrap().state, ModelState::Absent);
    assert!(f.store.files("two").unwrap().vad.is_some());
    assert!(!f.path("one.gguf").exists() && !f.path("one.gguf.verified").exists());

    f.store.delete("two").await.unwrap();
    assert!(f.names().is_empty());
    // Nothing there is nothing to do.
    f.store.delete("two").await.unwrap();
    assert!(f.store.delete("three").await.is_err());
}

#[tokio::test]
async fn deleting_ends_the_download() {
    let server = Server::start(|_| Reply::RangeHang(10_000)).await;
    let f = fixture(&[&server]);
    f.store.download("one").unwrap();
    f.until("one", |m| m.received == 10_000).await;
    f.store.delete("one").await.unwrap();
    let model = f.store.get("one").unwrap();
    assert_eq!((model.state, model.received), (ModelState::Absent, 0));
    assert!(f.names().is_empty());
}

#[tokio::test]
async fn two_models_downloading_share_one_voice_activity_model() {
    let served = Arc::new(AtomicUsize::new(0));
    let count = served.clone();
    let server = Server::start(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        Reply::Range
    })
    .await;
    let f = fixture(&[&server]);
    f.store.download("one").unwrap();
    f.store.download("two").unwrap();
    for id in ["one", "two"] {
        assert_eq!(f.until(id, settled).await.state, ModelState::Ready);
        assert!(f.store.files(id).unwrap().vad.is_some());
    }
    assert_eq!(served.load(Ordering::SeqCst), 2);
}

#[test]
fn the_models_are_where_the_agents_are() {
    let dir = |home: Option<&str>, data: Option<&str>| {
        temp_env::with_vars(
            [("CODEG_HOME", home), ("CODEG_DATA_DIR", data)],
            disk::models_dir,
        )
    };
    assert_eq!(
        dir(Some("/home"), Some("/data")),
        Path::new("/home").join("speech-models")
    );
    assert_eq!(
        dir(Some(""), Some("/data")),
        Path::new("/data").join("speech-models")
    );
    assert!(dir(None, None).ends_with("app.codeg/speech-models"));
}

#[test]
fn the_catalog_is_well_formed() {
    let artifacts = catalog::MODELS.iter().map(|model| model.artifact);
    for artifact in artifacts.chain([catalog::VAD]) {
        assert_eq!(artifact.sha256.len(), 64, "{}", artifact.file);
        assert_eq!(artifact.revision.len(), 40, "{}", artifact.file);
    }
    assert_eq!(
        catalog::MODELS[0].artifact.url("https://huggingface.co"),
        "https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf/resolve/\
         e964315c3683c5c767418452ccce0819f455ac11/cohere-transcribe-2.0-nano-Q8_0.gguf"
    );
}

/// The system's own answer, for a directory that is there.
#[test]
fn free_space_is_known() {
    let dir = TempDir::new().unwrap();
    assert!(disk::free_space(dir.path()).is_some_and(|free| free > 0));
}
