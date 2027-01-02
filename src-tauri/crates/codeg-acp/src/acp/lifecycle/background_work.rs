//! What runs behind a conversation once its turn has ended, kept on its row
//! (`conversation.background_work`), and the "finished" a turn's end held back
//! for it (`TurnComplete::agents_at_work`). A turn that ended well also takes
//! away the offer to continue that a quit or a crash left
//! (`conversation.cut_off_at`), unless there is something to continue still.

use std::time::Duration;

use chrono::{DateTime, Utc};
use sea_orm::DatabaseConnection;
use tokio::time::Instant;

use super::{turn_end_status, ConnHandle};
use crate::acp::connection::session_host::turn_in_flight;
use crate::acp::emit::emit_with_state_built;
use crate::acp::manager::ConnectionManager;
use crate::acp::types::{AcpEvent, ConnectionStatus};
use crate::db::entities::conversation::ConversationStatus;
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
        AcpEvent::AgentsAtWork { .. }
        | AcpEvent::BackgroundActivity { .. }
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

/// Whether a turn ended, and well.
fn ended_well(event: &AcpEvent) -> bool {
    let AcpEvent::TurnComplete {
        stop_reason,
        failure,
        ..
    } = event
    else {
        return false;
    };
    turn_end_status(stop_reason, failure.as_deref()) == Some(ConversationStatus::PendingReview)
}

/// One connection's part of it.
pub(super) struct BehindTheTurn {
    /// When it began: a mark set since is a quit's.
    since: DateTime<Utc>,
    /// What this connection last wrote on the row.
    written: Option<Vec<BackgroundWork>>,
    /// The next write goes out even with nothing new.
    again: bool,
    /// A turn ended well since the last write, and none runs.
    ended_well: bool,
    /// The last turn's end was held back.
    held: bool,
    /// When that is told, unless the agent goes on before.
    tell_at: Option<Instant>,
}

