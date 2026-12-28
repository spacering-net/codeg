//! Prompt admission end to end (extensions plan §7.3, §11.10 "提示词各种来源",
//! "慢钩子"): the `ConnectionManager` entry points with a programmable hook
//! chain installed behind `ext_bridge`.
//!
//! `ext_bridge::install` succeeds once per process and the unit test binary
//! must never install one, so these tests live in their own binary: the first
//! test to run installs a [`FakeHooks`] and a real [`RevocationGate`], and every
//! test holds [`SERIAL`] for its whole run, resetting the fake first. Tests
//! that pause tokio time keep away from the database (its pool runs timers).

#![cfg(feature = "test-utils")]

use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use codeg_acp::acp::account_moves;
use codeg_acp::acp::connection::{ConnectionCommand, SteerOutcome};
use codeg_acp::acp::error::AcpError;
use codeg_acp::acp::ext_bridge::{self, ExtensionBridge};
use codeg_acp::acp::feedback::{FeedbackStatus, FeedbackSubmitOutcome};
use codeg_acp::acp::manager::test_support::insert_live_connection;
use codeg_acp::acp::manager::ConnectionManager;
use codeg_acp::acp::prompt_admission::{self, PromptSource};
use codeg_acp::acp::prompt_receipt::{PromptReceipt, PromptReceiptSink, ReceiptVia};
use codeg_acp::acp::types::{
    AcpEvent, EventEnvelope, PromptHandle, PromptInputBlock, PromptSendOutcome, UserMessageBlock,
};
use codeg_acp::agents::manifest::{ManifestStore, PINNED_KEYS};
use codeg_acp::db::service::agent_setting_service;
use codeg_acp::db::service::conversation_source_service::{self, NextSource};
use codeg_acp::db::{test_helpers, AppDatabase};
use codeg_acp::models::agent::AgentType;
use codeg_acp::readiness::ReadinessService;
use codeg_acp::sources::testing as sources;
use codeg_acp::web::event_bridge::EventEmitter;
use codeg_extension::gate::{ExpectedActivation, RevocationGate};
use codeg_extension::hooks::{
    ExtensionText, Origin, PromptBeforeInput, PromptHookResult, PromptKind,
};
use codeg_extension::ids::ActivationRef;
use codeg_extension::testing::hooks::{prompt_denied, prompt_replaced, prompt_with_hidden_context};
use codeg_extension::testing::{activation, instance, FakeHooks, HookCall};
use codeg_extension::{ExtError, HookEvent};
use tokio::sync::{broadcast, mpsc};

// ---------------------------------------------------------------------------
// The installed bridge
// ---------------------------------------------------------------------------

struct Harness {
    hooks: Arc<FakeHooks>,
    gate: Arc<RevocationGate>,
}

static HARNESS: LazyLock<Harness> = LazyLock::new(|| {
    let hooks = FakeHooks::new();
    let gate = Arc::new(RevocationGate::new());
    let bridge = ExtensionBridge {
        hooks: hooks.clone(),
        gate: gate.clone(),
        ..ExtensionBridge::noop()
    };
    ext_bridge::install(bridge).expect("the only bridge this test binary installs");
    Harness { hooks, gate }
});

static SERIAL: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Serialize, then reset the fake: switched on, neutral, no delay.
async fn setup() -> (tokio::sync::MutexGuard<'static, ()>, &'static Harness) {
    let serial = SERIAL.lock().await;
    let harness: &'static Harness = &HARNESS;
    harness.hooks.set_enabled(true);
    harness.hooks.set_handles(HookEvent::PromptBefore, true);
    harness.hooks.on_prompt(PromptHookResult::default());
    harness.hooks.delay(HookEvent::PromptBefore, Duration::ZERO);
    (serial, harness)
}

/// `instance_id` made current with activation `activation_id` (whatever was
/// current before is revoked).
fn publish(h: &Harness, instance_id: &str, activation_id: &str) -> ActivationRef {
    let by = activation(instance_id, activation_id);
    revoke(h, &by);
    h.gate
        .publish(by.clone(), || Ok::<(), ExtError>(()))
        .expect("the activation publishes");
    by
}

fn revoke(h: &Harness, by: &ActivationRef) {
    if let Ok(revocation) = h.gate.revoke(&by.instance, &ExpectedActivation::Current) {
        drop(revocation);
    }
}

fn calls(h: &Harness) -> usize {
    h.hooks.call_count(HookEvent::PromptBefore)
}

fn last_input(h: &Harness) -> PromptBeforeInput {
    h.hooks
        .calls()
        .into_iter()
        .rev()
        .find_map(|call| match call {
            HookCall::Prompt(input) => Some(input),
            _ => None,
        })
        .expect("a prompt.before call")
}

/// Let spawned tasks run until the hook has been asked `count` times in all.
async fn until_called(h: &Harness, count: usize) {
    while calls(h) < count {
        tokio::task::yield_now().await;
    }
}

// ---------------------------------------------------------------------------
// A fake connection
// ---------------------------------------------------------------------------

fn text(t: &str) -> PromptInputBlock {
    PromptInputBlock::Text { text: t.into() }
}

fn texts(blocks: &[PromptInputBlock]) -> String {
    blocks
        .iter()
        .filter_map(|block| match block {
            PromptInputBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Debug)]
struct Queued {
    blocks: Vec<PromptInputBlock>,
    user_message: Option<(String, Vec<UserMessageBlock>)>,
    internal_suffix: Vec<PromptInputBlock>,
    extension_frames: Vec<PromptInputBlock>,
    origin: Option<Origin>,
    receipt_op: Option<String>,
}

struct Conn {
    mgr: Arc<ConnectionManager>,
    db: Arc<AppDatabase>,
    rx: mpsc::Receiver<ConnectionCommand>,
    id: String,
    folder_id: i32,
}

/// A live fake connection in a seeded folder, not linked to a row yet (the
/// first linked send creates one). No database for `with_db == false`.
async fn connection(id: &str, with_db: bool) -> Conn {
    let dir = format!("/tmp/x2-seams/{id}");
    let (db, folder_id) = if with_db {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, &dir).await;
        (Some(db), folder_id)
    } else {
        (None, 0)
    };
    let mgr = Arc::new(ConnectionManager::new());
    let rx =
        insert_live_connection(&mgr, id, AgentType::ClaudeCode, Some(PathBuf::from(&dir))).await;
    let db = match db {
        Some(db) => db,
        None => AppDatabase {
            conn: sea_orm::DatabaseConnection::default(),
        },
    };
    Conn {
        mgr,
        db: Arc::new(db),
        rx,
        id: id.to_string(),
        folder_id,
    }
}

impl Conn {
    async fn send(
        &self,
        blocks: Vec<PromptInputBlock>,
        source: PromptSource,
    ) -> Result<PromptSendOutcome, AcpError> {
        self.mgr
            .send_prompt_linked_with_message_id(
                &self.db,
                &self.id,
                blocks,
                Some(self.folder_id),
                None,
                None,
                Some("optimistic-1".to_string()),
                source,
            )
            .await
    }

    async fn send_handle(&self, handle: PromptHandle) -> Result<PromptSendOutcome, AcpError> {
        self.mgr
            .send_prompt_by_handle(&self.db, &self.id, handle, Some(self.folder_id), None, None)
            .await
    }

    async fn set_turn(&self, running: bool) {
        let state = self.mgr.get_state(&self.id).await.expect("registered");
        state.write().await.turn_in_flight = running;
    }

    async fn set_channels(&self, native: bool, pull: bool) {
        let state = self.mgr.get_state(&self.id).await.expect("registered");
        let mut s = state.write().await;
        s.native_steering =
            native.then_some(codeg_acp::acp::feedback::NativeSteering::SessionSteering);
        s.feedback_tool_available = pull;
    }

    async fn turn_in_flight(&self) -> bool {
        let state = self.mgr.get_state(&self.id).await.expect("registered");
        let running = state.read().await.turn_in_flight;
        running
    }

