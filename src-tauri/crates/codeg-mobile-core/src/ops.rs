//! The launcher's one long operation at a time (opening a computer, adding
//! one, waiting for a computer to allow this phone), and the scanned code
//! that waits between two of its steps.
//!
//! Starting an operation cancels the one before. A cancelled operation's
//! future is dropped (its connections close, so a computer waiting for its
//! user withdraws the request) and answers [`Cancelled`] — even one that
//! finished at the very moment it was cancelled, so nothing acts on it
//! afterwards. A scanned code is kept only for the operation that is still
//! current: an earlier scan finishing late never replaces a later one.

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use tokio::sync::watch;

/// The operation was cancelled, or another one started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("cancelled")]
pub struct Cancelled;

/// A token for one operation ([`Operations::start`]).
pub type Op = u64;

pub struct Operations<P> {
    generation: AtomicU64,
    cancel: watch::Sender<u64>,
    pending: Mutex<Option<P>>,
}

impl<P> Default for Operations<P> {
    fn default() -> Self {
        Self {
            generation: AtomicU64::new(0),
            cancel: watch::channel(0).0,
            pending: Mutex::new(None),
        }
    }
}

impl<P> Operations<P> {
    fn bump(&self) -> Op {
        let op = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.cancel.send_replace(op);
        op
    }

    /// Starts an operation, cancelling the one before.
    pub fn start(&self) -> Op {
        self.bump()
    }

    /// Whether `op` is still the operation running.
    pub fn is_current(&self, op: Op) -> bool {
        self.generation.load(Ordering::SeqCst) == op
    }

    /// Runs `work` as operation `op` until it ends or `op` is cancelled.
    pub async fn run<T, E: From<Cancelled>>(
        &self,
        op: Op,
        work: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        let mut cancel = self.cancel.subscribe();
        let cancelled = async move {
            loop {
                if *cancel.borrow_and_update() != op {
                    return;
                }
                if cancel.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        };
        let result = tokio::select! {
            result = work => result,
            () = cancelled => return Err(Cancelled.into()),
        };
        if result.is_ok() && !self.is_current(op) {
            return Err(Cancelled.into());
        }
        result
    }

    /// Cancels the running operation, and drops a scanned code waiting.
    pub fn cancel(&self) {
        self.bump();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    /// Keeps `pending` for the next step of operation `op`, unless `op` is
    /// no longer current. Returns whether it was kept.
    pub fn set_pending(&self, op: Op, pending: P) -> bool {
        let mut slot = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        // Checked under the lock `cancel` takes after bumping.
        if !self.is_current(op) {
            return false;
        }
        *slot = Some(pending);
        true
    }

    pub fn take_pending(&self) -> Option<P> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn cancelling_drops_the_running_work() {
        let ops = std::sync::Arc::new(Operations::<()>::default());
        let op = ops.start();
        let running = {
            let ops = ops.clone();
            tokio::spawn(async move {
                ops.run(op, async {
                    std::future::pending::<()>().await;
                    Ok::<_, Cancelled>(())
                })
                .await
            })
        };
        tokio::time::sleep(Duration::from_millis(10)).await;
        ops.cancel();
        assert_eq!(running.await.unwrap(), Err(Cancelled));
    }

    #[tokio::test]
    async fn a_new_operation_cancels_the_one_before() {
        let ops = Operations::<()>::default();
        let first = ops.start();
        let second = ops.start();
        assert!(!ops.is_current(first));
        assert!(ops.is_current(second));
        let late = ops.run(first, async { Ok::<_, Cancelled>(1) }).await;
        assert_eq!(late, Err(Cancelled));
        assert_eq!(ops.run(second, async { Ok::<_, Cancelled>(2) }).await, Ok(2));
    }

    #[tokio::test]
    async fn work_that_finishes_as_it_is_cancelled_counts_as_cancelled() {
        let ops = Operations::<()>::default();
        let op = ops.start();
        let result = ops
            .run(op, async {
                // Cancelled from inside, right before finishing.
                ops.cancel();
                Ok::<_, Cancelled>(())
            })
            .await;
        assert_eq!(result, Err(Cancelled));
    }

    #[test]
    fn a_late_scan_never_replaces_a_newer_one() {
        let ops = Operations::<&str>::default();
        let a = ops.start();
        let b = ops.start();
        assert!(ops.set_pending(b, "b"));
        assert!(!ops.set_pending(a, "a"));
        assert_eq!(ops.take_pending(), Some("b"));
        assert_eq!(ops.take_pending(), None);
    }

    #[test]
    fn cancelling_drops_the_scanned_code() {
        let ops = Operations::<&str>::default();
        let op = ops.start();
        assert!(ops.set_pending(op, "code"));
        ops.cancel();
        assert_eq!(ops.take_pending(), None);
        assert!(!ops.set_pending(op, "code"));
    }
}
