//! A delegated child whose turn ends while something it started still runs — a
//! command in the background, a sub-agent of its own, a child it delegated to —
//! isn't done, and ending it now would end all of that with it. Its task stays
//! open and waits the way a board task does
//! ([`turn_end_hold`](crate::acp::turn_end_hold)): until nothing runs any more
//! and the turn the agent starts by itself to read the outcome, if it does, has
//! ended, or until nothing has moved for as long as a hold may last.
//!
//! Meanwhile the delegating agent gets the reply so far, once
//! (`get_delegation_status`), and may write to the child, which then starts
//! another turn. A turn that fails or is stopped ends the task that way;
//! whatever else ends it ends the wait too.

use sea_orm::DatabaseConnection;
use tokio_util::sync::CancellationToken;

use crate::acp::delegation::broker::DelegationBroker;
use crate::acp::delegation::types::{DelegationOutcome, DelegationSuccess};
use crate::acp::lifecycle::tell_turn_status;
use crate::acp::manager::ConnectionManager;
use crate::acp::turn_end_hold::{
    last_turn_reply, should_hold, wait_until_settled, HoldOutcome, HoldTiming,
};
use crate::db::entities::conversation::ConversationStatus;
use crate::db::service::conversation_service;

/// A delegated child, and the call it works on.
#[derive(Debug, Clone)]
pub struct Child {
    pub connection_id: String,
    pub conversation_id: i32,
    pub call_id: String,
}

/// A turn of `child` ended with `outcome`; `prompted`: not one it began by
/// itself. Completes the call, unless it has to wait. `timing` is that wait's
/// clock, `None` when nothing is waited for.
pub async fn turn_ended(
    db: &DatabaseConnection,
    manager: &ConnectionManager,
    broker: &DelegationBroker,
    child: Child,
    prompted: bool,
    outcome: DelegationOutcome,
    timing: Option<HoldTiming>,
) {
    let done = match outcome {
        DelegationOutcome::Ok(done) => done,
        failed => return broker.complete_call(&child.call_id, failed).await,
    };
    if broker.is_held(&child.connection_id).await {
        let reply = last_turn_reply(manager, &child.connection_id).await;
        broker
            .note_later_turn(&child.connection_id, reply, prompted)
            .await;
        keep_running(db, manager, &child).await;
        return;
    }
    if !prompted {
        return;
    }
    let left_running = match timing {
        Some(timing) => should_hold(manager, &child.connection_id, "end_turn")
            .await
            .map(|probe| (timing, probe.turn_ended_at())),
        None => None,
    };
    let held = match left_running {
        Some((timing, since)) => broker
            .hold_call(&child.call_id, &child.connection_id, &done.text, since)
            .await
            .map(|stop| (timing, stop)),
        None => None,
    };
    let Some((timing, stop)) = held else {
        let done = DelegationOutcome::Ok(done);
        return broker.complete_call(&child.call_id, done).await;
    };
    keep_running(db, manager, &child).await;
    // Not here: the child's events are handled one after the other, and the
    // ones that end the wait come after this.
    let (db, manager, broker) = (db.clone(), manager.clone_ref(), broker.clone());
    tokio::spawn(async move {
        settle_when_through(&db, &manager, &broker, child, done, timing, stop).await;
    });
}

/// Complete the held call with all the child replied, once what it left running
/// is through.
async fn settle_when_through(
    db: &DatabaseConnection,
    manager: &ConnectionManager,
    broker: &DelegationBroker,
    child: Child,
    done: DelegationSuccess,
    timing: HoldTiming,
    stop: CancellationToken,
) {
    let ended = loop {
        let settled = wait_until_settled(manager, &child.connection_id, timing, &stop).await;
        match settled.outcome {
            HoldOutcome::Drained | HoldOutcome::TimedOut => {}
            HoldOutcome::Stopped => return,
            HoldOutcome::ConnectionLost => {
                // Whoever hears of the connection's end ends the task, and
                // knows why it ended. That word can get lost.
                if tokio::time::timeout(timing.quiet, stop.cancelled()).await.is_err() {
                    broker.cancel_by_child_connection(&child.connection_id, None).await;
                }
                return;
            }
        }
        let ended = broker
            .end_held_call(&child.call_id, &child.connection_id, &done, &settled)
            .await;
        if let Some(ended) = ended {
            break ended;
        }
    };
    // Ahead of the rest, which ends the connection: a row that still says it
    // runs would then read as cut off.
    let (from, to) = (ConversationStatus::InProgress, ConversationStatus::PendingReview);
    write_status(db, manager, &child, from, to).await;
    broker.tell_ended(ended).await;
}

