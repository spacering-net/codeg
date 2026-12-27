//! What is asked of the vendors once for all the connections of a CLI.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::Notify;
use tokio::time::Instant;

use super::*;
use crate::runtime_store::remembered::{Remembered, FAILURE_KEPT, KEPT};

const PATIENCE: Duration = Duration::from_secs(4);
const LATEST: &str = "https://vendor.example/latest";

#[tokio::test(start_paused = true)]
async fn a_document_is_asked_for_once() {
    let vendor = Arc::new(FakeFetch::new().with(LATEST, "2.1.400"));
    let remembered = Remembered::new(vendor.clone(), PATIENCE);
    let asks = || remembered.get(LATEST, 64);
    let (one, two, three) = tokio::join!(asks(), asks(), asks());
    for said in [one, two, three, asks().await] {
        assert_eq!(said.unwrap(), b"2.1.400");
    }
    assert_eq!(vendor.requests().len(), 1);

    tokio::time::advance(KEPT).await;
    asks().await.unwrap();
    assert_eq!(vendor.requests().len(), 2);
}

/// A failure too, but not for as long.
#[tokio::test(start_paused = true)]
async fn an_address_that_fails_is_not_asked_by_everybody() {
    let vendor = Arc::new(FakeFetch::new());
    let remembered = Remembered::new(vendor.clone(), PATIENCE);
    for _ in 0..3 {
        let error = remembered.get(LATEST, 64).await.unwrap_err().to_string();
        assert!(error.contains("404"), "{error}");
    }
    assert_eq!(vendor.requests().len(), 1);
    tokio::time::advance(FAILURE_KEPT).await;
    remembered.get(LATEST, 64).await.unwrap_err();
    assert_eq!(vendor.requests().len(), 2);
}

/// Answers once it is let.
struct Slow {
    documents: FakeFetch,
    answers: Notify,
}

#[async_trait]
impl Fetch for Slow {
    async fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>, FetchError> {
        self.answers.notified().await;
        self.documents.get(url, limit).await
    }

    async fn download(
        &self,
        _url: &str,
        _dest: &Path,
        _size: Option<u64>,
        _progress: &(dyn Fn(Transfer) + Send + Sync),
    ) -> Result<Downloaded, FetchError> {
        unreachable!("only documents are read")
    }
}

/// A network that drops packets holds up the first check, not each of them.
#[tokio::test(start_paused = true)]
async fn one_that_does_not_answer_is_waited_for_once() {
    let vendor = Arc::new(Slow {
        documents: FakeFetch::new().with(LATEST, "2.1.400"),
        answers: Notify::new(),
    });
    let remembered = Remembered::new(vendor.clone(), PATIENCE);
    let start = Instant::now();
    for _ in 0..5 {
        remembered.get(LATEST, 64).await.unwrap_err();
    }
    let waited = start.elapsed();
    assert!(waited < PATIENCE + Duration::from_secs(1), "{waited:?}");

    // The answer that came after all is there for the next check.
    vendor.answers.notify_one();
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert_eq!(remembered.get(LATEST, 64).await.unwrap(), b"2.1.400");
    assert_eq!(vendor.documents.requests().len(), 1);
}

/// The user's own copy and Codeg's, on however many connections.
#[tokio::test]
async fn the_newest_version_of_a_cli_is_looked_up_once() {
    let dir = tempfile::tempdir().unwrap();
    let store = RuntimeStore::new(dir.path().join("agent-runtimes"));
    let cli = Cli::Claude;
    fake_install(&store, cli, "2.1.300");
    store.activate(cli, "2.1.300").unwrap();
    let vendor = Arc::new(FakeFetch::new());
    let remembered = Remembered::new(vendor.clone(), PATIENCE);
    let (compat, channel) = (TestCompat::default(), ClaudeChannel::Latest);
    for _ in 0..3 {
        let mine = store.available_update(cli, "2.1.300", &remembered, &compat, channel);
        assert!(mine.await.is_err());
        let codegs = store.check_auto_upgrade(cli, &remembered, &compat, channel);
        assert!(codegs.await.is_err());
    }
    assert_eq!(vendor.requests().len(), 1);
}