    async fn conversation_id(&self) -> Option<i32> {
        let state = self.mgr.get_state(&self.id).await.expect("registered");
        let id = state.read().await.conversation_id;
        id
    }

    async fn events(&self) -> broadcast::Receiver<Arc<EventEnvelope>> {
        let state = self.mgr.get_state(&self.id).await.expect("registered");
        let stream = state.read().await.in_process_stream();
        stream.subscribe()
    }

    /// Every prompt queued so far (other commands are dropped).
    fn prompts(&mut self) -> Vec<Queued> {
        let mut queued = Vec::new();
        while let Ok(command) = self.rx.try_recv() {
            if let ConnectionCommand::Prompt {
                blocks,
                user_message,
                internal_suffix,
                receipt,
                extension_frames,
                origin,
                ..
            } = command
            {
                queued.push(Queued {
                    blocks,
                    user_message,
                    internal_suffix,
                    extension_frames,
                    origin,
                    receipt_op: receipt.map(|receipt| receipt.op_id),
                });
            }
        }
        queued
    }
}

fn drain_events(rx: &mut broadcast::Receiver<Arc<EventEnvelope>>) -> Vec<AcpEvent> {
    let mut events = Vec::new();
    while let Ok(envelope) = rx.try_recv() {
        events.push(envelope.payload.clone());
    }
    events
}

fn rerouted_handle(outcome: PromptSendOutcome) -> PromptHandle {
    match outcome {
        PromptSendOutcome::Rerouted(reroute) => {
            reroute.handle.expect("an admitted reroute keeps a handle")
        }
        other => panic!("expected a reroute, got {other:?}"),
    }
}

fn feedback_handle(outcome: FeedbackSubmitOutcome) -> PromptHandle {
    match outcome {
        FeedbackSubmitOutcome::Rerouted(reroute) => {
            reroute.handle.expect("an admitted reroute keeps a handle")
        }
        other => panic!("expected a reroute, got {other:?}"),
    }
}

/// A steer's blocks and frames, and the command receiver handed back.
type SteerAnswer = (
    Vec<PromptInputBlock>,
    Vec<PromptInputBlock>,
    mpsc::Receiver<ConnectionCommand>,
);

/// Answer the next `Steer` with `outcome`, returning its blocks and frames.
fn answer_steer(
    mut rx: mpsc::Receiver<ConnectionCommand>,
    outcome: Result<SteerOutcome, AcpError>,
) -> tokio::task::JoinHandle<SteerAnswer> {
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Some(ConnectionCommand::Steer {
                    blocks,
                    extension_frames,
                    reply,
                    ..
                }) => {
                    let _ = reply.send(outcome);
                    return (blocks, extension_frames, rx);
                }
                Some(_) => continue,
                None => panic!("the connection closed before a steer"),
            }
        }
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn admission_is_skipped_entirely_while_extensions_are_off() {
    let (_serial, h) = setup().await;
    h.hooks.set_enabled(false);
    let before = calls(h);
    let mut conn = connection("x2-off", true).await;

    let sent = conn
        .send(vec![text("hello")], PromptSource::user())
        .await
        .expect("sent");
    assert!(matches!(
        sent,
        PromptSendOutcome::Admitted {
            conversation_id: Some(_)
        }
    ));
    let queued = conn.prompts();
    assert_eq!(queued.len(), 1);
    assert!(queued[0].extension_frames.is_empty());
    assert_eq!(queued[0].origin, None);

    // A send that finds a turn running is the rejection it always was.
    let busy = conn.send(vec![text("again")], PromptSource::user()).await;
    assert!(matches!(busy, Err(AcpError::TurnInProgress)));

    // A steer that finds no turn reroutes without a handle.
    conn.set_turn(false).await;
    conn.set_channels(true, false).await;
    let steer = conn
        .mgr
        .submit_feedback(&conn.id, "steer".into(), None)
        .await
        .expect("answered");
    match steer {
        FeedbackSubmitOutcome::Rerouted(reroute) => {
            assert!(reroute.handle.is_none());
            assert_eq!(reroute.display.text, "steer");
        }
        other => panic!("expected a reroute, got {other:?}"),
    }
    // No handle is valid.
    let by_handle = conn.send_handle(PromptHandle::new("ph-anything")).await;
    assert!(matches!(by_handle, Err(AcpError::PromptHandleRejected(_))));

    assert_eq!(calls(h), before, "no hook was asked anything");
    h.hooks.set_enabled(true);
}

#[tokio::test]
async fn admission_is_skipped_entirely_while_no_extension_takes_part() {
    let (_serial, h) = setup().await;
    // Extensions on, but none handles `prompt.before`.
    h.hooks.set_handles(HookEvent::PromptBefore, false);
    let before = calls(h);
    let mut conn = connection("x2-none", true).await;

    let sent = conn
        .send(vec![text("hello")], PromptSource::user())
        .await
        .expect("sent");
    assert!(matches!(
        sent,
        PromptSendOutcome::Admitted {
            conversation_id: Some(_)
        }
    ));
    let queued = conn.prompts();
    assert_eq!(queued.len(), 1);
    assert!(queued[0].extension_frames.is_empty());

    // A send that finds a turn running is the rejection it always was, on
    // the linked and the unlinked entry point: nothing kept under a handle.
    let busy = conn.send(vec![text("again")], PromptSource::user()).await;
    assert!(matches!(busy, Err(AcpError::TurnInProgress)));
    let unlinked = conn
        .mgr
        .send_prompt(&conn.id, vec![text("again")], PromptSource::user())
        .await;
    assert!(matches!(unlinked, Err(AcpError::TurnInProgress)));
    assert!(conn.prompts().is_empty(), "nothing double-sent");

    // A steer that finds no turn reroutes without a handle.
    conn.set_turn(false).await;
    conn.set_channels(true, false).await;
    let steer = conn
        .mgr
        .submit_feedback(&conn.id, "steer".into(), None)
        .await
        .expect("answered");
    match steer {
        FeedbackSubmitOutcome::Rerouted(reroute) => {
            assert!(reroute.handle.is_none());
            assert_eq!(reroute.display.text, "steer");
        }
        other => panic!("expected a reroute, got {other:?}"),
    }

    assert_eq!(calls(h), before, "no hook was asked anything");
    h.hooks.set_handles(HookEvent::PromptBefore, true);
}

#[tokio::test]
async fn admission_runs_before_any_state_change() {
    let (_serial, h) = setup().await;
    let guard = publish(h, "acme.guard", "g1");
    h.hooks
        .on_prompt(prompt_denied(&guard, "secrets in the prompt"));
    let mut conn = connection("x2-before", true).await;
    let mut events = conn.events().await;
    let sent = conn
        .mgr
        .send_prompt_linked_rewinding(
            &conn.db,
            &conn.id,
            vec![text("edited")],
            Some(conn.folder_id),
            None,
            Some("optimistic-edit".into()),
            codeg_acp::acp::rewind::RewindTarget {
                item_id: "u1".into(),
                text: "original".into(),
                restore_files: false,
            },
        )
        .await
        .expect("answered");
    assert!(matches!(sent, PromptSendOutcome::Denied(_)));
    assert!(conn.prompts().is_empty(), "nothing queued");
    assert!(conn.rx.try_recv().is_err(), "no rewind asked of the agent");
    assert_eq!(
        conn.conversation_id().await,
        None,
        "no row linked or created"
    );
    assert!(!conn.turn_in_flight().await);
    assert!(drain_events(&mut events).is_empty(), "nothing broadcast");
    revoke(h, &guard);
}

