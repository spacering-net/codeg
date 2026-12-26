//! The suite catches what it claims to: a fake with one [`Flaw`] fails the
//! scenario that guards against it, with the expected violations. And it
//! doesn't fail what the contract allows: a fake that ends its turn while
//! closing passes.

use codeg_protocol::agent::SessionCapabilities;

use crate::fake_adapter::{every_capability, FakeUnderTest, Flaw};
use crate::harness::{self, ProcessMode};
use crate::scenarios::{Grade, Scenario, TurnEndPath, SCENARIOS};

/// Run `scenario` against a fake with `flaw` and expect a violation saying
/// each of `expected`.
async fn caught(
    flaw: Flaw,
    declared: SessionCapabilities,
    scenario: Scenario,
    expected: &[&str],
) {
    let fake = FakeUnderTest::flawed(declared, &[ProcessMode::PerConversation], flaw);
    let found = harness::run(&fake, scenario)
        .await
        .expect("FakeDriver plays every scenario");
    for expected in expected {
        assert!(
            found.iter().any(|violation| violation.contains(expected)),
            "{flaw:?} in {scenario:?} should be reported as \"{expected}\"; found:\n{}",
            found.join("\n")
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_tool_call_left_open_at_turn_end_is_caught() {
    caught(
        Flaw::LeavesToolOpen,
        every_capability(),
        Scenario::TurnEnd(TurnEndPath::Cancel),
        &["tool call t1-tool was still open"],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_half_streamed_item_closed_as_failed_is_caught() {
    caught(
        Flaw::FailsDraft,
        every_capability(),
        Scenario::TurnEnd(TurnEndPath::Failure),
        &["half-streamed item t1-draft ended Some(Failed), not retracted"],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_turn_request_that_names_no_turn_is_caught() {
    caught(
        Flaw::UntaggedRequest,
        every_capability(),
        Scenario::TurnEnd(TurnEndPath::EndTurn),
        &["turn-scoped request t1-approval, opened during", "names no turn"],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_turn_request_that_names_another_turn_is_caught() {
    caught(
        Flaw::MistagsRequest,
        every_capability(),
        Scenario::TurnEnd(TurnEndPath::EndTurn),
        &["request t1-approval, opened during", "names t0"],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn withdrawing_a_request_that_outlives_the_turn_is_caught() {
    caught(
        Flaw::WithdrawsOutliving,
        every_capability(),
        Scenario::TurnEnd(TurnEndPath::EndTurn),
        &["t1-question outlives turns but was withdrawn"],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_repeated_terminal_frame_reported_again_is_caught() {
    caught(
        Flaw::RepeatsTurnEnd,
        every_capability(),
        Scenario::RepeatedTerminalFrames,
        &["reported turn_ended more than once"],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_late_frame_ending_the_next_attempt_is_caught() {
    caught(
        Flaw::EndsLatestTurn,
        every_capability(),
        Scenario::RepeatedTerminalFrames,
        &["a late terminal frame of"],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn events_after_close_are_caught() {
    caught(
        Flaw::TalksAfterClose,
        every_capability(),
        Scenario::Destroy,
        &["the driver went on after close returned"],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_pending_request_missing_its_session_end_withdrawal_is_caught() {
    caught(
        Flaw::WithdrawsAtClose,
        every_capability(),
        Scenario::Destroy,
        &[
            "request t1-approval was pending when the session ended and was withdrawn as \
             AgentWithdrew, not session_ended",
            "request t1-question was pending when the session ended and was withdrawn as \
             AgentWithdrew, not session_ended",
        ],
    )
    .await;
}

/// A turn the driver reports ended during close takes its turn-scoped
/// requests with it, as `turn_ended`; the rest still end as
/// `session_ended`. A turn is still running at close in Destroy,
/// StuckDispatch and the closed sibling; elsewhere it ended before.
#[tokio::test(start_paused = true)]
async fn a_turn_ended_during_close_keeps_the_contract() {
    let fake = FakeUnderTest::new(every_capability(), &crate::BOTH_MODES).ending_turns_at_close();
    crate::assert_keeps_contract(&fake, SCENARIOS).await;
}

#[tokio::test(start_paused = true)]
async fn a_turn_ended_withdrawal_at_close_without_the_turn_ending_is_caught() {
    caught(
        Flaw::WithdrawsAsTurnEnded,
        every_capability(),
        Scenario::Destroy,
        &[
            "request t1-approval was pending when the session ended and was withdrawn as \
             TurnEnded, not session_ended",
        ],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn item_events_for_a_rejected_prompt_are_caught() {
    caught(
        Flaw::StreamsRejected,
        every_capability(),
        Scenario::Dispatch(Grade::Rejected),
        &[
            "was rejected, yet item.append_text arrived for t1-reply",
            "was rejected, yet item.append_output arrived for t1-tool",
            "was rejected, yet item.close arrived for t1-tool",
        ],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn model_output_for_a_handled_prompt_is_caught() {
    caught(
        Flaw::StreamsHandled,
        every_capability(),
        Scenario::Dispatch(Grade::Handled),
        &[
            "was handled without the model, yet item.append_text arrived for t1-reply",
            "was handled without the model, yet item.append_output arrived for t1-tool",
            "was handled without the model, yet item.close arrived for t1-tool",
        ],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn an_upgrade_under_another_attempt_is_caught() {
    caught(
        Flaw::UpgradesWrongAttempt,
        every_capability(),
        Scenario::Dispatch(Grade::AdmittedThenAccepted),
        &["but the dispatch was"],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn an_accessor_without_its_capability_is_caught() {
    caught(
        Flaw::UndeclaredAccessor,
        SessionCapabilities::default(),
        Scenario::CapabilityHonesty,
        &["doesn't declare `fork` but its accessor is Some"],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_cancel_stuck_behind_dispatch_is_caught() {
    caught(
        Flaw::CancelWaits,
        every_capability(),
        Scenario::StuckDispatch,
        &["cancel didn't return within"],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn an_exit_nobody_is_told_of_is_caught() {
    caught(
        Flaw::HidesExit,
        every_capability(),
        Scenario::TurnEnd(TurnEndPath::ProcessExit),
        &["exited, the process gone, didn't return within"],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn an_exit_told_before_its_turn_is_settled_is_caught() {
    caught(
        Flaw::ExitsFirst,
        every_capability(),
        Scenario::TurnEnd(TurnEndPath::ProcessExit),
        &["the driver went on after exited resolved: TurnEnded"],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_close_reported_as_an_exit_is_caught() {
    caught(
        Flaw::ExitsAtClose,
        every_capability(),
        Scenario::Destroy,
        &["closing the session resolved exited"],
    )
    .await;
}
