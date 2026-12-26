//! Waiting for the word that a message arrived.

use std::time::Duration;

use codeg_protocol::agent::DispatchOutcome;

use crate::driver::turn::TurnController;
use crate::driver::TurnRef;

/// How long a new session's first message may take to be confirmed, and how
/// often that is looked at.
const DELIVERY_WAIT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 60 });
const DELIVERY_POLL: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 100 });

/// `outcome`, or the later evidence that settles it: a switch to a new session
/// commits only on `Accepted`, and most agents confirm a prompt after the call
/// that sent it returned.
pub(crate) async fn delivered(
    turns: &TurnController,
    turn: &TurnRef,
    op_id: &str,
    mut outcome: DispatchOutcome,
) -> DispatchOutcome {
    let deadline = tokio::time::Instant::now() + DELIVERY_WAIT;
    while matches!(outcome, DispatchOutcome::Admitted | DispatchOutcome::Unknown)
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(DELIVERY_POLL).await;
        let status = turns.status();
        let running = status.open.filter(|open| open.turn == *turn);
        // A deferred turn's session says nothing more.
        let over = !running
            .as_ref()
            .is_some_and(|open| open.deferred.is_none());
        let record = running.and_then(|open| open.dispatch).or_else(|| {
            status
                .last_terminal
                .filter(|last| last.turn == *turn)
                .and_then(|last| last.dispatch)
        });
        if let Some(latest) = record
            .filter(|record| record.op_id == op_id)
            .and_then(|record| record.outcome)
        {
            outcome = latest;
        }
        if over {
            break;
        }
    }
    outcome
}