#[tokio::test(start_paused = true)]
async fn admission_runs_without_the_prompt_lock() {
    let (_serial, h) = setup().await;
    let mut conn = connection("x2-nolock", false).await;
    h.hooks
        .delay(HookEvent::PromptBefore, Duration::from_secs(8));
    let base = calls(h);
    let slow = tokio::spawn({
        let mgr = conn.mgr.clone();
        let id = conn.id.clone();
        async move {
            mgr.send_prompt(&id, vec![text("slow")], PromptSource::user())
                .await
        }
    });
    until_called(h, base + 1).await;
    // The chain is parked: another send takes the prompt lock and the turn.
    let fast = conn
        .mgr
        .send_prompt(&conn.id, vec![text("fast")], PromptSource::internal())
        .await
        .expect("not blocked by the parked chain");
    assert!(matches!(fast, PromptSendOutcome::Admitted { .. }));
    assert!(!slow.is_finished());
    // The parked send resumes, takes the lock, and finds the turn running.
    let slow = slow.await.expect("joined").expect("answered");
    assert!(matches!(slow, PromptSendOutcome::Rerouted(_)));
    assert_eq!(conn.prompts().len(), 1, "only the fast prompt went out");
}

#[tokio::test(start_paused = true)]
async fn admission_stopped_while_admitting_sends_nothing() {
    let (_serial, h) = setup().await;
    let by = publish(h, "acme.slow", "s1");
    h.hooks.on_prompt(prompt_replaced(&by, "fix it (approved)"));
    let mut conn = connection("x2-stop-admitting", false).await;
    h.hooks
        .delay(HookEvent::PromptBefore, Duration::from_secs(8));
    let base = calls(h);
    let sending = tokio::spawn({
        let mgr = conn.mgr.clone();
        let id = conn.id.clone();
        async move {
            mgr.send_prompt(&id, vec![text("fix it")], PromptSource::user())
                .await
        }
    });
    until_called(h, base + 1).await;
    // The chain is still running: the person stops.
    conn.mgr
        .cancel(&conn.db.conn, &conn.id)
        .await
        .expect("stopped");
    let outcome = sending.await.expect("joined").expect("answered");
    match outcome {
        PromptSendOutcome::Denied(denial) => {
            assert!(denial.cancelled, "stopped, not refused");
            assert_eq!(denial.extension, None);
        }
        other => panic!("expected the send to be void, got {other:?}"),
    }
    // Nothing went out once the chain was through, and no turn started.
    assert!(conn.prompts().is_empty());
    assert!(!conn.turn_in_flight().await);

    // A send after the stop goes out as usual.
    h.hooks.delay(HookEvent::PromptBefore, Duration::ZERO);
    let sent = conn
        .mgr
        .send_prompt(&conn.id, vec![text("fix it")], PromptSource::user())
        .await
        .expect("sent");
    assert!(matches!(sent, PromptSendOutcome::Admitted { .. }));
    assert_eq!(conn.prompts().len(), 1);
    revoke(h, &by);
}

#[tokio::test(start_paused = true)]
async fn admission_stopped_while_admitting_a_steer_sends_nothing() {
    let (_serial, h) = setup().await;
    let by = publish(h, "acme.slow", "s2");
    h.hooks
        .on_prompt(prompt_replaced(&by, "use the v2 API (approved)"));
    let mut conn = connection("x2-stop-steer", false).await;
    conn.set_channels(true, false).await;
    conn.set_turn(true).await;
    h.hooks
        .delay(HookEvent::PromptBefore, Duration::from_secs(8));
    let base = calls(h);
    let steering = tokio::spawn({
        let mgr = conn.mgr.clone();
        let id = conn.id.clone();
        async move {
            mgr.submit_feedback(&id, "use the v2 API".into(), None)
                .await
        }
    });
    until_called(h, base + 1).await;
    // The person stops the turn while the note is being admitted: it must
    // not come back as a prompt handle the composer would send on its own.
    conn.mgr
        .cancel(&conn.db.conn, &conn.id)
        .await
        .expect("stopped");
    conn.set_turn(false).await;
    let outcome = steering.await.expect("joined").expect("answered");
    match outcome {
        FeedbackSubmitOutcome::Denied(denial) => assert!(denial.cancelled),
        other => panic!("expected the steer to be void, got {other:?}"),
    }
    // Only the stop went to the connection.
    while let Ok(command) = conn.rx.try_recv() {
        assert!(
            !matches!(
                command,
                ConnectionCommand::Steer { .. } | ConnectionCommand::Prompt { .. }
            ),
            "nothing of the note went out"
        );
    }
    h.hooks.delay(HookEvent::PromptBefore, Duration::ZERO);
    revoke(h, &by);
}

#[tokio::test]
async fn admission_steer_not_taken_after_a_stop_is_void() {
    let (_serial, h) = setup().await;
    let by = publish(h, "acme.jira", "j2");
    h.hooks
        .on_prompt(prompt_with_hidden_context(&by, "PROJ-2: Login fails"));
    let conn = connection("x2-steer-stopped-late", false).await;
    conn.set_channels(true, false).await;
    conn.set_turn(true).await;
    let Conn {
        mgr,
        db,
        mut rx,
        id,
        ..
    } = conn;
    let answering = tokio::spawn({
        let mgr = mgr.clone();
        let db = db.clone();
        let id = id.clone();
        async move {
            loop {
                match rx.recv().await {
                    Some(ConnectionCommand::Steer { reply, .. }) => {
                        // The person stops while the steer is on its way, and
                        // the turn ends before the agent takes it.
                        mgr.cancel(&db.conn, &id).await.expect("stopped");
                        let _ = reply.send(Ok(SteerOutcome::PromptRequired));
                        return rx;
                    }
                    Some(_) => continue,
                    None => panic!("the connection closed before a steer"),
                }
            }
        }
    });
    let outcome = mgr
        .submit_feedback(&id, "use the v2 API".into(), None)
        .await
        .expect("answered");
    let _rx = answering.await.expect("answered the steer");
    // Not a handle the composer would send as the next prompt.
    match outcome {
        FeedbackSubmitOutcome::Denied(denial) => assert!(denial.cancelled),
        other => panic!("expected the steer to be void, got {other:?}"),
    }
    revoke(h, &by);
}

#[tokio::test]
async fn admission_keeps_the_turn_in_flight_invariant() {
    let (_serial, h) = setup().await;
    let by = publish(h, "acme.jira", "j1");
    h.hooks.on_prompt(prompt_with_hidden_context(&by, "PROJ-1"));
    let mut conn = connection("x2-invariant", false).await;
    // Fill the command channel (capacity 4) so the send parks on
    // `reserve()`, then drop it there: the flag must not be left set.
    for _ in 0..4 {
        let sent = conn
            .mgr
            .send_prompt(&conn.id, vec![text("filler")], PromptSource::internal())
            .await;
        // Each filler takes the turn; clear it so the next one can queue.
        assert!(sent.is_ok());
        conn.set_turn(false).await;
    }
    let parked = tokio::time::timeout(
        Duration::from_millis(50),
        conn.mgr
            .send_prompt(&conn.id, vec![text("parked")], PromptSource::user()),
    )
    .await;
    assert!(parked.is_err(), "still waiting for channel capacity");
    assert!(
        !conn.turn_in_flight().await,
        "a dropped send never strands the flag"
    );

    // With room on the channel the admitted prompt goes out through the gate:
    // flag set and exactly one command queued, frames attached.
    let _ = conn.prompts();
    let sent = conn
        .mgr
        .send_prompt(&conn.id, vec![text("go")], PromptSource::user())
        .await
        .expect("sent");
    assert!(matches!(sent, PromptSendOutcome::Admitted { .. }));
    assert!(conn.turn_in_flight().await);
    let queued = conn.prompts();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].extension_frames.len(), 1);
    revoke(h, &by);
}

