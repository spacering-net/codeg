//! Running an act on a task of its own: a caller that goes away midway does
//! not cut it short. Split out of `commands::personal_agent` for the crate
//! layering (the ACP commands stop a dispatch through it); that module
//! re-exports it.

use crate::app_error::AppCommandError;

/// Run the owner's act `work` on a task of its own and wait for it: a
/// caller that goes away midway — in server mode a closed tab drops its
/// request — does not cut it short between two of its writes (a message
/// recorded but not handed over, a card pressed but not answered, a stop
/// booked but its work still running).
pub(crate) async fn on_own_task<T: Send + 'static>(
    work: impl std::future::Future<Output = Result<T, AppCommandError>> + Send + 'static,
) -> Result<T, AppCommandError> {
    tokio::spawn(work)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    /// The owner's act runs to its end though its caller went away midway
    /// (a closed tab drops its request).
    #[tokio::test]
    async fn an_act_on_its_own_task_ends_though_its_caller_went_away() {
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        let done = Arc::new(AtomicBool::new(false));
        let d = done.clone();
        let call = on_own_task(async move {
            let _ = wait.await;
            d.store(true, Ordering::SeqCst);
            Ok::<_, AppCommandError>(())
        });
        // The caller gives up before the act is through.
        assert!(tokio::time::timeout(std::time::Duration::from_millis(20), call)
            .await
            .is_err());
        go.send(()).unwrap();
        for _ in 0..200 {
            if done.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(done.load(Ordering::SeqCst), "it ran to its end");
    }
}
