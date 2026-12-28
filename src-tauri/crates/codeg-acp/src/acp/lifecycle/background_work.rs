//! What runs behind a conversation once its turn has ended, kept on its row
//! (`conversation.background_work`), and the "finished" a turn's end held back
//! for it (`TurnComplete::agents_at_work`).

use std::time::Duration;

use sea_orm::DatabaseConnection;
use tokio::time::Instant;

use super::ConnHandle;
use crate::acp::emit::emit_with_state_built;
use crate::acp::manager::ConnectionManager;
use crate::acp::types::{AcpEvent, ConnectionStatus};
use crate::db::error::DbError;
use crate::db::service::conversation_service;
use crate::models::BackgroundWork;

/// How long the agent has to go on by itself once the last sub-agent has
/// ended. Claude Code does so at once; an agent whose turn a watcher has to
/// find takes a few seconds.
const GOES_ON_WITHIN: Duration = Duration::from_secs(10);

/// Whether `event` may change what runs behind the conversation.
pub(super) fn changes_it(event: &AcpEvent) -> bool {
    match event {
        // Progress alone changes nothing.
        AcpEvent::AsyncTask { delta } => delta.spawned || delta.state.is_some(),
        // One without a card (`SessionState::delegated_children`) is noted at
        // the turn's end.
        AcpEvent::DelegationStarted { .. } => true,
        AcpEvent::DelegationChildRunning { running, .. } => !running,
        AcpEvent::BackgroundActivity { .. }
        | AcpEvent::SessionStarted { .. }
        | AcpEvent::TurnComplete { .. } => true,
        _ => ends_it(event),
    }
}

/// Whether nothing can run behind the conversation any more: the agent is gone.
fn ends_it(event: &AcpEvent) -> bool {
    matches!(
        event,
        AcpEvent::StatusChanged {
            status: ConnectionStatus::Disconnected
        } | AcpEvent::Error { terminal: true, .. }
            | AcpEvent::ConnectionReplaced { .. }
    )
}

/// One connection's part of it.
#[derive(Default)]
pub(super) struct BehindTheTurn {
    /// What this connection last wrote on the row.
    written: Option<Vec<BackgroundWork>>,
    /// The next write goes out even with nothing new.
    again: bool,
    /// The last turn's end was held back.
    held: bool,
    /// When that is told, unless the agent goes on before.
    tell_at: Option<Instant>,
}

impl BehindTheTurn {
    /// Take in an event the state has applied already.
    pub(super) async fn note(
        &mut self,
        event: &AcpEvent,
        db: &DatabaseConnection,
        manager: &ConnectionManager,
        handle: &ConnHandle,
    ) {
        if !changes_it(event) {
            return;
        }
        if ends_it(event) {
            self.drop_end();
            self.write(Vec::new(), db, manager, handle).await;
            return;
        }
        if let AcpEvent::TurnComplete { agents_at_work, .. } = event {
            self.held = *agents_at_work;
            // The row of a cut-off conversation refuses a write until a
            // message goes on with it: it may say something else.
            self.again = true;
        }
        let work = handle.0.read().await.background_work();
        if self.held && !work.iter().any(BackgroundWork::is_awaited) {
            // The row goes on waiting as well: a turn of the agent's own is
            // about to run, or the end is told in a moment.
            self.tell_at
                .get_or_insert_with(|| Instant::now() + GOES_ON_WITHIN);
            return;
        }
        self.tell_at = None;
        self.write(work, db, manager, handle).await;
    }

    /// No end that was held back is told any more.
    pub(super) fn drop_end(&mut self) {
        self.held = false;
        self.tell_at = None;
    }

    /// Resolves when a held end is to be told; never while none is.
    pub(super) async fn finished(&self) {
        match self.tell_at {
            Some(at) => tokio::time::sleep_until(at).await,
            None => std::future::pending().await,
        }
    }

