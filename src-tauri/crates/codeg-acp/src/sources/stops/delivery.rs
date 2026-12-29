//! Waiting for the word that a message arrived.

use std::time::Duration;

use codeg_protocol::agent::DispatchOutcome;

use crate::driver::turn::TurnController;
use crate::driver::TurnRef;

/// How long a new session's first message may take to be confirmed, and how
/// often that is looked at.
const DELIVERY_WAIT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 60 });
const DELIVERY_POLL: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 100 });
/// How long after the turn's end the call that sent its message may take to
/// return. It does within a driver's wait for the echo, unless the
/// connection is gone.
const CALL_RETURNS_WITHIN: Duration = Duration::from_millis(if cfg!(test) { 500 } else { 5000 });

/// `outcome`, or the later evidence that settles it: a switch to a new session
/// commits only on `Accepted`, and most agents confirm a prompt after the call
/// that sent it returned. That call may itself return after a quick turn's
/// end.
pub(crate) async fn delivered(
    turns: &TurnController,
    turn: &TurnRef,
    op_id: &str,
    mut outcome: DispatchOutcome,
) -> DispatchOutcome {
    let deadline = tokio::time::Instant::now() + DELIVERY_WAIT;
    let mut ended_at = None;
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
        let record = record.filter(|record| record.op_id == op_id);
        let returned = record.as_ref().is_none_or(|record| record.outcome.is_some());
        if let Some(latest) = record.and_then(|record| record.outcome) {
            outcome = latest;
        }
        if over {
            let ended_at = *ended_at.get_or_insert_with(tokio::time::Instant::now);
            if returned || ended_at.elapsed() >= CALL_RETURNS_WITHIN {
                break;
            }
        }
    }
    outcome
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::StopReason;

    use super::*;
    use crate::driver::fake::FakeHost;
    use crate::driver::{Fence, TurnEnd, TurnHandle};

    /// A quick turn was over before the call that sent its message returned,
    /// and the switch to the session that had answered it was taken back.
    #[tokio::test]
    async fn the_call_may_return_after_the_turn_it_sent() {
        let fence = Fence(1);
        let turns = TurnController::new(FakeHost::new(fence), fence);
        let turn = turns.begin_prompt("op").expect("idle");
        let end = TurnEnd {
            turn: turn.clone(),
            stop_reason: StopReason::EndTurn,
            failure: None,
        };
        turns.turn_ended(fence, end);
        let returns = async {
            tokio::time::sleep(DELIVERY_POLL * 20).await;
            turns.record_dispatch("op", &turn, DispatchOutcome::Accepted);
        };
        let sent = delivered(&turns, &turn, "op", DispatchOutcome::Admitted);
        let (known, ()) = tokio::join!(sent, returns);
        assert_eq!(known, DispatchOutcome::Accepted);
    }
}
