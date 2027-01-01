//! Driving a `tools/call` to its end on stdout: what goes out while it runs,
//! its response, and what is said once that is written.

use std::io;
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::Mutex;
use tokio::time::{interval_at, Instant, MissedTickBehavior};

use crate::companion::{SpawnResult, SpawnedCall};

/// How often a call that waits says it is alive. Some agents give a call up
/// that has been silent for a minute.
const PROGRESS_EVERY: Duration = Duration::from_secs(20);

/// Write one JSON-RPC message as a line. The lock keeps lines whole.
pub async fn write_message<W>(stdout: &Mutex<W>, message: &impl Serialize) -> io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let mut line = serde_json::to_vec(message)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("encode: {e}")))?;
    line.push(b'\n');
    let mut stdout = stdout.lock().await;
    stdout.write_all(&line).await?;
    stdout.flush().await
}

/// Run `call`, write its response, and let it act on whether that went out. An
/// error is a response that couldn't be written.
///
/// Progress is written by the task that awaits the call, so none can follow the
/// response, or the end of a call that was cancelled.
pub async fn relay<W>(stdout: &Mutex<W>, call: SpawnedCall) -> io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let SpawnedCall {
        progress_token,
        future,
    } = call;
    let SpawnResult {
        response,
        after_relay,
    } = match progress_token {
        Some(token) => with_progress(stdout, token, future).await,
        None => future.await,
    };
    // Cancelled: no response, per the MCP spec.
    let Some(response) = response else {
        return Ok(());
    };
    let written = write_message(stdout, &response).await;
    if let Some(after_relay) = after_relay {
        after_relay(written.is_ok()).await;
    }
    written
}

async fn with_progress<W>(
    stdout: &Mutex<W>,
    token: Value,
    mut call: futures_util::future::BoxFuture<'static, SpawnResult>,
) -> SpawnResult
where
    W: AsyncWrite + Unpin,
{
    let mut beat = interval_at(Instant::now() + PROGRESS_EVERY, PROGRESS_EVERY);
    // After the computer slept: one is enough.
    beat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut progress = 0u64;
    loop {
        tokio::select! {
            biased;
            result = &mut call => return result,
            _ = beat.tick() => {}
        }
        progress += 1;
        let alive = json!({
            "jsonrpc": "2.0",
            "method": "notifications/progress",
            "params": { "progressToken": token, "progress": progress },
        });
        // A stdout that is gone shows when the response is written.
        let _ = write_message(stdout, &alive).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::Arc;

    use super::*;
    use crate::companion::ok;

    /// A call that is answered after `takes`, or turns out cancelled then.
    fn call(token: Option<Value>, takes: Duration, answered: bool) -> SpawnedCall {
        SpawnedCall {
            progress_token: token,
            future: Box::pin(async move {
                tokio::time::sleep(takes).await;
                SpawnResult {
                    response: answered.then(|| ok(json!(7), json!("done"))),
                    after_relay: None,
                }
            }),
        }
    }

    async fn lines(stdout: &Mutex<Vec<u8>>) -> Vec<Value> {
        let written = stdout.lock().await;
        String::from_utf8(written.clone())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_that_waits_says_it_is_alive_until_it_is_answered() {
        for token in [json!("tok-1"), json!(0)] {
            let stdout = Mutex::new(Vec::new());
            let waits = call(Some(token.clone()), Duration::from_secs(50), true);
            relay(&stdout, waits).await.unwrap();
            tokio::time::sleep(Duration::from_secs(60)).await;

            let lines = lines(&stdout).await;
            assert_eq!(lines.len(), 3, "{lines:?}");
            for (line, progress) in lines.iter().zip(1..=2) {
                assert_eq!(line["method"], "notifications/progress");
                assert!(line.get("id").is_none());
                assert_eq!(
                    line["params"],
                    json!({ "progressToken": token, "progress": progress })
                );
            }
            assert_eq!(lines[2]["id"], 7);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_without_a_token_says_nothing_while_it_waits() {
        let stdout = Mutex::new(Vec::new());
        relay(&stdout, call(None, Duration::from_secs(50), true))
            .await
            .unwrap();
        let lines = lines(&stdout).await;
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["result"], "done");
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancelled_call_falls_silent() {
        let stdout = Mutex::new(Vec::new());
        let cancelled = call(Some(json!("t")), Duration::from_secs(30), false);
        relay(&stdout, cancelled).await.unwrap();
        tokio::time::sleep(Duration::from_secs(60)).await;
        let lines = lines(&stdout).await;
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["method"], "notifications/progress");
    }

    #[tokio::test]
    async fn what_follows_a_response_hears_whether_it_was_written() {
        let told = |heard: Arc<AtomicU8>| SpawnedCall {
            progress_token: None,
            future: Box::pin(async move {
                SpawnResult {
                    response: Some(ok(json!(1), json!("x"))),
                    after_relay: Some(Box::new(move |written| {
                        Box::pin(async move {
                            heard.store(if written { 1 } else { 2 }, Ordering::SeqCst);
                        })
                    })),
                }
            }),
        };
        let heard = Arc::new(AtomicU8::new(0));
        relay(&Mutex::new(Vec::new()), told(heard.clone()))
            .await
            .unwrap();
        assert_eq!(heard.load(Ordering::SeqCst), 1);

        // The agent closed the pipe.
        let (stdout, agent) = tokio::io::duplex(64);
        drop(agent);
        assert!(relay(&Mutex::new(stdout), told(heard.clone()))
            .await
            .is_err());
        assert_eq!(heard.load(Ordering::SeqCst), 2);
    }
}