#[tokio::test(start_paused = true)]
async fn admission_readmits_when_an_activation_changed_under_the_lock() {
    let (_serial, h) = setup().await;
    let first = publish(h, "acme.jira", "j1");
    h.hooks
        .on_prompt(prompt_with_hidden_context(&first, "stale context"));
    h.hooks
        .delay(HookEvent::PromptBefore, Duration::from_secs(8));
    let mut conn = connection("x2-readmit", false).await;
    let base = calls(h);
    let send = tokio::spawn({
        let mgr = conn.mgr.clone();
        let id = conn.id.clone();
        async move {
            mgr.send_prompt(&id, vec![text("fix it")], PromptSource::user())
                .await
        }
    });
    until_called(h, base + 1).await;
    // While the chain runs the extension is reloaded: the first result
    // depends on an activation that is gone by the time the lock is taken.
    revoke(h, &first);
    tokio::time::advance(Duration::from_secs(8)).await;
    until_called(h, base + 2).await;
    let second = publish(h, "acme.jira", "j2");
    h.hooks
        .on_prompt(prompt_with_hidden_context(&second, "fresh context"));
    tokio::time::advance(Duration::from_secs(8)).await;
    let sent = send.await.expect("joined").expect("sent");
    assert!(matches!(sent, PromptSendOutcome::Admitted { .. }));
    let queued = conn.prompts();
    assert_eq!(queued.len(), 1);
    let frames = texts(&queued[0].extension_frames);
    assert!(frames.contains("fresh context"));
    assert!(
        !frames.contains("stale context"),
        "the revoked activation's text never goes out"
    );
    revoke(h, &second);
}

#[tokio::test]
async fn admission_denied_send_returns_denied_and_changes_nothing() {
    let (_serial, h) = setup().await;
    let guard = publish(h, "acme.guard", "g1");
    h.hooks
        .on_prompt(prompt_denied(&guard, "no tickets in prompts"));
    let mut conn = connection("x2-denied", true).await;
    let mut events = conn.events().await;
    let sent = conn
        .send(vec![text("PROJ-1 secret")], PromptSource::user())
        .await
        .expect("answered");
    match sent {
        PromptSendOutcome::Denied(denial) => {
            assert_eq!(denial.reason, "no tickets in prompts");
            assert_eq!(denial.extension, Some(guard.instance.clone()));
        }
        other => panic!("expected a denial, got {other:?}"),
    }
    assert!(conn.prompts().is_empty());
    assert_eq!(conn.conversation_id().await, None);
    assert!(!conn.turn_in_flight().await);
    assert!(drain_events(&mut events).is_empty());
    revoke(h, &guard);
}

/// The message that takes its conversation to another agent is asked about for
/// that agent, while the one before still has the conversation.
#[tokio::test]
async fn admission_for_another_agent_comes_before_the_one_in_use_ends() {
    let (_serial, h) = setup().await;
    let guard = publish(h, "acme.guard", "g1");
    let mut conn = connection("x2-another-agent", true).await;
    conn.send(vec![text("fix the build")], PromptSource::user())
        .await
        .expect("sent");
    assert_eq!(last_input(h).agent, "claude_code");
    assert_eq!(conn.prompts().len(), 1);
    conn.set_turn(false).await;
    let id = conn.conversation_id().await.expect("its conversation");

    let dir = tempfile::tempdir().expect("a folder");
    let codex = sources::own(&conn.db, AgentType::Codex).await;
    let home = serde_json::json!({ "CODEX_HOME": dir.path().join("codex") }).to_string();
    let db = &conn.db.conn;
    agent_setting_service::update_preferences(db, AgentType::Codex, true, Some(home))
        .await
        .expect("its settings");
    let manifest = ManifestStore::load(dir.path().join("manifest.json"), PINNED_KEYS);
    account_moves::install(
        conn.mgr.clone_ref(),
        db,
        dir.path().to_path_buf(),
        EventEmitter::Noop,
        ReadinessService::inert(&conn.db, dir.path(), &manifest),
    );
    let next = NextSource::new(codex, None);
    conversation_source_service::set_next(db, id, Some(&next))
        .await
        .expect("picked");

    h.hooks
        .on_prompt(prompt_denied(&guard, "no tickets for Codex"));
    let mut events = conn.events().await;
    let sent = conn
        .send(vec![text("PROJ-1 secret")], PromptSource::user())
        .await
        .expect("answered");
    let PromptSendOutcome::Denied(denial) = sent else {
        panic!("expected a denial, got {sent:?}");
    };
    assert_eq!(denial.reason, "no tickets for Codex");
    let asked = last_input(h);
    assert_eq!((asked.agent.as_str(), asked.text.as_str()), ("codex", "PROJ-1 secret"));
    // Nothing happened to the one it is with, and the pick is still there.
    assert!(conn.prompts().is_empty());
    assert!(!conn.turn_in_flight().await);
    assert!(drain_events(&mut events).is_empty());
    let row = conversation_source_service::get(&conn.db.conn, id).await;
    let row = row.expect("read").expect("its row");
    assert_eq!(conversation_source_service::next_of(&row), Some(next));
    revoke(h, &guard);
}

#[tokio::test]
async fn admission_rewrite_echoes_the_same_message_id_with_the_approved_copy() {
    let (_serial, h) = setup().await;
    let board = publish(h, "acme.board", "b1");
    h.hooks
        .on_prompt(prompt_replaced(&board, "fix PROJ-1 (Login fails)"));
    let mut conn = connection("x2-echo", true).await;
    let mut events = conn.events().await;
    let sent = conn
        .send(vec![text("fix PROJ-1")], PromptSource::user())
        .await
        .expect("sent");
    let conversation_id = match sent {
        PromptSendOutcome::Admitted { conversation_id } => conversation_id.expect("linked"),
        other => panic!("expected an admitted send, got {other:?}"),
    };
    let queued = conn.prompts();
    let (message_id, echoed) = queued[0].user_message.clone().expect("a root send echoes");
    assert_eq!(message_id, "optimistic-1");
    assert_eq!(
        echoed,
        vec![UserMessageBlock::Text {
            text: "fix PROJ-1 (Login fails)".into()
        }]
    );
    assert_eq!(queued[0].blocks, vec![text("fix PROJ-1 (Login fails)")]);
    let rewritten = drain_events(&mut events)
        .into_iter()
        .find_map(|event| match event {
            AcpEvent::PromptRewritten {
                message_id,
                display,
                send_id,
                extensions,
            } => Some((message_id, display, send_id, extensions)),
            _ => None,
        })
        .expect("a prompt_rewritten event");
    assert_eq!(rewritten.0, "optimistic-1");
    assert_eq!(rewritten.1.text, "fix PROJ-1 (Login fails)");
    assert_eq!(rewritten.3, vec![board.instance.clone()]);
    // The send-ref frame names the same send id, and the original is kept.
    let frames = texts(&queued[0].extension_frames);
    assert_eq!(
        codeg_acp::acp::agent_mentions::send_ref_ids_in(&frames),
        vec![rewritten.2.clone()]
    );
    let rows = prompt_admission::load_prompt_rewrites(&conn.db.conn, conversation_id)
        .await
        .expect("read");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].send_id, rewritten.2);
    assert_eq!(rows[0].original_text, "fix PROJ-1");
    revoke(h, &board);
}

#[tokio::test]
async fn admission_an_extensions_prompt_names_it_in_its_echo() {
    let (_serial, _h) = setup().await;
    let mut conn = connection("x2-origin-echo", true).await;
    let mut events = conn.events().await;
    let board = instance("acme.board");
    conn.send(
        vec![text("from the board")],
        PromptSource::extension(board.clone()),
    )
    .await
    .expect("sent");
    let queued = conn.prompts();
    assert_eq!(
        queued[0].origin,
        Some(Origin::Extension {
            instance: board.clone()
        })
    );
    let sent = drain_events(&mut events)
        .into_iter()
        .find_map(|event| match event {
            AcpEvent::UserPromptSent { origin, .. } => Some(origin),
            _ => None,
        })
        .expect("a user_prompt_sent event");
    assert_eq!(sent, Some(Origin::Extension { instance: board }));

    // A person's send: no origin on the command, no `origin` key on the wire.
    conn.set_turn(false).await;
    conn.send(vec![text("mine")], PromptSource::user())
        .await
        .expect("sent");
    assert_eq!(conn.prompts()[0].origin, None);
    let wire = serde_json::to_value(AcpEvent::UserMessage {
        message_id: "m".into(),
        blocks: Vec::new(),
        origin: None,
    })
    .expect("serializes");
    assert!(wire.get("origin").is_none());
}