impl Default for BehindTheTurn {
    fn default() -> Self {
        Self {
            since: Utc::now(),
            written: None,
            again: false,
            ended_well: false,
            held: false,
            tell_at: None,
        }
    }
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
        let (work, mail, asks) = {
            let state = handle.0.read().await;
            // A turn of the agent's own may end as a message waits for its turn.
            self.ended_well = ended_well(event) && !turn_in_flight(&state);
            (state.background_work(), state.agents_mail, state.agents_asks)
        };
        let awaited = work.iter().any(BackgroundWork::is_awaited);
        if self.held && !awaited && mail {
            // What an agent of its own has to say begins the next turn.
            self.tell_at = None;
            return;
        }
        if self.held && !awaited && !asks {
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
            waits = !runs
                && (state.awaits_message() || work.iter().any(BackgroundWork::is_awaited));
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
        let conversation = {
            let state = handle.0.read().await;
            // Opened, and no message sent yet: what runs here isn't on the row,
            // but the agent may have dealt with what was lost.
            let opened = self.ended_well.then(|| state.known_conversation_id());
            state.conversation_id.or(opened.flatten())
        };
        let Some(conversation) = conversation else {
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
        let (conn_id, kind, is_linked) = {
            let state = state.read().await;
            let is_linked = state.conversation_id.is_some();
            (state.connection_id.clone(), state.agent_type, is_linked)
        };
        let (speaks, _held) = manager.hold_say(db, conversation, &conn_id, kind).await?;
        if speaks {
            let settled = std::mem::take(&mut self.ended_well)
                && self.settle_mark(db, conversation, &work).await?;
            if !is_linked {
                return Ok(settled);
            }
            let changed = conversation_service::set_background_work(db, conversation, &work).await?;
            self.written = Some(work);
            self.again = false;
            return Ok(settled || changed);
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

    /// A turn ended well: nothing is left to continue of what was cut off
    /// before. A quit that has marked the conversation since takes `work`, which
    /// the turn left running, along with it: that stays offered.
    async fn settle_mark(
        &self,
        db: &DatabaseConnection,
        conversation: i32,
        work: &[BackgroundWork],
    ) -> Result<bool, DbError> {
        if !work.is_empty() {
            let row = conversation_service::get_by_id(db, conversation).await?;
            if row.cut_off_at.is_some_and(|at| at >= self.since) {
                return Ok(false);
            }
        }
        conversation_service::drop_cut_off(db, conversation).await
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
    use crate::acp::types::AgentAtWork;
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

    /// The offer to continue is on the row, with a sub-agent that was lost, since
    /// `at`. `status` is what its last turn left there.
    async fn cut_off(stage: &Stage, status: ConversationStatus, at: DateTime<Utc>) {
        use crate::db::entities::conversation;
        use sea_orm::{ActiveModelTrait, Set};
        let lost = [BackgroundWork::new(BackgroundTaskKind::Agent, "Review")];
        conversation::ActiveModel {
            id: Set(stage.conversation),
            status: Set(status),
            cut_off_at: Set(Some(at)),
            background_work: Set(BackgroundWork::to_json(&lost)),
            ..Default::default()
        }
        .update(&stage.db.conn)
        .await
        .expect("cut off");
    }

    /// The agent begins a turn by itself, and it ends.
    async fn runs_its_own_turn(stage: &mut Stage, failure: Option<&str>) {
        {
            let mut state = stage.handle.0.write().await;
            assert!(state.begin_agent_initiated_turn());
        }
        if let Some(failure) = failure {
            let record = json!({ "type": "session_failure", "record": {
                "id": "f1", "revision": 1, "category": "other", "severity": "error",
                "title": failure,
            }});
            stage.hear(serde_json::from_value(record).expect("a failure")).await;
        }
        stage.turn_ends("end_turn").await;
    }

    /// Opened again, the agent hears by itself that a sub-agent of its was lost,
    /// and answers that. There is nothing more to say about it. Nobody has sent it
    /// a message since.
    #[tokio::test]
    async fn the_agents_own_turn_after_lost_work_takes_the_offer_away() {
        let before = Utc::now() - chrono::Duration::minutes(1);
        for (status, failure, offered) in [
            (ConversationStatus::PendingReview, None, false),
            (ConversationStatus::PendingReview, Some("Overloaded"), true),
            // The turn itself was cut off: a word on the sub-agent doesn't
            // finish that.
            (ConversationStatus::Cancelled, None, true),
        ] {
            let mut stage = Stage::new().await;
            {
                let mut state = stage.handle.0.write().await;
                state.opened_conversation_id = state.conversation_id.take();
            }
            cut_off(&stage, status.clone(), before).await;
            runs_its_own_turn(&mut stage, failure).await;
            let row = stage.row().await;
            assert_eq!(row.cut_off_at.is_some(), offered, "{status:?} {failure:?}");
            assert_eq!(row.background_work.is_empty(), !offered);
        }
    }

    /// What that turn starts runs; it wasn't lost.
    #[tokio::test]
    async fn work_of_the_agents_own_turn_is_not_what_was_lost() {
        let mut stage = Stage::new().await;
        let before = Utc::now() - chrono::Duration::minutes(1);
        cut_off(&stage, ConversationStatus::PendingReview, before).await;
        stage.task("shell", "running").await;
        assert_eq!(stage.behind_it().await, ["Review"]);
        runs_its_own_turn(&mut stage, None).await;
        assert_eq!(stage.row().await.cut_off_at, None);
        assert_eq!(stage.behind_it().await, ["the shell"]);
    }

    /// A quit marks the turns that run before it closes anything. One that ends
    /// by itself in that moment wasn't cut off; what it leaves running is.
    #[tokio::test]
    async fn a_turn_that_ends_well_as_codeg_quits_is_not_offered() {
        for (stop_reason, leaves, offered) in [
            ("end_turn", false, false),
            ("end_turn", true, true),
            ("cancelled", false, true),
        ] {
            let mut stage = Stage::new().await;
            stage.handle.0.write().await.turn_in_flight = true;
            if leaves {
                stage.task("agent", "running").await;
            }
            let (db, id) = (stage.db.conn.clone(), stage.conversation);
            let marked = conversation_service::mark_cut_off(&db, id, Utc::now()).await;
            assert!(marked.expect("mark"));
            stage.turn_ends(stop_reason).await;
            let row = stage.row().await;
            assert_eq!(row.cut_off_at.is_some(), offered, "{stop_reason}, leaves: {leaves}");
            assert_eq!(row.background_work.len(), usize::from(leaves));
        }
    }

    /// A message was admitted while the agent ran a turn of its own, and that one
    /// ends: the message's turn is still to come, and the quit cut it off.
    #[tokio::test]
    async fn the_end_of_the_turn_before_says_nothing_of_the_one_that_was_cut_off() {
        let mut stage = Stage::new().await;
        {
            let mut state = stage.handle.0.write().await;
            assert!(state.begin_agent_initiated_turn());
            state.turn_in_flight = true;
        }
        let (db, id) = (stage.db.conn.clone(), stage.conversation);
        let marked = conversation_service::mark_cut_off(&db, id, Utc::now()).await;
        assert!(marked.expect("mark"));
        stage.turn_ends("end_turn").await;
        assert!(stage.row().await.cut_off_at.is_some());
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

    /// An agent the conversation started through Codeg is a sub-agent of it too.
    #[tokio::test]
    async fn an_agent_it_started_is_waited_for() {
        let mut stage = Stage::new().await;
        let left = |names: &[&str]| AcpEvent::AgentsAtWork {
            agents: names
                .iter()
                .map(|name| AgentAtWork {
                    conversation_id: 99,
                    title: (*name).to_owned(),
                })
                .collect(),
            mail: false,
            asks: false,
        };
        stage.hear(left(&["review"])).await;
        stage.turn_ends("end_turn").await;
        assert!(matches!(
            stage.told().await.last(),
            Some(AcpEvent::TurnComplete { agents_at_work: true, .. })
        ));
        assert_eq!(stage.behind_it().await, ["review"]);

        stage.hear(left(&[])).await;
        stage.runs_out().await;
        assert_eq!(stage.told_late().await, 1);
        assert!(stage.behind_it().await.is_empty());
    }

    /// What sets the conversation going again as a message: word from an agent,
    /// or the user's answer to a question.
    #[tokio::test]
    async fn a_message_still_to_come_is_waited_for() {
        for (mail, asks) in [(true, false), (false, true)] {
            let mut stage = Stage::new().await;
            let left = |mail, asks| AcpEvent::AgentsAtWork {
                agents: Vec::new(),
                mail,
                asks,
            };
            stage.hear(left(mail, asks)).await;
            stage.turn_ends("end_turn").await;
            assert!(matches!(
                stage.told().await.last(),
                Some(AcpEvent::TurnComplete { agents_at_work: true, .. })
            ));
            assert!(stage.behind.tell_at.is_none());

            stage.hear(left(false, false)).await;
            stage.runs_out().await;
            assert_eq!(stage.told_late().await, 1);
        }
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