    /// Tell the end that was held back, unless a turn runs again: that one
    /// tells its own. Or another sub-agent has started: its end is waited for.
    pub(super) async fn tell(
        &mut self,
        db: &DatabaseConnection,
        manager: &ConnectionManager,
        handle: &ConnHandle,
    ) {
        self.tell_at = None;
        let (state, emitter) = handle;
        let (mut work, mut waits) = (Vec::new(), false);
        emit_with_state_built(state, emitter, |state| {
            work = state.background_work();
            let runs = state.turn_in_flight
                || state.agent_initiated_turn
                || state.status == ConnectionStatus::Prompting;
            waits = !runs && work.iter().any(BackgroundWork::is_awaited);
            (!runs && !waits).then(|| AcpEvent::BackgroundWorkEnded {
                agent_type: state.agent_type.to_string(),
            })
        })
        .await;
        self.held = waits;
        self.write(work, db, manager, handle).await;
    }

    async fn write(
        &mut self,
        work: Vec<BackgroundWork>,
        db: &DatabaseConnection,
        manager: &ConnectionManager,
        handle: &ConnHandle,
    ) {
        if !self.again && self.written.as_ref() == Some(&work) {
            return;
        }
        let Some(conversation) = handle.0.read().await.conversation_id else {
            return;
        };
        match self.save(work, conversation, db, manager, handle).await {
            Ok(true) => {
                crate::commands::conversation_ops::emit_conversation_upsert(
                    &handle.1,
                    db,
                    conversation,
                )
                .await;
            }
            Ok(false) => {}
            Err(e) => tracing::warn!(target: "codeg_lib::acp::lifecycle",
                conversation_id = conversation,
                error = %e,
                "[lifecycle] what runs behind a conversation was not saved"
            ),
        }
    }