#[tokio::test]
async fn admission_each_source_carries_its_origin() {
    let (_serial, h) = setup().await;
    let mut conn = connection("x2-sources", true).await;
    let board = instance("acme.board");
    let sources = [
        (PromptSource::user(), Origin::User),
        (PromptSource::automation(), Origin::Automation),
        (PromptSource::task(), Origin::Task),
        (PromptSource::chat_channel(), Origin::ChatChannel),
        (PromptSource::assistant(), Origin::Assistant),
        (PromptSource::delegation(), Origin::Delegation),
        (PromptSource::cli(), Origin::Cli),
        (
            PromptSource::extension(board.clone()),
            Origin::Extension {
                instance: board.clone(),
            },
        ),
    ];
    for (source, origin) in sources {
        conn.set_turn(false).await;
        conn.send(vec![text("go")], source).await.expect("sent");
        let input = last_input(h);
        assert_eq!(input.origin, origin);
        assert_eq!(input.kind, PromptKind::Prompt);
        assert_eq!(input.agent, "claude_code");
        let _ = conn.prompts();
    }
    // The entry points that fix their source.
    conn.set_turn(false).await;
    conn.mgr
        .send_personal_agent_prompt(&conn.db, &conn.id, vec![text("pa")], None, None, None)
        .await
        .expect("sent");
    assert_eq!(last_input(h).origin, Origin::Assistant);
    let _ = conn.prompts();
    conn.set_turn(false).await;
    conn.mgr
        .send_prompt_linked(&conn.db, &conn.id, vec![text("ui")], None, None, None)
        .await
        .expect("sent");
    assert_eq!(last_input(h).origin, Origin::User);
    let _ = conn.prompts();
    // The unlinked send (an IM channel's).
    conn.set_turn(false).await;
    conn.mgr
        .send_prompt(&conn.id, vec![text("im")], PromptSource::chat_channel())
        .await
        .expect("sent");
    assert_eq!(last_input(h).origin, Origin::ChatChannel);
    assert!(
        last_input(h).conversation_id.is_some(),
        "the bound row is named"
    );
}

#[tokio::test]
async fn admission_one_shot_prompts_are_not_admitted() {
    let (_serial, h) = setup().await;
    let by = publish(h, "acme.jira", "j1");
    h.hooks.on_prompt(prompt_with_hidden_context(&by, "PROJ-1"));
    let mut conn = connection("x2-oneshot", false).await;
    let before = calls(h);
    let sent = conn
        .mgr
        .send_prompt(
            &conn.id,
            vec![text("write a commit message")],
            PromptSource::internal(),
        )
        .await
        .expect("sent");
    assert!(matches!(sent, PromptSendOutcome::Admitted { .. }));
    assert_eq!(calls(h), before, "no hook sees a one-shot prompt");
    assert!(conn.prompts()[0].extension_frames.is_empty());
    revoke(h, &by);
}

#[tokio::test]
async fn admission_steer_is_admitted_before_the_precheck() {
    let (_serial, h) = setup().await;
    let by = publish(h, "acme.jira", "j1");
    h.hooks
        .on_prompt(prompt_with_hidden_context(&by, "PROJ-1: Login fails"));
    let conn = connection("x2-steer", false).await;
    conn.set_channels(true, false).await;
    // No turn: the precheck would refuse — the chain still ran first.
    let base = calls(h);
    let outcome = conn
        .mgr
        .submit_feedback(&conn.id, "use the v2 API".into(), None)
        .await
        .expect("answered");
    assert_eq!(calls(h), base + 1);
    let input = last_input(h);
    assert_eq!(input.kind, PromptKind::Steer);
    assert_eq!(input.text, "use the v2 API");
    assert!(matches!(outcome, FeedbackSubmitOutcome::Rerouted(_)));

    // A running turn: the steer goes out with the admission's frames.
    conn.set_turn(true).await;
    let Conn {
        mgr,
        db: _db,
        rx,
        id,
        ..
    } = conn;
    let answering = answer_steer(rx, Ok(SteerOutcome::Injected));
    let outcome = mgr
        .submit_feedback(&id, "use the v2 API".into(), None)
        .await
        .expect("answered");
    let (blocks, frames, _rx) = answering.await.expect("answered the steer");
    assert_eq!(blocks, vec![text("use the v2 API")]);
    assert_eq!(frames.len(), 1);
    assert_eq!(
        codeg_acp::acp::agent_mentions::extension_contexts_in(&texts(&frames))[0].body,
        "PROJ-1: Login fails"
    );
    match outcome {
        FeedbackSubmitOutcome::Submitted { item } => {
            assert_eq!(item.status, FeedbackStatus::Delivered);
            // Hidden context only: what the person sees is unchanged.
            assert_eq!(item.rewrite, None);
        }
        other => panic!("expected a delivered steer, got {other:?}"),
    }
    revoke(h, &by);
}

#[tokio::test]
async fn admission_rewritten_steer_note_carries_its_rewrite_mark() {
    let (_serial, h) = setup().await;
    let by = publish(h, "acme.tone", "t1");
    h.hooks
        .on_prompt(prompt_replaced(&by, "please use the v2 API"));
    let conn = connection("x2-steer-mark", false).await;
    conn.set_channels(true, false).await;
    conn.set_turn(true).await;
    let Conn {
        mgr,
        db: _db,
        rx,
        id,
        ..
    } = conn;
    let answering = answer_steer(rx, Ok(SteerOutcome::Injected));
    let outcome = mgr
        .submit_feedback(&id, "use v2".into(), None)
        .await
        .expect("answered");
    let (blocks, _frames, _rx) = answering.await.expect("answered the steer");
    assert_eq!(blocks, vec![text("please use the v2 API")]);
    let item = match outcome {
        FeedbackSubmitOutcome::Submitted { item } => item,
        other => panic!("expected a delivered steer, got {other:?}"),
    };
    assert_eq!(item.status, FeedbackStatus::Delivered);
    assert_eq!(item.text, "please use the v2 API");
    let mark = item
        .rewrite
        .expect("a rewritten steer carries its mark (plan §7.3)");
    assert_eq!(mark.extensions, vec![by.instance.clone()]);
    assert_eq!(mark.original, "use v2");
    assert!(!mark.send_id.is_empty());
    revoke(h, &by);
}

#[tokio::test]
async fn admission_steer_prompt_required_reroutes_with_a_handle() {
    let (_serial, h) = setup().await;
    let by = publish(h, "acme.jira", "j1");
    h.hooks.on_prompt(prompt_with_hidden_context(&by, "PROJ-1"));
    let conn = connection("x2-steer-required", true).await;
    conn.set_channels(true, false).await;
    conn.set_turn(true).await;
    let Conn {
        mgr,
        db,
        rx,
        id,
        folder_id,
    } = conn;
    let answering = answer_steer(rx, Ok(SteerOutcome::PromptRequired));
    let outcome = mgr
        .submit_feedback(&id, "use the v2 API".into(), None)
        .await
        .expect("answered");
    let (_, _, rx) = answering.await.expect("answered the steer");
    let handle = feedback_handle(outcome);
    // The turn ended; the queued handle starts the next one with the kept
    // admission: no second chain run.
    let mut conn = Conn {
        mgr,
        db,
        rx,
        id,
        folder_id,
    };
    conn.set_turn(false).await;
    let before = calls(h);
    let sent = conn.send_handle(handle).await.expect("sent");
    assert!(matches!(sent, PromptSendOutcome::Admitted { .. }));
    assert_eq!(calls(h), before);
    let queued = conn.prompts();
    assert_eq!(queued[0].blocks, vec![text("use the v2 API")]);
    assert_eq!(queued[0].extension_frames.len(), 1);
    revoke(h, &by);
}