/// The child's row says it runs for as long as its task does. The end of its
/// turn said otherwise, and after a restart that would pass for a finished task.
async fn keep_running(db: &DatabaseConnection, manager: &ConnectionManager, child: &Child) {
    let (from, to) = (ConversationStatus::PendingReview, ConversationStatus::InProgress);
    write_status(db, manager, child, from, to).await;
}

async fn write_status(
    db: &DatabaseConnection,
    manager: &ConnectionManager,
    child: &Child,
    from: ConversationStatus,
    to: ConversationStatus,
) {
    let id = child.conversation_id;
    match conversation_service::update_status_if(db, id, from, to.clone()).await {
        Ok(true) => {
            let live = manager.get_state_and_emitter(&child.connection_id).await;
            if let Some((state, emitter)) = live {
                tell_turn_status(db, &state, &emitter, id, to).await;
            }
        }
        Ok(false) => {}
        Err(e) => tracing::warn!(target: "codeg_lib::acp::delegation::held",
            "[delegation] the status of child {id} was not saved: {e}"
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{mpsc, Arc};
    use std::time::Duration;

    use async_trait::async_trait;
    use chrono::Utc;
    use sea_orm::TransactionTrait;
    use tokio::time::Instant;

    use super::*;
    use crate::acp::delegation::broker::{ConversationDepthLookup, DelegationConfig, StatusWait};
    use crate::acp::delegation::live_reply::ConnectionManagerLiveReplyLookup;
    use crate::acp::delegation::spawner::{mock::MockSpawner, ConnectionSpawner};
    use crate::acp::delegation::types::{
        DelegationError, DelegationRequest, DelegationTaskReport, TaskStatus,
    };
    use crate::acp::types::{AcpEvent, AsyncTaskDelta, ConnectionStatus};
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
    use crate::db::AppDatabase;
    use crate::models::AgentType;
    use crate::web::event_bridge::EventEmitter;

    const CHILD: &str = "child-conn";
    const TIMING: HoldTiming = HoldTiming {
        poll: Duration::from_millis(100),
        quiet: Duration::from_secs(1),
        cap: Duration::from_secs(60),
    };

    struct Root;

    #[async_trait]
    impl ConversationDepthLookup for Root {
        async fn parent_of(&self, _id: i32) -> Result<Option<i32>, DelegationError> {
            Ok(None)
        }
    }

    /// Keep the paused clock from moving on by itself, which it does as soon as
    /// nothing else runs here: the database works on a thread of its own, and
    /// its time limits would pass at once. A blocking task keeps it, for as long
    /// as what this returns lives; [`Stage::passes`] moves it.
    fn stop_the_clock() -> mpsc::Sender<()> {
        let (stopped, end) = mpsc::channel();
        tokio::task::spawn_blocking(move || end.recv());
        stopped
    }

    fn a_task() -> DelegationRequest {
        DelegationRequest {
            parent_connection_id: "parent-conn".into(),
            parent_conversation_id: 1,
            parent_tool_use_id: "pt-1".into(),
            agent_type: AgentType::ClaudeCode,
            agent_instance: None,
            task: "do x".into(),
            working_dir: None,
            requested_working_dir: None,
            external_handle: None,
            assistant: None,
            asked: None,
        }
    }

    /// A child at work on a task. Its tests run on the paused clock.
    struct Stage {
        db: AppDatabase,
        manager: ConnectionManager,
        spawner: Arc<MockSpawner>,
        broker: DelegationBroker,
        child: Child,
        _clock: mpsc::Sender<()>,
    }

    impl Stage {
        async fn new() -> Self {
            let mut stage = Self::before_the_task().await;
            let started = stage.broker.start_delegation(a_task()).await;
            stage.child.call_id = started.task_id.expect("the task runs");
            stage
        }

        async fn before_the_task() -> Self {
            let clock = stop_the_clock();
            let db = fresh_in_memory_db().await;
            let folder = seed_folder(&db, "/work/held").await;
            let conversation_id = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
            let manager = ConnectionManager::new();
            manager
                .insert_test_connection(CHILD, AgentType::ClaudeCode, None, EventEmitter::Noop)
                .await;
            let spawner = Arc::new(MockSpawner::new());
            spawner.queue_spawn(Ok(CHILD.to_string())).await;
            spawner.queue_send(Ok(conversation_id)).await;
            let live = ConnectionManagerLiveReplyLookup {
                manager: Arc::new(manager.clone_ref()),
            };
            let broker = DelegationBroker::new(
                spawner.clone() as Arc<dyn ConnectionSpawner>,
                Arc::new(Root) as Arc<dyn ConversationDepthLookup>,
            )
            .with_live_reply_lookup(Arc::new(live));
            broker
                .set_config(DelegationConfig {
                    enabled: true,
                    ..DelegationConfig::default()
                })
                .await;
            let child = Child {
                connection_id: CHILD.to_string(),
                conversation_id,
                call_id: String::new(),
            };
            Self {
                db,
                manager,
                spawner,
                broker,
                child,
                _clock: clock,
            }
        }

        /// `time` goes by, a look at the child at a time.
        async fn passes(&self, time: Duration) {
            let until = Instant::now() + time;
            while Instant::now() < until {
                // A tick more, which a timer may be rounded up by.
                tokio::time::advance(TIMING.poll + Duration::from_millis(1)).await;
                tokio::task::yield_now().await;
            }
        }

        /// What the agent says of `task` in its background.
        async fn background(&self, task: &str, task_type: &str, state: &str) {
            let delta: AsyncTaskDelta = serde_json::from_value(serde_json::json!({
                "task_id": task,
                "spawned": state == "running",
                "name": task,
                "task_type": task_type,
                "description": format!("run {task}"),
                "state": state,
            }))
            .expect("delta");
            let live = self.manager.get_state(CHILD).await.expect("state");
            live.write().await.apply_event(&AcpEvent::AsyncTask { delta });
        }

        /// A turn of the child ends well, as the lifecycle hears of it: the row
        /// says so already.
        async fn replies(&self, text: &str, prompted: bool, timing: Option<HoldTiming>) {
            {
                let live = self.manager.get_state(CHILD).await.expect("state");
                let mut live = live.write().await;
                live.last_turn_completed_at = Some(Utc::now());
                live.last_assistant_text = Some(text.to_string());
            }
            self.row_is(ConversationStatus::PendingReview).await;
            let outcome = DelegationOutcome::Ok(DelegationSuccess {
                text: text.to_string(),
                child_conversation_id: self.child.conversation_id,
                child_agent_type: AgentType::ClaudeCode,
                turn_count: 1,
                duration_ms: 0,
                token_usage: None,
            });
            self.turn_ends(prompted, outcome, timing).await;
        }

        async fn turn_ends(
            &self,
            prompted: bool,
            outcome: DelegationOutcome,
            timing: Option<HoldTiming>,
        ) {
            let (db, manager, broker) = (&self.db.conn, &self.manager, &self.broker);
            turn_ended(db, manager, broker, self.child.clone(), prompted, outcome, timing).await;
        }

        async fn row_is(&self, status: ConversationStatus) {
            conversation_service::update_status(&self.db.conn, self.child.conversation_id, status)
                .await
                .expect("written");
        }

        async fn row(&self) -> String {
            conversation_service::get_by_id(&self.db.conn, self.child.conversation_id)
                .await
                .expect("row")
                .status
        }

        async fn status(&self, wait: StatusWait) -> DelegationTaskReport {
            self.broker
                .get_task_status("parent-conn", Some(1), &self.child.call_id, wait)
                .await
        }

        /// How often the child's connection was ended.
        async fn ended(&self) -> usize {
            self.spawner.disconnects.lock().await.len()
        }

        /// Until the child's connection is ended, the last step of a task's end.
        async fn told_the_end(&self) {
            while self.ended().await == 0 {
                tokio::task::yield_now().await;
            }
        }
    }

    /// The reply comes ahead, the result once the command is through and the
    /// agent has read how it went; each once.
    #[tokio::test(start_paused = true)]
    async fn a_task_is_done_once_what_its_turn_left_running_is() {
        let stage = Stage::new().await;
        stage.background("tests", "shell", "running").await;
        stage.replies("The tests run.", true, Some(TIMING)).await;
        assert_eq!(stage.ended().await, 0);
        assert_eq!(stage.row().await, "in_progress");
        let early = stage.status(StatusWait::Infinite).await;
        assert_eq!(early.status, TaskStatus::Running);
        let message = early.message.expect("message");
        assert!(
            message.starts_with("Running.\nStill running behind its reply: run tests\n"),
            "{message}"
        );
        assert!(message.ends_with("\nIts reply so far:\n\nThe tests run."), "{message}");

        let parked = {
            let (broker, call_id) = (stage.broker.clone(), stage.child.call_id.clone());
            tokio::spawn(async move {
                broker
                    .get_task_status("parent-conn", Some(1), &call_id, StatusWait::Infinite)
                    .await
            })
        };
        stage.passes(TIMING.quiet * 2).await;
        assert!(!parked.is_finished(), "the tests still run");
        stage.background("own-turn", "turn", "running").await;
        stage.background("tests", "shell", "completed").await;
        stage.passes(TIMING.quiet * 2).await;
        assert!(!parked.is_finished(), "the agent reads the outcome");
        stage.replies("All green.", false, Some(TIMING)).await;
        stage.background("own-turn", "turn", "completed").await;
        stage.passes(TIMING.quiet * 2).await;

        let done = parked.await.expect("report");
        assert_eq!(done.status, TaskStatus::Completed);
        assert_eq!(done.text.as_deref(), Some("The tests run.\n\nAll green."));
        assert_eq!(stage.row().await, "pending_review");
        assert_eq!(stage.ended().await, 1);
    }

    /// A turn the agent begins by itself is not what the task was given.
    #[tokio::test(start_paused = true)]
    async fn a_task_with_nothing_to_wait_for_is_done_with_its_turn() {
        let idle = Stage::new().await;
        idle.replies("Hello.", false, Some(TIMING)).await;
        assert_eq!(idle.status(StatusWait::Immediate).await.status, TaskStatus::Running);
        idle.replies("Done.", true, Some(TIMING)).await;
        let report = idle.status(StatusWait::Immediate).await;
        assert_eq!(report.status, TaskStatus::Completed);
        assert_eq!(report.text.as_deref(), Some("Done."));

        // Nothing is waited for when that is switched off.
        let hasty = Stage::new().await;
        hasty.background("tests", "shell", "running").await;
        hasty.replies("Done.", true, None).await;
        assert_eq!(hasty.status(StatusWait::Immediate).await.status, TaskStatus::Completed);
        assert_eq!(hasty.row().await, "pending_review");
    }

    /// A server never ends: the reply is there at once, and after a long time
    /// without a sign of it so is the result.
    #[tokio::test(start_paused = true)]
    async fn a_server_that_never_ends_does_not_hold_the_task_for_ever() {
        let stage = Stage::new().await;
        stage.background("server", "shell", "running").await;
        stage.replies("It is up.", true, Some(TIMING)).await;
        let early = stage.status(StatusWait::Infinite).await;
        assert_eq!(early.status, TaskStatus::Running);
        assert!(early.message.expect("message").contains("It is up."));

        stage.passes(TIMING.cap / 2).await;
        assert_eq!(stage.status(StatusWait::Immediate).await.status, TaskStatus::Running);
        stage.passes(TIMING.cap / 2 + TIMING.quiet).await;
        let done = stage.status(StatusWait::Infinite).await;
        assert_eq!(done.status, TaskStatus::Completed);
        assert_eq!(
            done.text.as_deref(),
            Some(
                "It is up.\n\n(Stopped with the sub-agent, after a long time without a sign of \
                 it: run server.)"
            )
        );
        stage.told_the_end().await;
        assert_eq!(stage.ended().await, 1);
    }

    /// The agent's own turn fails on what it reads: so does the task.
    #[tokio::test(start_paused = true)]
    async fn a_later_turn_that_fails_is_how_the_task_ends() {
        let stage = Stage::new().await;
        stage.background("tests", "shell", "running").await;
        stage.replies("The tests run.", true, Some(TIMING)).await;
        let failed = DelegationError::SubagentRuntimeError("overloaded".into());
        let failed = DelegationOutcome::from_err(failed, Some(stage.child.conversation_id));
        stage.turn_ends(false, failed, Some(TIMING)).await;
        let report = stage.status(StatusWait::Immediate).await;
        assert_eq!(report.status, TaskStatus::Failed);
        assert!(report.message.expect("message").contains("overloaded"));
        assert_eq!(stage.ended().await, 1);
    }

    /// Canceled while it waits, the task stays so, whatever its work does next.
    #[tokio::test(start_paused = true)]
    async fn a_task_canceled_while_it_waits_is_not_finished_later() {
        let stage = Stage::new().await;
        stage.background("tests", "shell", "running").await;
        stage.replies("The tests run.", true, Some(TIMING)).await;
        let report = stage
            .broker
            .cancel_task_by_id("parent-conn", Some(1), &stage.child.call_id)
            .await;
        assert_eq!(report.status, TaskStatus::Canceled);
        stage.row_is(ConversationStatus::Cancelled).await;

        stage.background("tests", "shell", "completed").await;
        stage.passes(TIMING.quiet * 3).await;
        assert_eq!(stage.status(StatusWait::Immediate).await.status, TaskStatus::Canceled);
        assert_eq!(stage.row().await, "cancelled");
        assert_eq!(stage.ended().await, 1);
    }

    /// Nor is it canceled once it is finished, though its row doesn't say so yet.
    #[tokio::test(start_paused = true)]
    async fn a_task_is_finished_before_its_row_is_written() {
        let stage = Stage::new().await;
        stage.background("tests", "shell", "running").await;
        stage.replies("The tests run.", true, Some(TIMING)).await;
        stage.background("tests", "shell", "completed").await;
        // There is one connection to the database.
        let busy = stage.db.conn.begin().await.expect("a transaction");
        stage.passes(TIMING.quiet * 2).await;
        let report = stage
            .broker
            .cancel_task_by_id("parent-conn", Some(1), &stage.child.call_id)
            .await;
        assert_eq!(report.status, TaskStatus::Completed);
        assert_eq!(stage.ended().await, 0, "the row comes first");

        busy.rollback().await.expect("ended");
        stage.told_the_end().await;
        assert_eq!(stage.row().await, "pending_review");
        assert!(stage.spawner.cancels.lock().await.is_empty());
    }

    /// Its first turn may be over before the task is registered: what that left
    /// running is waited for all the same.
    #[tokio::test(start_paused = true)]
    async fn a_first_turn_that_ends_at_once_holds_the_task() {
        let mut stage = Stage::before_the_task().await;
        let sent = stage.spawner.install_send_gate().await;
        let starting = {
            let broker = stage.broker.clone();
            tokio::spawn(async move { broker.start_delegation(a_task()).await })
        };
        stage.child.call_id = loop {
            match stage.broker.peek_reserved_call_id().await {
                Some(call_id) => break call_id,
                None => tokio::task::yield_now().await,
            }
        };
        stage.background("tests", "shell", "running").await;
        stage.replies("The tests run.", true, Some(TIMING)).await;
        stage.replies("Half way.", false, Some(TIMING)).await;
        sent.send(()).expect("the prompt is held up");
        let started = starting.await.expect("started");
        assert_eq!(started.status, TaskStatus::Running);
        assert_eq!(stage.row().await, "in_progress");
        let early = stage.status(StatusWait::Infinite).await;
        let message = early.message.expect("message");
        assert!(message.ends_with("The tests run.\n\nHalf way."), "{message}");

        stage.background("tests", "shell", "completed").await;
        stage.passes(TIMING.quiet * 2).await;
        let done = stage.status(StatusWait::Infinite).await;
        assert_eq!(done.status, TaskStatus::Completed);
        assert_eq!(done.text.as_deref(), Some("The tests run.\n\nHalf way."));
    }

    /// Its agent is gone and nobody told: the task ends all the same.
    #[tokio::test(start_paused = true)]
    async fn a_connection_that_is_gone_ends_the_task() {
        let stage = Stage::new().await;
        stage.background("tests", "shell", "running").await;
        stage.replies("The tests run.", true, Some(TIMING)).await;
        let live = stage.manager.get_state(CHILD).await.expect("state");
        live.write().await.status = ConnectionStatus::Disconnected;
        stage.passes(TIMING.quiet * 2).await;
        assert_eq!(stage.status(StatusWait::Immediate).await.status, TaskStatus::Canceled);
        assert_eq!(stage.ended().await, 1);
    }
}