    /// Put `work` on the row; whether that changed it. When the conversation
    /// goes on at another connection, what ran behind this one went with it: it
    /// takes back what it wrote, and leaves what the other has written.
    async fn save(
        &mut self,
        work: Vec<BackgroundWork>,
        conversation: i32,
        db: &DatabaseConnection,
        manager: &ConnectionManager,
        (state, _): &ConnHandle,
    ) -> Result<bool, DbError> {
        let (conn_id, kind) = {
            let state = state.read().await;
            (state.connection_id.clone(), state.agent_type)
        };
        let (speaks, _held) = manager.hold_say(db, conversation, &conn_id, kind).await?;
        if speaks {
            let changed = conversation_service::set_background_work(db, conversation, &work).await?;
            self.written = Some(work);
            self.again = false;
            return Ok(changed);
        }
        let written = std::mem::take(self).written.unwrap_or_default();
        if written.is_empty() {
            return Ok(false);
        }
        let row = conversation_service::get_by_id(db, conversation).await?;
        if row.background_work != written {
            return Ok(false);
        }
        conversation_service::set_background_work(db, conversation, &[]).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use codeg_protocol::agent::{AgentInstanceId, BackgroundTaskKind};
    use serde_json::json;
    use tokio::sync::RwLock;

    use super::*;
    use crate::acp::current_connection::testing::set_agent;
    use crate::acp::emit::emit_with_state;
    use crate::acp::session_state::SessionState;
    use crate::db::test_helpers;
    use crate::db::AppDatabase;
    use crate::models::{AgentType, DbConversationSummary};
    use crate::web::event_bridge::EventEmitter;

    /// A conversation on a connection, and the worker's part under test.
    struct Stage {
        db: AppDatabase,
        manager: ConnectionManager,
        conversation: i32,
        handle: ConnHandle,
        behind: BehindTheTurn,
    }

    impl Stage {
        async fn new() -> Self {
            let db = test_helpers::fresh_in_memory_db().await;
            let folder = test_helpers::seed_folder(&db, "/tmp/behind-the-turn").await;
            let conversation =
                test_helpers::seed_conversation(&db, folder, AgentType::ClaudeCode).await;
            let mut state = SessionState::new(
                "c1".to_owned(),
                AgentType::ClaudeCode,
                None,
                "test-window".to_owned(),
                None,
            );
            state.conversation_id = Some(conversation);
            Self {
                db,
                manager: ConnectionManager::new(),
                conversation,
                handle: (Arc::new(RwLock::new(state)), EventEmitter::Noop),
                behind: BehindTheTurn::default(),
            }
        }

        async fn told(&self) -> Vec<AcpEvent> {
            let state = self.handle.0.read().await;
            let told = state.in_process_events_retained_after(0);
            told.iter().map(|event| event.payload.clone()).collect()
        }

        /// The event is emitted, and the worker gets it as it went out.
        async fn hear(&mut self, event: AcpEvent) {
            emit_with_state(&self.handle.0, &self.handle.1, event).await;
            let told = self.told().await.pop().expect("emitted");
            let (db, manager) = (&self.db.conn, &self.manager);
            self.behind.note(&told, db, manager, &self.handle).await;
        }

        async fn task(&mut self, kind: &str, state: &str) {
            let delta = json!({ "type": "async_task", "delta": {
                "task_id": kind, "spawned": true, "name": format!("the {kind}"),
                "task_type": kind, "state": state,
            }});
            self.hear(serde_json::from_value(delta).expect("a delta")).await;
        }

        async fn turn_ends(&mut self, stop_reason: &str) {
            self.hear(AcpEvent::TurnComplete {
                origin: Default::default(),
                agents_at_work: false,
                failure: None,
                session_id: "s".into(),
                stop_reason: stop_reason.into(),
                agent_type: "claude_code".into(),
            })
            .await;
        }

        /// The time to go on is over.
        async fn runs_out(&mut self) {
            assert!(self.behind.tell_at.is_some(), "an end is held back");
            let (db, manager) = (&self.db.conn, &self.manager);
            self.behind.tell(db, manager, &self.handle).await;
        }

        async fn row(&self) -> DbConversationSummary {
            conversation_service::get_by_id(&self.db.conn, self.conversation)
                .await
                .expect("row")
        }

        async fn behind_it(&self) -> Vec<String> {
            let work = self.row().await.background_work;
            work.into_iter().map(|work| work.name).collect()
        }

        /// How often "finished" was told late.
        async fn told_late(&self) -> usize {
            let told = self.told().await;
            told.iter()
                .filter(|event| matches!(event, AcpEvent::BackgroundWorkEnded { .. }))
                .count()
        }
    }

    #[tokio::test]
    async fn an_end_with_an_agent_at_work_is_told_when_that_has_ended() {
        let mut stage = Stage::new().await;
        stage.task("agent", "running").await;
        stage.turn_ends("end_turn").await;
        assert!(matches!(
            stage.told().await.last(),
            Some(AcpEvent::TurnComplete { agents_at_work: true, .. })
        ));
        assert!(stage.behind.tell_at.is_none());
        assert_eq!(
            stage.row().await.background_work,
            [BackgroundWork::new(BackgroundTaskKind::Agent, "the agent")]
        );

        // It has ended, and the row waits as long as the notice does.
        stage.task("agent", "completed").await;
        assert_eq!(stage.behind_it().await, ["the agent"]);
        assert_eq!(stage.told_late().await, 0);
        stage.runs_out().await;
        assert!(stage.behind_it().await.is_empty());
        assert_eq!(stage.told_late().await, 1);
        assert!(stage.behind.tell_at.is_none());
    }

    #[tokio::test]
    async fn the_agents_own_turn_tells_its_end_itself() {
        let mut stage = Stage::new().await;
        stage.task("agent", "running").await;
        stage.turn_ends("end_turn").await;
        stage.task("agent", "completed").await;
        stage.handle.0.write().await.agent_initiated_turn = true;
        stage.runs_out().await;
        assert_eq!(stage.told_late().await, 0);

        stage.turn_ends("end_turn").await;
        assert!(matches!(
            stage.told().await.last(),
            Some(AcpEvent::TurnComplete { agents_at_work: false, .. })
        ));
        assert!(stage.behind.tell_at.is_none());
    }

    #[tokio::test]
    async fn a_command_left_running_holds_nothing_back() {
        let mut stage = Stage::new().await;
        stage.task("shell", "running").await;
        stage.turn_ends("end_turn").await;
        assert!(matches!(
            stage.told().await.last(),
            Some(AcpEvent::TurnComplete { agents_at_work: false, .. })
        ));
        assert_eq!(stage.behind_it().await, ["the shell"]);
        stage.task("shell", "completed").await;
        assert!(stage.behind.tell_at.is_none());
        assert!(stage.behind_it().await.is_empty());
    }

    #[tokio::test]
    async fn a_stopped_turn_holds_nothing_back() {
        let mut stage = Stage::new().await;
        stage.task("agent", "running").await;
        stage.turn_ends("cancelled").await;
        stage.task("agent", "stopped").await;
        assert!(stage.behind.tell_at.is_none());
        assert!(stage.behind_it().await.is_empty());
    }

    #[tokio::test]
    async fn an_agent_that_is_gone_leaves_nothing_behind() {
        let mut stage = Stage::new().await;
        let gone = || AcpEvent::StatusChanged {
            status: ConnectionStatus::Disconnected,
        };
        stage.task("agent", "running").await;
        stage.turn_ends("end_turn").await;
        stage.task("agent", "stopped").await;
        stage.hear(gone()).await;
        assert!(stage.behind.tell_at.is_none(), "there is no end to tell");
        assert!(stage.behind_it().await.is_empty());

        // Cut off by a quit, the row keeps what was lost.
        let mut stage = Stage::new().await;
        stage.task("agent", "running").await;
        let now = chrono::Utc::now();
        let marked =
            conversation_service::mark_cut_off(&stage.db.conn, stage.conversation, now).await;
        assert!(marked.expect("mark"));
        stage.hear(gone()).await;
        assert_eq!(stage.behind_it().await, ["the agent"]);
    }

    /// What ran behind a connection goes with it, but not what the one that
    /// has the conversation since runs there.
    #[tokio::test]
    async fn a_connection_that_was_left_takes_back_only_what_it_wrote() {
        for noted_since in [false, true] {
            let mut stage = Stage::new().await;
            stage.task("shell", "running").await;
            assert_eq!(stage.behind_it().await, ["the shell"]);
            let (db, id) = (stage.db.conn.clone(), stage.conversation);
            set_agent(&db, id, AgentType::Codex, None).await;
            let since = [BackgroundWork::new(BackgroundTaskKind::Shell, "the server")];
            if noted_since {
                conversation_service::set_background_work(&db, id, &since)
                    .await
                    .expect("noted");
            }
            stage
                .hear(AcpEvent::ConnectionReplaced {
                    by_connection_id: "c2".into(),
                    instance: AgentInstanceId::default_for(AgentType::Codex),
                })
                .await;
            let left = usize::from(noted_since);
            assert_eq!(stage.row().await.background_work, since[..left]);

            // What it says after that isn't the conversation's either.
            stage.task("shell", "completed").await;
            stage.turn_ends("end_turn").await;
            assert_eq!(stage.row().await.background_work, since[..left]);
        }
    }

    /// Going on with a cut-off conversation ends what was lost with it.
    #[tokio::test]
    async fn a_turn_after_the_cut_off_leaves_what_it_left() {
        let mut stage = Stage::new().await;
        let (db, id) = (stage.db.conn.clone(), stage.conversation);
        let lost = [BackgroundWork::new(BackgroundTaskKind::Agent, "Review")];
        conversation_service::set_background_work(&db, id, &lost)
            .await
            .expect("lost");
        conversation_service::mark_cut_off(&db, id, chrono::Utc::now())
            .await
            .expect("mark");
        let opened = AcpEvent::SessionStarted {
            session_id: "s".into(),
        };
        stage.hear(opened).await;
        assert_eq!(stage.behind_it().await, ["Review"]);

        let taken = conversation_service::take_cut_off(&db, id).await;
        assert!(taken.expect("taken").is_some());
        stage.turn_ends("end_turn").await;
        assert!(stage.behind_it().await.is_empty());
    }

    /// Another sub-agent started as the end was about to be told, and its
    /// event hasn't come to the worker yet.
    #[tokio::test]
    async fn an_agent_that_started_meanwhile_is_waited_for() {
        let mut stage = Stage::new().await;
        stage.task("agent", "running").await;
        stage.turn_ends("end_turn").await;
        stage.task("agent", "completed").await;
        let another = json!({ "type": "async_task", "delta": {
            "task_id": "another", "spawned": true, "name": "another",
            "task_type": "agent", "state": "running",
        }});
        let another = serde_json::from_value(another).expect("a delta");
        emit_with_state(&stage.handle.0, &stage.handle.1, another).await;
        stage.runs_out().await;
        assert_eq!(stage.told_late().await, 0);
        assert_eq!(stage.behind_it().await, ["another"]);

        let ended = json!({ "type": "async_task", "delta": {
            "task_id": "another", "spawned": false, "state": "completed",
        }});
        stage.hear(serde_json::from_value(ended).expect("a delta")).await;
        stage.runs_out().await;
        assert_eq!(stage.told_late().await, 1);
        assert!(stage.behind_it().await.is_empty());
    }

    /// A conversation the agent runs through Codeg is a sub-agent of it too.
    #[tokio::test]
    async fn a_delegated_conversation_is_waited_for() {
        let mut stage = Stage::new().await;
        let runs = |running| AcpEvent::DelegationChildRunning {
            child_connection_id: "child".into(),
            running,
        };
        stage.hear(runs(true)).await;
        stage
            .hear(AcpEvent::DelegationStarted {
                parent_connection_id: "c1".into(),
                parent_tool_use_id: "call".into(),
                child_connection_id: "child".into(),
                child_conversation_id: 99,
                agent_type: AgentType::Codex,
                task_preview: "Review the diff".into(),
                task_id: "task".into(),
                assistant_id: None,
                assistant_name: None,
                bot_uid: None,
            })
            .await;
        stage.turn_ends("end_turn").await;
        assert!(matches!(
            stage.told().await.last(),
            Some(AcpEvent::TurnComplete { agents_at_work: true, .. })
        ));
        assert_eq!(stage.behind_it().await, ["Review the diff"]);

        stage.hear(runs(false)).await;
        stage.runs_out().await;
        assert_eq!(stage.told_late().await, 1);
        assert!(stage.behind_it().await.is_empty());
    }

    /// A turn that failed says so itself, and is not finished later: a
    /// prompt's, and one of the agent's own.
    #[tokio::test]
    async fn a_failed_turn_holds_nothing_back() {
        for by_agent in [false, true] {
            let mut stage = Stage::new().await;
            stage.task("agent", "running").await;
            {
                let mut state = stage.handle.0.write().await;
                state.turn_in_flight = !by_agent;
                state.agent_initiated_turn = by_agent;
            }
            let record = json!({ "type": "session_failure", "record": {
                "id": "f1", "revision": 1, "category": "other", "severity": "error",
                "title": "The model is overloaded",
            }});
            stage.hear(serde_json::from_value(record).expect("a failure")).await;
            stage.turn_ends("end_turn").await;
            let told = stage.told().await;
            let Some(AcpEvent::TurnComplete { agents_at_work, failure, .. }) = told.last() else {
                panic!("no end told: {told:?}");
            };
            assert!(!agents_at_work);
            assert_eq!(failure.as_deref(), Some("The model is overloaded"));
            stage.task("agent", "completed").await;
            assert!(stage.behind.tell_at.is_none());
        }
    }
}