#[tokio::test]
async fn admission_steer_on_an_idle_loop_reroutes_with_a_handle() {
    let (_serial, h) = setup().await;
    let by = publish(h, "acme.jira", "j1");
    h.hooks.on_prompt(prompt_with_hidden_context(&by, "PROJ-1"));
    let conn = connection("x2-steer-idle", false).await;
    conn.set_channels(true, false).await;
    conn.set_turn(true).await;
    // A turn that is not the one the caller aimed at: refused by the
    // precheck, after admission.
    let aimed = conn
        .mgr
        .submit_feedback_for_turn(
            &conn.id,
            "late".into(),
            None,
            Some(99),
            PromptSource::user(),
        )
        .await
        .expect("answered");
    feedback_handle(aimed);
    // The loop's idle arm answers `NoActiveTurn`.
    let Conn {
        mgr,
        db: _db,
        rx,
        id,
        ..
    } = conn;
    let answering = answer_steer(rx, Err(AcpError::NoActiveTurn));
    let outcome = mgr
        .submit_feedback(&id, "use the v2 API".into(), None)
        .await
        .expect("answered, not an error");
    let _ = answering.await.expect("answered the steer");
    let handle = feedback_handle(outcome);
    prompt_admission::release_prompt_handles(&[handle]);
    revoke(h, &by);
}

#[tokio::test]
async fn admission_prompt_finding_a_turn_running_reroutes_with_a_handle() {
    let (_serial, h) = setup().await;
    let mut conn = connection("x2-busy", true).await;
    conn.send(vec![text("first")], PromptSource::user())
        .await
        .expect("sent");
    let _ = conn.prompts();
    // The lock's early check.
    let early = conn
        .send(vec![text("second")], PromptSource::user())
        .await
        .expect("answered");
    let handle = rerouted_handle(early);
    // The send gate (the unlinked send has no early check).
    let gate = conn
        .mgr
        .send_prompt(&conn.id, vec![text("third")], PromptSource::user())
        .await
        .expect("answered");
    let gate_handle = rerouted_handle(gate);
    assert!(conn.prompts().is_empty(), "nothing double-sent");
    prompt_admission::release_prompt_handles(&[handle, gate_handle]);
    // Nothing admitted: the error it always was.
    h.hooks.set_enabled(false);
    let off = conn.send(vec![text("fourth")], PromptSource::user()).await;
    assert!(matches!(off, Err(AcpError::TurnInProgress)));
    h.hooks.set_enabled(true);
}

#[tokio::test]
async fn admission_extension_source_is_never_rerouted() {
    let (_serial, _h) = setup().await;
    let mut conn = connection("x2-ext-busy", true).await;
    conn.send(vec![text("first")], PromptSource::user())
        .await
        .expect("sent");
    let _ = conn.prompts();
    let board = instance("acme.board");
    let linked = conn
        .send(
            vec![text("from the board")],
            PromptSource::extension(board.clone()),
        )
        .await;
    assert!(matches!(linked, Err(AcpError::TurnInProgress)));
    let unlinked = conn
        .mgr
        .send_prompt(
            &conn.id,
            vec![text("from the board")],
            PromptSource::extension(board),
        )
        .await;
    assert!(matches!(unlinked, Err(AcpError::TurnInProgress)));
    assert!(conn.prompts().is_empty());
}

#[tokio::test]
async fn admission_handle_send_uses_the_kept_result_while_activations_hold() {
    let (_serial, h) = setup().await;
    let by = publish(h, "acme.board", "b1");
    h.hooks.on_prompt(PromptHookResult {
        visible_appends: vec![ExtensionText {
            instance: by.instance.clone(),
            text: "(PROJ-1)".into(),
        }],
        deps: std::iter::once(by.clone()).collect(),
        ..PromptHookResult::default()
    });
    let mut conn = connection("x2-handle-kept", true).await;
    conn.send(vec![text("first")], PromptSource::user())
        .await
        .expect("sent");
    let _ = conn.prompts();
    let handle = rerouted_handle(
        conn.send(vec![text("fix it")], PromptSource::user())
            .await
            .expect("answered"),
    );
    conn.set_turn(false).await;
    let before = calls(h);
    conn.send_handle(handle).await.expect("sent");
    assert_eq!(calls(h), before, "an appending hook does not apply twice");
    let queued = conn.prompts();
    assert_eq!(queued[0].blocks, vec![text("fix it"), text("(PROJ-1)")]);
    revoke(h, &by);
}

#[tokio::test]
async fn admission_handle_send_readmits_the_original_after_a_revocation() {
    let (_serial, h) = setup().await;
    let first = publish(h, "acme.jira", "j1");
    h.hooks
        .on_prompt(prompt_with_hidden_context(&first, "stale context"));
    let mut conn = connection("x2-handle-readmit", true).await;
    conn.send(vec![text("first")], PromptSource::user())
        .await
        .expect("sent");
    let _ = conn.prompts();
    let handle = rerouted_handle(
        conn.send(vec![text("fix it")], PromptSource::user())
            .await
            .expect("answered"),
    );
    revoke(h, &first);
    let second = publish(h, "acme.jira", "j2");
    h.hooks
        .on_prompt(prompt_with_hidden_context(&second, "fresh context"));
    conn.set_turn(false).await;
    let before = calls(h);
    conn.send_handle(handle).await.expect("sent");
    assert_eq!(calls(h), before + 1, "the original was admitted again");
    assert_eq!(last_input(h).text, "fix it");
    let frames = texts(&conn.prompts()[0].extension_frames);
    assert!(frames.contains("fresh context"));
    assert!(!frames.contains("stale context"));
    revoke(h, &second);
}

/// A message that waited to go to another agent, and stays with this one.
#[tokio::test]
async fn admission_handle_send_asks_again_for_another_agent() {
    let (_serial, h) = setup().await;
    let by = publish(h, "acme.board", "b1");
    h.hooks
        .on_prompt(prompt_replaced(&by, "fix it (for Codex)"));
    let mut conn = connection("x2-handle-agent", true).await;
    let agent = |agent: AgentType| {
        let mgr = Arc::clone(&conn.mgr);
        async move {
            let state = mgr.get_state("x2-handle-agent").await.expect("registered");
            state.write().await.agent_type = agent;
        }
    };
    conn.set_turn(true).await;
    agent(AgentType::Codex).await;
    let handle = rerouted_handle(
        conn.send(vec![text("fix it")], PromptSource::user())
            .await
            .expect("answered"),
    );
    agent(AgentType::ClaudeCode).await;
    conn.set_turn(false).await;

    h.hooks.on_prompt(PromptHookResult::default());
    let before = calls(h);
    conn.send_handle(handle).await.expect("sent");
    assert_eq!(calls(h), before + 1, "the original was admitted again");
    let asked = last_input(h);
    assert_eq!((asked.agent.as_str(), asked.text.as_str()), ("claude_code", "fix it"));
    assert_eq!(conn.prompts()[0].blocks, vec![text("fix it")]);
    revoke(h, &by);
}

#[tokio::test]
async fn admission_refused_handle_send_hands_back_the_original() {
    let (_serial, h) = setup().await;
    let board = publish(h, "acme.board", "b1");
    h.hooks
        .on_prompt(prompt_replaced(&board, "fix PROJ-1 (rewritten)"));
    let mut conn = connection("x2-handle-denied", true).await;
    conn.send(vec![text("first")], PromptSource::user())
        .await
        .expect("sent");
    let _ = conn.prompts();
    let held = match conn
        .send(vec![text("fix it")], PromptSource::user())
        .await
        .expect("answered")
    {
        PromptSendOutcome::Rerouted(reroute) => reroute,
        other => panic!("expected a reroute, got {other:?}"),
    };
    // The queue row shows the approved copy, not what the person wrote.
    assert_eq!(held.display.text, "fix PROJ-1 (rewritten)");
    revoke(h, &board);
    let guard = publish(h, "acme.guard", "g1");
    h.hooks.on_prompt(prompt_denied(&guard, "no tickets"));
    conn.set_turn(false).await;
    let sent = conn
        .send_handle(held.handle.expect("an admitted reroute keeps a handle"))
        .await
        .expect("answered");
    match sent {
        PromptSendOutcome::Denied(denial) => {
            assert_eq!(denial.reason, "no tickets");
            let original = denial
                .original
                .expect("a refused handle hands back its original");
            assert_eq!(original.text, "fix it");
            assert_eq!(
                original.blocks,
                vec![UserMessageBlock::Text {
                    text: "fix it".into()
                }]
            );
        }
        other => panic!("expected a denial, got {other:?}"),
    }
    assert!(conn.prompts().is_empty());
    // A refusal of a send that came with its own draft carries none.
    let plain = conn
        .send(vec![text("again")], PromptSource::user())
        .await
        .expect("answered");
    match plain {
        PromptSendOutcome::Denied(denial) => assert_eq!(denial.original, None),
        other => panic!("expected a denial, got {other:?}"),
    }
    revoke(h, &guard);
}

