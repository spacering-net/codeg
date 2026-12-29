//! What the vendors' release data said, kept for a while. Every connection's
//! check looks for a newer version of its CLI, and all of them ask the same.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::watch;
use tokio::time::{timeout_at, Instant};

use super::fetch::{Downloaded, Fetch, FetchError, Transfer};

/// How long after it was asked for a document isn't asked for again.
pub(super) const KEPT: Duration = Duration::from_secs(10 * 60);
/// The same for one that couldn't be read.
pub(super) const FAILURE_KEPT: Duration = Duration::from_secs(60);

/// A document, or why it couldn't be read.
type Said = Result<Vec<u8>, String>;

struct Asked {
    at: Instant,
    /// `None` until there is an answer.
    said: watch::Receiver<Option<Said>>,
}

impl Asked {
    fn is_over(&self) -> bool {
        let kept = match &*self.said.borrow() {
            Some(Err(_)) => FAILURE_KEPT,
            // One without an answer is given up by whoever asks well before.
            Some(Ok(_)) | None => KEPT,
        };
        self.at.elapsed() >= kept
    }
}

/// A [`Fetch`] that asks for each document once, however many want it, and
/// remembers what came of it. The request goes on when nobody waits any more:
/// an answer that takes longer than `patience` is there for the next one who
/// asks. For what is new, not for an install, which needs to know it now.
pub struct Remembered {
    fetch: Arc<dyn Fetch>,
    /// How long after a document was asked for its answer is waited for, by
    /// everybody together.
    patience: Duration,
    asked: Mutex<HashMap<String, Asked>>,
}

impl Remembered {
    pub fn new(fetch: Arc<dyn Fetch>, patience: Duration) -> Self {
        Self {
            fetch,
            patience,
            asked: Mutex::new(HashMap::new()),
        }
    }

    /// The answer to come, and until when it is waited for.
    fn ask(&self, url: &str, limit: u64) -> (watch::Receiver<Option<Said>>, Instant) {
        let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
        asked.retain(|_, asked| !asked.is_over());
        let known = asked.entry(url.to_owned()).or_insert_with(|| {
            let (tell, said) = watch::channel(None);
            let (fetch, url) = (Arc::clone(&self.fetch), url.to_owned());
            tokio::spawn(async move {
                let answer = fetch.get(&url, limit).await.map_err(|error| match error {
                    FetchError::Network { message, .. } => message,
                    error => error.to_string(),
                });
                tell.send_replace(Some(answer));
            });
            Asked {
                at: Instant::now(),
                said,
            }
        });
        (known.said.clone(), known.at + self.patience)
    }
}

#[async_trait]
impl Fetch for Remembered {
    async fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>, FetchError> {
        let (mut said, until) = self.ask(url, limit);
        // What is there already is taken, however late it is.
        let _ = timeout_at(until, said.wait_for(Option::is_some)).await;
        let answer = said.borrow().clone();
        answer
            .unwrap_or_else(|| Err("it hasn't answered yet".to_owned()))
            .map_err(|message| FetchError::Network {
                url: url.to_owned(),
                message,
            })
    }

    async fn download(
        &self,
        url: &str,
        dest: &Path,
        size: Option<u64>,
        progress: &(dyn Fn(Transfer) + Send + Sync),
    ) -> Result<Downloaded, FetchError> {
        self.fetch.download(url, dest, size, progress).await
    }
}