#[tokio::test]
async fn admission_superseded_handles_are_released_when_the_guide_is_sent() {
    let (_serial, h) = setup().await;
    let by = publish(h, "acme.jira", "j1");
    h.hooks.on_prompt(prompt_with_hidden_context(&by, "PROJ-1"));
    let mut conn = connection("x2-supersede", true).await;
    conn.send(vec![text("first")], PromptSource::user())
        .await
        .expect("sent");
    let _ = conn.prompts();
    conn.set_channels(true, false).await;
    // A guidance steer that found no turn to go into: rerouted.
    conn.set_turn(false).await;
    let steer = conn
        .mgr
        .submit_feedback_for_turn(&conn.id, "guide".into(), None, None, PromptSource::task())
        .await
        .expect("answered");
    let handle = feedback_handle(steer);
    // The guidance goes out as the next turn, in its place.
    let sent = conn
        .send(
            vec![text("guide, as a prompt")],
            PromptSource::task().superseding([handle.clone()]),
        )
        .await
        .expect("sent");
    assert!(matches!(sent, PromptSendOutcome::Admitted { .. }));
    assert_eq!(
        last_input(h).text,
        "guide, as a prompt",
        "admitted on its own"
    );
    conn.set_turn(false).await;
    let _ = conn.prompts();
    let stale = conn.send_handle(handle).await;
    assert!(matches!(stale, Err(AcpError::PromptHandleRejected(_))));
    revoke(h, &by);
}

#[tokio::test]
async fn admission_pull_feedback_is_admitted_when_queued_as_feedback() {
    let (_serial, h) = setup().await;
    let by = publish(h, "acme.jira", "j1");
    h.hooks.on_prompt(PromptHookResult {
        visible_appends: vec![ExtensionText {
            instance: by.instance.clone(),
            text: "(PROJ-1)".into(),
        }],
        hidden_appends: vec![ExtensionText {
            instance: by.instance.clone(),
            text: "PROJ-1: Login fails".into(),
        }],
        deps: std::iter::once(by.clone()).collect(),
        ..PromptHookResult::default()
    });
    let conn = connection("x2-pull", false).await;
    conn.set_channels(false, true).await;
    conn.set_turn(true).await;
    let outcome = conn
        .mgr
        .submit_feedback(&conn.id, "use \u{1e}v2".into(), None)
        .await
        .expect("answered");
    let input = last_input(h);
    assert_eq!(input.kind, PromptKind::Feedback);
    assert_eq!(input.origin, Origin::User);
    assert_eq!(input.text, "use v2");
    let item = match outcome {
        FeedbackSubmitOutcome::Submitted { item } => item,
        other => panic!("expected a queued note, got {other:?}"),
    };
    assert_eq!(item.status, FeedbackStatus::Pending);
    assert_eq!(
        item.text, "use v2\n\n(PROJ-1)",
        "the note shows the display copy"
    );
    // It says an extension rewrote it, and keeps what the person wrote.
    let mark = item
        .rewrite
        .as_ref()
        .expect("a rewritten note carries its mark");
    assert_eq!(mark.extensions, vec![by.instance.clone()]);
    assert_eq!(mark.original, "use v2");
    assert!(!mark.send_id.is_empty());
    // What the agent pulls: the approved text and its context frame.
    let pending = conn.mgr.read_pending_feedback(&conn.id).await;
    let handed = prompt_admission::recheck_pending_feedback(&conn.id, pending).await;
    assert_eq!(handed.len(), 1);
    assert_eq!(handed[0].id, item.id);
    assert!(handed[0].text.starts_with("use v2\n\n(PROJ-1)"));
    assert!(handed[0].text.contains("PROJ-1: Login fails"));

    // Refused: nothing is queued.
    h.hooks.on_prompt(prompt_denied(&by, "no"));
    let denied = conn
        .mgr
        .submit_feedback(&conn.id, "another".into(), None)
        .await
        .expect("answered");
    assert!(matches!(denied, FeedbackSubmitOutcome::Denied(_)));
    let state = conn.mgr.get_state(&conn.id).await.expect("registered");
    assert_eq!(state.read().await.feedback.len(), 1);
    revoke(h, &by);
}

#[tokio::test]
async fn admission_feedback_resend_exchanges_the_note_for_a_prompt_handle() {
    let (_serial, h) = setup().await;
    let by = publish(h, "acme.board", "b1");
    h.hooks.on_prompt(PromptHookResult {
        visible_appends: vec![ExtensionText {
            instance: by.instance.clone(),
            text: "(PROJ-1)".into(),
        }],
        deps: std::iter::once(by.clone()).collect(),
        ..PromptHookResult::default()
    });
    let mut conn = connection("x2-resend", true).await;
    conn.send(vec![text("first")], PromptSource::user())
        .await
        .expect("sent");
    let _ = conn.prompts();
    conn.set_channels(false, true).await;
    let item = match conn
        .mgr
        .submit_feedback(&conn.id, "use v2".into(), None)
        .await
        .expect("answered")
    {
        FeedbackSubmitOutcome::Submitted { item } => item,
        other => panic!("expected a queued note, got {other:?}"),
    };
    let reroute = conn
        .mgr
        .exchange_feedback_handle(&conn.id, &item.id)
        .await
        .expect("exchanged");
    assert_eq!(reroute.display.text, item.text);
    let handle = reroute.handle.expect("a prompt handle");
    // The next turn's prompt clears the notes; the kept original survives.
    let state = conn.mgr.get_state(&conn.id).await.expect("registered");
    state.write().await.apply_event(&AcpEvent::UserMessage {
        message_id: "m-next".into(),
        blocks: Vec::new(),
        origin: None,
    });
    assert!(state.read().await.feedback.is_empty());
    conn.set_turn(false).await;
    let before = calls(h);
    conn.send_handle(handle).await.expect("sent");
    assert_eq!(calls(h), before + 1, "admitted again, as a prompt");
    let input = last_input(h);
    assert_eq!(input.kind, PromptKind::Prompt);
    assert_eq!(input.text, "use v2", "the original, not the display copy");
    revoke(h, &by);
}

#[tokio::test]
async fn admission_queued_resends_keep_their_originals_one_after_another() {
    let (_serial, h) = setup().await;
    let by = publish(h, "acme.board", "b1");
    h.hooks.on_prompt(prompt_with_hidden_context(&by, "ctx"));
    let mut conn = connection("x2-resends", true).await;
    conn.send(vec![text("first")], PromptSource::user())
        .await
        .expect("sent");
    let _ = conn.prompts();
    conn.set_channels(false, true).await;
    let mut handles = Vec::new();
    for note in ["note one", "note two"] {
        let item = match conn
            .mgr
            .submit_feedback(&conn.id, note.into(), None)
            .await
            .expect("answered")
        {
            FeedbackSubmitOutcome::Submitted { item } => item,
            other => panic!("expected a queued note, got {other:?}"),
        };
        let reroute = conn
            .mgr
            .exchange_feedback_handle(&conn.id, &item.id)
            .await
            .expect("exchanged");
        handles.push(reroute.handle.expect("a prompt handle"));
    }
    for (handle, note) in handles.into_iter().zip(["note one", "note two"]) {
        conn.set_turn(false).await;
        conn.send_handle(handle).await.expect("sent");
        let queued = conn.prompts();
        assert_eq!(queued[0].blocks, vec![text(note)]);
    }
    revoke(h, &by);
}

#[tokio::test]
async fn admission_concurrent_sends_on_one_connection_each_admit_once() {
    let (_serial, h) = setup().await;
    let by = publish(h, "acme.jira", "j1");
    h.hooks.on_prompt(prompt_with_hidden_context(&by, "ctx"));
    let mut conn = connection("x2-concurrent", true).await;
    conn.send(vec![text("link the row")], PromptSource::user())
        .await
        .expect("sent");
    let _ = conn.prompts();
    conn.set_turn(false).await;
    let before = calls(h);
    let mut sends = Vec::new();
    for (n, source) in [
        PromptSource::user(),
        PromptSource::user(),
        PromptSource::chat_channel(),
    ]
    .into_iter()
    .enumerate()
    {
        let mgr = conn.mgr.clone();
        let db = conn.db.clone();
        let id = conn.id.clone();
        sends.push(tokio::spawn(async move {
            mgr.send_prompt_linked_with_message_id(
                &db,
                &id,
                vec![text(&format!("send {n}"))],
                None,
                None,
                None,
                None,
                source,
            )
            .await
        }));
    }
    let mut admitted = 0;
    let mut handles = Vec::new();
    for send in sends {
        match send.await.expect("joined").expect("answered") {
            PromptSendOutcome::Admitted { .. } => admitted += 1,
            rerouted @ PromptSendOutcome::Rerouted(_) => handles.push(rerouted_handle(rerouted)),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(admitted, 1, "exactly one starts the turn");
    assert_eq!(handles.len(), 2);
    assert_eq!(calls(h), before + 3, "each admitted once");
    assert_eq!(conn.prompts().len(), 1, "nothing double-sent");
    prompt_admission::release_prompt_handles(&handles);
    revoke(h, &by);
}

#[tokio::test(start_paused = true)]
async fn admission_cancelled_caller_leaves_nothing_behind() {
    let (_serial, h) = setup().await;
    let by = publish(h, "acme.jira", "j1");
    h.hooks.on_prompt(prompt_with_hidden_context(&by, "ctx"));
    h.hooks
        .delay(HookEvent::PromptBefore, Duration::from_secs(8));
    let mut conn = connection("x2-cancelled", false).await;
    let base = calls(h);
    let send = tokio::spawn({
        let mgr = conn.mgr.clone();
        let id = conn.id.clone();
        async move {
            mgr.send_prompt(&id, vec![text("never")], PromptSource::user())
                .await
        }
    });
    until_called(h, base + 1).await;
    send.abort();
    assert!(send.await.is_err(), "the caller went away");
    tokio::time::advance(Duration::from_secs(10)).await;
    assert!(conn.prompts().is_empty(), "no command");
    assert!(!conn.turn_in_flight().await);
    revoke(h, &by);
}

#[tokio::test(start_paused = true)]
async fn admission_slow_hook_does_not_stall_the_connection() {
    let (_serial, h) = setup().await;
    let mut conn = connection("x2-slow", false).await;
    conn.set_turn(true).await;
    h.hooks
        .delay(HookEvent::PromptBefore, Duration::from_secs(8));
    let base = calls(h);
    let send = tokio::spawn({
        let mgr = conn.mgr.clone();
        let id = conn.id.clone();
        async move {
            mgr.send_prompt(&id, vec![text("later")], PromptSource::user())
                .await
        }
    });
    until_called(h, base + 1).await;
    // The chain runs in the caller's task, not on the connection: a cancel of
    // the running turn goes through meanwhile.
    conn.mgr
        .interrupt_turn(&conn.id)
        .await
        .expect("the connection answers");
    assert!(matches!(conn.rx.try_recv(), Ok(ConnectionCommand::Cancel)));
    assert!(!send.is_finished());
    tokio::time::advance(Duration::from_secs(8)).await;
    let sent = send.await.expect("joined").expect("answered");
    assert!(
        matches!(sent, PromptSendOutcome::Rerouted(_)),
        "the turn was still running"
    );
    if let PromptSendOutcome::Rerouted(reroute) = sent {
        prompt_admission::release_prompt_handles(&reroute.handle.into_iter().collect::<Vec<_>>());
    }
}

#[tokio::test]
async fn admission_edited_resend_is_admitted_before_the_rewind() {
    let (_serial, h) = setup().await;
    let guard = publish(h, "acme.guard", "g1");
    let mut conn = connection("x2-edit", true).await;
    conn.send(vec![text("original")], PromptSource::user())
        .await
        .expect("sent");
    let _ = conn.prompts();
    conn.set_turn(false).await;
    let edit = |conn: &Conn| {
        let mgr = conn.mgr.clone();
        let db = conn.db.clone();
        let id = conn.id.clone();
        let folder_id = conn.folder_id;
        async move {
            mgr.send_prompt_linked_rewinding(
                &db,
                &id,
                vec![text("edited")],
                Some(folder_id),
                None,
                Some("optimistic-edit".into()),
                codeg_acp::acp::rewind::RewindTarget {
                    item_id: "u1".into(),
                    text: "original".into(),
                    restore_files: false,
                },
            )
            .await
        }
    };
    // Refused: the session is not cut, nothing is asked of the agent.
    h.hooks.on_prompt(prompt_denied(&guard, "no"));
    let before = calls(h);
    let denied = edit(&conn).await.expect("answered");
    assert!(matches!(denied, PromptSendOutcome::Denied(_)));
    assert_eq!(calls(h), before + 1);
    assert!(conn.rx.try_recv().is_err(), "no rewind requested");
    // Admitted: the rewind comes after (this fake agent cannot rewind, so it
    // fails there — after the chain ran).
    h.hooks.on_prompt(PromptHookResult::default());
    let refused = edit(&conn).await;
    assert!(refused.is_err());
    assert_eq!(
        calls(h),
        before + 2,
        "admission ran before the rewind was tried"
    );
    let state = conn.mgr.get_state(&conn.id).await.expect("registered");
    assert!(state.read().await.rewind_hold.is_none());
    revoke(h, &guard);
}

struct NoReceipts;

#[async_trait::async_trait]
impl PromptReceiptSink for NoReceipts {
    async fn attempted(&self, _op_id: &str) -> Result<(), String> {
        Ok(())
    }
    async fn received(&self, _op_id: &str, _via: ReceiptVia) {}
}

#[tokio::test]
async fn admission_receipt_is_delivered_with_extension_frames_attached() {
    let (_serial, h) = setup().await;
    let by = publish(h, "acme.jira", "j1");
    h.hooks.on_prompt(prompt_with_hidden_context(&by, "PROJ-1"));
    let mut conn = connection("x2-receipt", true).await;
    let operation =
        codeg_acp::acp::agent_mentions::render_operation_frame("pa-0123abc").expect("an op frame");
    let sent = conn
        .mgr
        .send_prompt_with_receipt(
            &conn.db,
            &conn.id,
            vec![text("follow up")],
            Some(conn.folder_id),
            None,
            Some("pa-msg".into()),
            vec![text(&operation)],
            PromptReceipt {
                op_id: "pa-0123abc".into(),
                sink: Arc::new(NoReceipts),
            },
            PromptSource::assistant(),
        )
        .await
        .expect("sent");
    assert!(matches!(sent, PromptSendOutcome::Admitted { .. }));
    let queued = conn.prompts();
    assert_eq!(queued[0].receipt_op.as_deref(), Some("pa-0123abc"));
    assert_eq!(
        queued[0].internal_suffix,
        vec![text(&operation)],
        "the suffix as it was"
    );
    assert_eq!(queued[0].extension_frames.len(), 1);
    // On the wire the frames go ahead of the suffix; the operation frame is
    // byte-identical and last.
    let tail = prompt_admission::agent_bound_suffix(
        queued[0].internal_suffix.clone(),
        queued[0].extension_frames.clone(),
    );
    assert_eq!(tail.last(), Some(&text(&operation)));
    revoke(h, &by);
}
