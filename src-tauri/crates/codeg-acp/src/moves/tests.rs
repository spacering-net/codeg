//! The move engine end to end: a fake runtime, tempdir stores, an in-memory
//! database. Never the real home.

mod keep_all;
mod other_agent;

use std::fs;
use std::path::{Path, PathBuf};

use codeg_history::parsers::claude::ClaudeParser;
use codeg_history::parsers::AgentParser;
use codeg_history::segments::SegmentStore;
use codeg_protocol::agent::{
    AgentInstanceId, CredentialBinding, DispatchOutcome, Failure, FailureClass, HandoffReason,
    Ineligible, Item, ItemBody, ItemId, ItemStatus, LastRoute, LimitHit, LimitKind, LimitScope,
    MoveActor, MoveError, MoveMethod, MoveOutcome, MovePlan, MoveReason, OutReason, PickReason,
    ProviderBinding, RefuseReason, SwitchStart, TurnId, UserBlock, UserMessageSource,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, IntoActiveModel, QueryFilter,
    QueryOrder, Set,
};

use super::handoff::estimate_tokens;
use super::history::tests::{assistant, user};
use super::record::{self, MoveRow, NewMove};
use super::store::tests::launch_of;
use super::store::{CLAUDE_CONFIG_DIR, CODEX_HOME, PI_AGENT_DIR, PI_SESSION_DIR};
use super::*;
use crate::agents::catalog;
use crate::db::entities::conversation;
use crate::db::entities::conversation_instance_move::{self, MoveStatus};
use crate::db::service::conversation_source_service::{self, NextSource};
use crate::db::test_helpers::{
    fresh_in_memory_db, own_conversation_ids, seed_conversation, seed_folder,
};
use crate::db::AppDatabase;
use crate::driver::shell::NativeFileCheck;
use crate::driver::TurnRef;
use crate::models::agent::AgentType;

const CLAUDE_ID: &str = "5d0f4c1e-0000-4000-8000-000000000001";
const BUCKET: &str = "-Users-demo-app";
const PI_ID: &str = "0f3c1d2e-2222-4000-8000-000000000001";
const ROOT: &str = "019a0000-0000-7000-8000-0000000000c0";
const DAY: &str = "sessions/2026/12/20";
/// The conversation's latest turn.
const HELD: &str = "held";

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// `instance`'s launch with its home variable `var` at `dir` (a Pi one also
/// names its session dir, `<dir>/sessions`, as the resolver does).
fn launch(
    instance: &AgentInstanceId,
    var: &str,
    dir: &Path,
) -> codeg_protocol::agent::ResolvedLaunch {
    let sessions = dir.join("sessions");
    let mut home = vec![(var, dir)];
    if var == PI_AGENT_DIR {
        home.push((PI_SESSION_DIR, sessions.as_path()));
    }
    launch_of(instance, &home, &[])
}

/// What a move row records for `instance`'s store with `var` at `dir`.
fn store_of(instance: &AgentInstanceId, var: &str, dir: &Path) -> SegmentStore {
    NativeStore::of_launch(&launch(instance, var, dir)).unwrap().segment
}

/// The variable that names `kind`'s folder; for a kind that has none, one that
/// says nothing.
fn home_var(kind: AgentType) -> &'static str {
    let record = catalog::record(kind).unwrap();
    record.instance_home_var().unwrap_or("NO_HOME")
}

fn view(instance: &AgentInstanceId, var: &str, dir: &Path) -> InstanceView {
    InstanceView {
        launch: launch(instance, var, dir),
        ready: true,
        provider: None,
        route: None,
    }
}

fn work(kind: AgentType) -> AgentInstanceId {
    AgentInstanceId::new(kind, "work").unwrap()
}

fn turn(id: &str) -> TurnRef {
    TurnRef {
        turn_id: TurnId::new(id),
        attempt: 1,
    }
}

fn append(path: &Path, text: &str) {
    let mut now = fs::read_to_string(path).unwrap();
    now.push_str(text);
    fs::write(path, now).unwrap();
}

/// A message of the user's.
fn says(text: &str) -> Vec<PromptInputBlock> {
    vec![PromptInputBlock::Text {
        text: text.to_owned(),
    }]
}

/// A move between turns that the user asked for.
fn by_hand() -> MoveOpts {
    MoveOpts::new(MoveReason::Manual)
}

/// A move by the rules of the turn that is held, which goes on with
/// `first_message`.
fn by_the_rules(first_message: Option<&str>) -> MoveOpts {
    MoveOpts {
        actor: MoveActor::Unattended,
        expected_turn: Some(turn(HELD)),
        because: Some(OutReason::UsageLimit),
        first_message: first_message.map(says),
        ..MoveOpts::new(MoveReason::Switched)
    }
}

/// What starts over because the source couldn't read what the session holds.
fn refused() -> MoveOpts {
    MoveOpts::new(MoveReason::HistoryRefused)
}

fn claude_line(session: &str, text: &str) -> String {
    format!(
        "{}\n",
        serde_json::json!({
            "type": "user",
            "sessionId": session,
            "version": "2.1.0",
            "message": {"role": "user", "content": text}
        })
    )
}

fn claude_file(config: &Path, session: &str) -> PathBuf {
    config.join(format!("projects/{BUCKET}/{session}.jsonl"))
}

fn rollout(home: &Path, stamp: &str, ids: &str) -> PathBuf {
    home.join(format!("{DAY}/rollout-2026-12-20T{stamp}-{ids}.jsonl"))
}

fn meta(payload: serde_json::Value) -> String {
    format!(
        "{}\n",
        serde_json::json!({"type": "session_meta", "payload": payload})
    )
}

fn transcript() -> Vec<Item> {
    let item = |id: &str, body| Item {
        id: ItemId::new(id),
        turn_id: None,
        parent_id: None,
        status: ItemStatus::Completed,
        at: None,
        body,
    };
    vec![
        item(
            "u1",
            ItemBody::UserMessage {
                source: UserMessageSource::Prompt,
                content: vec![UserBlock::Text {
                    text: "hello there".to_owned(),
                }],
                op_id: None,
            },
        ),
        item(
            "r1",
            ItemBody::Reasoning {
                text: "private reasoning".to_owned(),
            },
        ),
        item(
            "a1",
            ItemBody::AssistantText {
                text: "General Kenobi".to_owned(),
            },
        ),
    ]
}

struct Harness {
    root: tempfile::TempDir,
    db: AppDatabase,
    folder: i32,
    runtime: FakeMoveRuntime,
}

impl Harness {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let db = fresh_in_memory_db().await;
        own_conversation_ids(&db).await;
        let folder = seed_folder(&db, &root.path().to_string_lossy()).await;
        let runtime = FakeMoveRuntime::new();
        runtime.set(|state| {
            state.items = transcript();
            state.live.latest_turn = Some(turn(HELD));
        });
        Self {
            root,
            db,
            folder,
            runtime,
        }
    }

    fn dir(&self, name: &str) -> PathBuf {
        let dir = self.root.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn instance(&self, id: &AgentInstanceId, var: &str, dir: &Path) {
        let view = view(id, var, dir);
        self.runtime.set(|state| {
            state.views.insert(id.clone(), view);
        });
    }

    async fn conversation(&self, kind: AgentType, external_id: Option<&str>) -> i32 {
        let id = seed_conversation(&self.db, self.folder, kind).await;
        if let Some(external_id) = external_id {
            let mut row = self.conv(id).await.into_active_model();
            row.external_id = Set(Some(external_id.to_owned()));
            row.update(&self.db.conn).await.unwrap();
        }
        id
    }

    async fn conv(&self, id: i32) -> conversation::Model {
        conversation::Entity::find_by_id(id)
            .one(&self.db.conn)
            .await
            .unwrap()
            .unwrap()
    }

    async fn put_on(&self, id: i32, instance: &AgentInstanceId) {
        let mut row = self.conv(id).await.into_active_model();
        row.agent_instance = Set(record::instance_column(instance));
        row.update(&self.db.conn).await.unwrap();
    }

    async fn rows(&self, id: i32) -> Vec<MoveRow> {
        conversation_instance_move::Entity::find()
            .filter(conversation_instance_move::Column::ConversationId.eq(id))
            .order_by_asc(conversation_instance_move::Column::Seq)
            .all(&self.db.conn)
            .await
            .unwrap()
    }

    async fn move_to(
        &self,
        id: i32,
        target: &AgentInstanceId,
        opts: MoveOpts,
    ) -> Result<MoveOutcome, MoveError> {
        continue_under(&self.db.conn, &self.runtime, id, target, opts).await
    }

    async fn send(&self, id: i32, message: &str) -> HandoffSend {
        commit_pending_handoff_on_send(&self.db.conn, &self.runtime, id, &says(message))
            .await
            .unwrap()
    }

    /// Claude: A (the default instance) holds the session, B (`work`) has
    /// another folder. Returns the conversation and both config dirs.
    async fn claude(&self) -> (i32, PathBuf, PathBuf) {
        let a = self.dir("claude-a");
        let b = self.dir("claude-b");
        write(&claude_file(&a, CLAUDE_ID), &claude_line(CLAUDE_ID, "hello there"));
        self.instance(
            &AgentInstanceId::default_for(AgentType::ClaudeCode),
            CLAUDE_CONFIG_DIR,
            &a,
        );
        self.instance(&work(AgentType::ClaudeCode), CLAUDE_CONFIG_DIR, &b);
        let conv = self
            .conversation(AgentType::ClaudeCode, Some(CLAUDE_ID))
            .await;
        (conv, a, b)
    }

    /// The same, and B is on A's folder.
    async fn claude_shared(&self) -> (i32, PathBuf) {
        let (conv, a, _) = self.claude().await;
        self.instance(&work(AgentType::ClaudeCode), CLAUDE_CONFIG_DIR, &a);
        (conv, a)
    }

    /// Codex: A (the default instance) holds the thread `ROOT`, B (`work`) is on
    /// its folder and runs on `provider`. Returns the conversation and the home.
    async fn codex_shared(&self, provider: Option<&str>) -> (i32, PathBuf) {
        let a = self.dir("codex");
        write(
            &rollout(&a, "09-00-00", ROOT),
            &meta(serde_json::json!({"id": ROOT, "model_provider": "openai"})),
        );
        self.instance(&AgentInstanceId::default_for(AgentType::Codex), CODEX_HOME, &a);
        self.instance(&work(AgentType::Codex), CODEX_HOME, &a);
        self.runtime.set(|state| {
            let view = state.views.get_mut(&work(AgentType::Codex)).unwrap();
            view.provider = provider.map(str::to_owned);
        });
        (self.conversation(AgentType::Codex, Some(ROOT)).await, a)
    }

    async fn plan(&self, id: i32, target: &AgentInstanceId) -> MovePlan {
        move_plan(&self.db.conn, &self.runtime, id, target).await.unwrap()
    }

    /// The sessions that were opened, or tried.
    fn opened(&self) -> Vec<ResumePlan> {
        let calls = self.runtime.calls().into_iter();
        calls
            .filter_map(|call| match call {
                FakeMoveCall::ResumeUnder { plan, .. } => Some(plan),
                _ => None,
            })
            .collect()
    }

    /// What the last new session was sent first: the handoff, the message.
    fn sent(&self) -> (String, String) {
        self.runtime
            .calls()
            .into_iter()
            .rev()
            .find_map(|call| match call {
                FakeMoveCall::SendHandoff {
                    handoff,
                    first_message,
                    ..
                } => Some((handoff, first_message)),
                _ => None,
            })
            .expect("a first message")
    }

    /// Why the conversation is on the source it is on.
    async fn kept_reason(&self, id: i32) -> Option<PickReason> {
        let row = conversation_source_service::get(&self.db.conn, id).await.unwrap();
        row.as_ref().and_then(conversation_source_service::reason_of)
    }

    /// The conversation's last move: its method and its status.
    async fn last_move(&self, id: i32) -> (String, MoveStatus) {
        let last = self.rows(id).await.pop().unwrap();
        (last.method, last.status)
    }
}

fn outcome(method: MoveMethod, pending: bool) -> MoveOutcome {
    MoveOutcome {
        method,
        pending,
        not_whole: false,
        withdrawn_requests: 0,
        stopped_tasks: Vec::new(),
    }
}

fn new_session(segment: &str) -> ResumePlan {
    ResumePlan::NewSession {
        segment: segment.to_owned(),
        owner: None,
    }
}

fn returned(session: &str, segment: &str) -> ResumePlan {
    ResumePlan::Returned {
        session_id: session.to_owned(),
        store: None,
        segment: segment.to_owned(),
        owner: None,
    }
}

fn doesnt_open() -> MoveError {
    MoveError::Failed {
        message: "it doesn't open".to_owned(),
    }
}

// ---------------------------------------------------------------------------
// In one folder: the session itself
// ---------------------------------------------------------------------------

#[tokio::test]
async fn in_one_folder_the_session_goes_on_under_the_other_source() {
    let h = Harness::new().await;
    let (conv, dir) = h.claude_shared().await;
    let target = work(AgentType::ClaudeCode);
    let before = fs::read_to_string(claude_file(&dir, CLAUDE_ID)).unwrap();

    let done = h.move_to(conv, &target, by_hand()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::ResumeInGroup, false));
    assert_eq!(fs::read_to_string(claude_file(&dir, CLAUDE_ID)).unwrap(), before);
    let row = h.conv(conv).await;
    assert_eq!(row.agent_instance, Some(target.to_string()));
    assert_eq!(row.external_id.as_deref(), Some(CLAUDE_ID));
    let moves = h.rows(conv).await;
    assert_eq!(moves.len(), 1);
    let only = &moves[0];
    assert_eq!(only.status, MoveStatus::Committed);
    assert_eq!(only.seq, 1);
    assert_eq!(only.method, "resume_in_group");
    assert_eq!(only.reason, "manual");
    assert_eq!(only.actor, "interactive");
    assert_eq!(only.carried.as_deref(), Some("native"));
    assert_eq!(only.from_instance, "claude_code");
    assert_eq!(only.to_instance, target.to_string());
    assert_eq!(only.from_external_id.as_deref(), Some(CLAUDE_ID));
    assert_eq!(only.to_external_id.as_deref(), Some(CLAUDE_ID));
    assert_eq!(
        SegmentStore::from_json(AgentType::ClaudeCode, only.to_store.as_deref()),
        Some(store_of(&target, CLAUDE_CONFIG_DIR, &dir))
    );
    assert_eq!(
        h.runtime.calls(),
        vec![
            FakeMoveCall::Release(conv),
            FakeMoveCall::ResumeUnder {
                conversation_id: conv,
                target: target.clone(),
                plan: ResumePlan::Existing {
                    session_id: CLAUDE_ID.to_owned(),
                    store: None,
                },
                start: SwitchStart::default(),
            },
            FakeMoveCall::RestoreQueue(conv),
        ]
    );
}

#[tokio::test]
async fn an_agent_that_opens_a_session_by_its_file_is_told_which_it_is() {
    let h = Harness::new().await;
    let (conv, dir) = h.codex_shared(None).await;
    let done = h.move_to(conv, &work(AgentType::Codex), by_hand()).await;
    assert_eq!(done.unwrap(), outcome(MoveMethod::ResumeInGroup, false));
    let codex = ResumePlan::Existing {
        session_id: ROOT.to_owned(),
        store: Some(rollout(&dir, "09-00-00", ROOT)),
    };
    assert_eq!(h.opened(), [codex]);

    let h = Harness::new().await;
    let dir = h.dir("pi");
    let name = format!("sessions/--Users-demo-app--/2026-12-20T10-00-00-000Z_{PI_ID}.jsonl");
    let header = serde_json::json!({"type": "session", "id": PI_ID});
    write(&dir.join(&name), &format!("{header}\n"));
    h.instance(&AgentInstanceId::default_for(AgentType::Pi), PI_AGENT_DIR, &dir);
    h.instance(&work(AgentType::Pi), PI_AGENT_DIR, &dir);
    let conv = h.conversation(AgentType::Pi, Some(PI_ID)).await;
    let done = h.move_to(conv, &work(AgentType::Pi), by_hand()).await;
    assert_eq!(done.unwrap(), outcome(MoveMethod::ResumeInGroup, false));
    let pi = ResumePlan::Existing {
        session_id: PI_ID.to_owned(),
        store: Some(dir.join(&name)),
    };
    assert_eq!(h.opened(), [pi]);
}

#[tokio::test]
async fn an_agent_that_speaks_acp_goes_on_in_its_session_too() {
    for kind in [
        AgentType::OpenCode,
        AgentType::Gemini,
        AgentType::Trae,
        AgentType::CommandCode,
        AgentType::Cline,
    ] {
        let h = Harness::new().await;
        let dir = h.dir("shared");
        h.instance(&AgentInstanceId::default_for(kind), home_var(kind), &dir);
        h.instance(&work(kind), home_var(kind), &dir);
        let conv = h.conversation(kind, Some("s-1")).await;
        assert_eq!(h.plan(conv, &work(kind)).await, MovePlan::ResumeInGroup, "{kind}");
        let done = h.move_to(conv, &work(kind), by_hand()).await.unwrap();
        assert_eq!(done, outcome(MoveMethod::ResumeInGroup, false), "{kind}");
    }
}

#[tokio::test]
async fn a_session_that_doesnt_open_after_all_gives_way_to_a_new_one() {
    let h = Harness::new().await;
    let (conv, _) = h.claude_shared().await;
    let target = work(AgentType::ClaudeCode);
    h.runtime.set(|state| {
        state.reopen_error = Some(doesnt_open());
        state.saved_end = Some(ItemId::new("s0:claude:one:a1"));
    });
    let existing = ResumePlan::Existing {
        session_id: CLAUDE_ID.to_owned(),
        store: None,
    };
    let done = h.move_to(conv, &target, by_the_rules(Some("go on"))).await;
    assert_eq!(done.unwrap(), outcome(MoveMethod::FreshWithHandoff, false));
    assert_eq!(h.opened(), [existing, new_session("s1")]);
    let (handoff, message) = h.sent();
    assert!(handoff.contains("Assistant: General Kenobi"));
    assert_eq!(message, "go on");
    let row = h.rows(conv).await.remove(0);
    assert_eq!(row.method, "fresh_with_handoff");
    assert_eq!(row.reason, "switched");
    assert_eq!(row.carried.as_deref(), Some("recent"));
    assert_eq!(row.from_end.as_deref(), Some("s0:claude:one:a1"));
    assert_eq!(row.status, MoveStatus::Committed);
    let row = h.conv(conv).await;
    assert_eq!(row.agent_instance, Some(target.to_string()));
    assert_eq!(row.external_id.as_deref(), Some("fresh-session"));

    // With no message to go on with yet, it waits for one.
    let h = Harness::new().await;
    let (conv, _) = h.claude_shared().await;
    h.runtime.set(|state| state.reopen_error = Some(doesnt_open()));
    let done = h.move_to(conv, &target, by_hand()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::FreshWithHandoff, true));

    // The same where it only was to be opened again.
    let h = Harness::new().await;
    let (conv, _) = h.claude_shared().await;
    h.runtime.set(|state| state.reopen_error = Some(doesnt_open()));
    let home = AgentInstanceId::default_for(AgentType::ClaudeCode);
    let reopen = MoveOpts::new(MoveReason::Reopened);
    let done = h.move_to(conv, &home, reopen).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::FreshWithHandoff, true));
    assert_eq!(h.rows(conv).await[0].reason, "history_refused");
}

/// A session that doesn't open, or isn't taken, may be all there is of what was
/// said: a new one that knows nothing doesn't take its place.
#[tokio::test]
async fn no_new_session_begins_with_nothing_to_be_told() {
    let nothing = MoveError::Refused {
        reason: RefuseReason::NoHistory,
    };
    let home = AgentInstanceId::default_for(AgentType::ClaudeCode);
    for (messages, lost) in [(2, true), (0, false)] {
        let h = Harness::new().await;
        let (conv, _) = h.claude_shared().await;
        let mut row = h.conv(conv).await.into_active_model();
        row.message_count = Set(messages);
        row.update(&h.db.conn).await.unwrap();
        h.runtime.set(|state| {
            state.reopen_error = Some(doesnt_open());
            state.items.clear();
        });
        let reopen = MoveOpts::new(MoveReason::Reopened);
        let done = h.move_to(conv, &home, reopen).await;
        if !lost {
            assert_eq!(done.unwrap(), outcome(MoveMethod::FreshWithHandoff, true));
            continue;
        }
        assert_eq!(done, Err(nothing.clone()));
        assert_eq!(h.last_move(conv).await.1, MoveStatus::RolledBack);
        assert_eq!(h.opened().len(), 1, "no new one was opened");
        let row = h.conv(conv).await;
        assert_eq!(row.external_id.as_deref(), Some(CLAUDE_ID));

        let over = start_over(&h.db.conn, &h.runtime, conv, refused()).await;
        assert_eq!(over, Err(nothing.clone()));
        assert_eq!(h.rows(conv).await.len(), 1);
    }
}

#[tokio::test]
async fn when_no_session_opens_the_conversation_stays_where_it_was() {
    let refused = MoveError::Refused {
        reason: RefuseReason::Other,
    };
    // One that says no to how it is to be opened isn't the session's fault.
    for (error, tried) in [(doesnt_open(), 2), (refused, 1)] {
        let h = Harness::new().await;
        let (conv, _) = h.claude_shared().await;
        h.runtime.set(|state| state.resume_error = Some(error.clone()));
        let target = work(AgentType::ClaudeCode);
        let done = h.move_to(conv, &target, by_the_rules(Some("go on"))).await;
        assert_eq!(done, Err(error));
        assert_eq!(h.opened().len(), tried);
        let row = h.rows(conv).await.remove(0);
        assert_eq!(row.status, MoveStatus::RolledBack);
        assert_eq!(row.failure_code.as_deref(), Some("resume_failed"));
        let row = h.conv(conv).await;
        assert_eq!(row.agent_instance, None);
        assert_eq!(row.external_id.as_deref(), Some(CLAUDE_ID));
        assert!(h.runtime.calls().contains(&FakeMoveCall::RestoreQueue(conv)));
    }
}

/// `view` of a Codex source on `provider`: one of Codeg's model providers where the id
/// is Codeg's, else a login or the agent's own settings.
fn on_provider(mut view: InstanceView, provider: Option<&str>) -> InstanceView {
    view.provider = provider.map(str::to_owned);
    view.launch.provider_binding =
        provider
            .filter(|id| id.starts_with("codeg-"))
            .map(|id| ProviderBinding {
                provider: id.to_owned(),
                base_url: None,
            });
    view
}

/// How a conversation on the source `from`, whose thread names `session`, moves to `to`
/// in the same folder, whose `config.toml` is `config`; each with its provider.
async fn codex_plan(
    session: &str,
    from: (&AgentInstanceId, Option<&str>),
    to: (&AgentInstanceId, Option<&str>),
    config: &str,
) -> MovePlan {
    let h = Harness::new().await;
    let home = h.dir("codex");
    write(&home.join("config.toml"), config);
    write(
        &rollout(&home, "09-00-00", ROOT),
        &meta(serde_json::json!({"id": ROOT, "model_provider": session})),
    );
    for (instance, provider) in [from, to] {
        let view = on_provider(view(instance, CODEX_HOME, &home), provider);
        h.runtime.set(|state| {
            state.views.insert(instance.clone(), view);
        });
    }
    let conv = h.conversation(AgentType::Codex, Some(ROOT)).await;
    h.put_on(conv, from.0).await;
    h.plan(conv, to.0).await
}

/// Whatever service, account or key it is: what the target can't read it says.
#[tokio::test]
async fn a_codex_thread_goes_on_wherever_codex_opens_it() {
    let own = AgentInstanceId::default_for(AgentType::Codex);
    let (one, other) = ("codeg-0a1b2c3d4e", "codeg-5f6a7b8c9d");
    let defined = format!("[model_providers.{one}]\nbase_url = \"https://x.example\"\n");
    let wont = MovePlan::FreshWithHandoff {
        why: HandoffReason::ProviderMismatch,
    };
    let goes = MovePlan::ResumeInGroup;
    for (session, to, config, plan) in [
        ("openai", "openai", "", &goes),
        (one, one, "", &goes),
        (one, other, "", &goes),
        ("relay", other, "", &goes),
        ("openai", other, "", &goes),
        (one, "openai", "", &goes),
        // Codex's other own ones are nowhere else.
        ("ollama", other, "", &wont),
        // The login would go to whatever address the file has for it.
        ("relay", "openai", "", &wont),
        (one, "openai", defined.as_str(), &wont),
        (one, other, defined.as_str(), &goes),
    ] {
        let to_work = (&work(AgentType::Codex), Some(to));
        let planned = codex_plan(session, (&own, None), to_work, config).await;
        assert_eq!(&planned, plan, "{session} to {to}, {config:?}");
    }
    // The agent's own settings are taken as they are.
    let login = work(AgentType::Codex);
    for (session, on, config, plan) in [
        ("openai", None, "", &goes),
        ("relay", Some("relay"), "", &goes),
        ("openai", Some("relay"), "", &wont),
        (one, Some("relay"), "", &wont),
        // With a login of their own they are one like any other.
        (one, None, "", &goes),
        (one, None, defined.as_str(), &wont),
        (one, None, "not = [toml", &wont),
        ("relay", None, "", &wont),
    ] {
        let planned = codex_plan(session, (&login, None), (&own, on), config).await;
        assert_eq!(&planned, plan, "{session} to its own on {on:?}");
    }
}

#[tokio::test]
async fn a_session_another_conversation_has_on_the_target_isnt_taken_from_it() {
    for kind in [AgentType::ClaudeCode, AgentType::Gemini] {
        let h = Harness::new().await;
        let (conv, session) = match kind {
            AgentType::ClaudeCode => (h.claude_shared().await.0, CLAUDE_ID),
            _ => {
                let dir = h.dir("shared");
                h.instance(&AgentInstanceId::default_for(kind), home_var(kind), &dir);
                h.instance(&work(kind), home_var(kind), &dir);
                (h.conversation(kind, Some("s-1")).await, "s-1")
            }
        };
        let target = work(kind);
        assert_eq!(h.plan(conv, &target).await, MovePlan::ResumeInGroup, "{kind}");
        let holder = h.conversation(kind, None).await;
        h.put_on(holder, &target).await;
        let mut row = h.conv(holder).await.into_active_model();
        row.external_id = Set(Some(session.to_owned()));
        row.update(&h.db.conn).await.unwrap();

        assert_eq!(
            h.plan(conv, &target).await,
            MovePlan::FreshWithHandoff {
                why: HandoffReason::SessionTaken
            },
            "{kind}"
        );
        let done = h.move_to(conv, &target, by_hand()).await.unwrap();
        assert_eq!(done, outcome(MoveMethod::FreshWithHandoff, true), "{kind}");
        assert_eq!(
            h.send(conv, "carry on").await,
            HandoffSend::Committed(outcome(MoveMethod::FreshWithHandoff, false))
        );
        let went = h.conv(conv).await.external_id;
        assert_eq!(went.as_deref(), Some("fresh-session"), "{kind}");
        let stays = h.conv(holder).await.external_id;
        assert_eq!(stays.as_deref(), Some(session), "{kind}: the holder keeps it");
    }
}

// ---------------------------------------------------------------------------
// Else: a session it was in before, told what happened since
// ---------------------------------------------------------------------------

#[tokio::test]
async fn back_in_a_folder_the_conversation_goes_on_in_the_session_it_left_there() {
    let h = Harness::new().await;
    let (conv, _, b) = h.claude().await;
    let home = AgentInstanceId::default_for(AgentType::ClaudeCode);
    let target = work(AgentType::ClaudeCode);
    // `answer` is said, and saved last.
    let went_on = |id: &str, answer: &str| {
        h.runtime.set(|state| {
            state.items.push(assistant(id, answer));
            state.saved_end = Some(ItemId::new(id));
        });
    };
    went_on("s0:claude:one:a2", "Hello again");
    h.move_to(conv, &target, by_the_rules(Some("go on"))).await.unwrap();
    write(
        &claude_file(&b, "fresh-session"),
        &claude_line("fresh-session", "go on"),
    );
    went_on("s1:claude:two:a1", "Went on");

    // In the middle of a turn.
    let why = HandoffReason::OtherFolder;
    let back = MovePlan::ResumeWithHandoff { why };
    assert_eq!(h.plan(conv, &home).await, back);
    let done = h.move_to(conv, &home, by_the_rules(Some("and then"))).await;
    assert_eq!(done.unwrap(), outcome(MoveMethod::ResumeWithHandoff, false));
    assert_eq!(h.opened().last(), Some(&returned(CLAUDE_ID, "s2")));
    let (told, message) = h.sent();
    assert!(told.contains("What happened since your last message here"), "{told}");
    assert!(told.contains("Assistant: Went on"), "{told}");
    assert!(!told.contains("Hello again"), "it knows that: {told}");
    assert_eq!(message, "and then");
    assert_eq!(h.conv(conv).await.external_id.as_deref(), Some(CLAUDE_ID));
    let row = h.rows(conv).await.remove(1);
    assert_eq!(row.carried.as_deref(), Some("since_then"));
    assert_eq!(row.to_start.as_deref(), Some("s0:claude:one:a2"));

    // By hand: with the next message.
    went_on("s2:claude:one:a3", "Once more");
    let done = h.move_to(conv, &target, by_hand()).await;
    assert_eq!(done.unwrap(), outcome(MoveMethod::ResumeWithHandoff, true));
    assert_eq!(h.opened().last(), Some(&returned("fresh-session", "s3")));
    assert_eq!(
        h.send(conv, "the last").await,
        HandoffSend::Committed(outcome(MoveMethod::ResumeWithHandoff, false))
    );
    let (told, _) = h.sent();
    assert!(told.contains("Once more") && !told.contains("Went on"), "{told}");
    let external_id = h.conv(conv).await.external_id;
    assert_eq!(external_id.as_deref(), Some("fresh-session"));
}

/// A session that goes on under the other source, which then can't read it.
async fn refused_there(h: &Harness, conv: i32, there: &AgentInstanceId, new: &str) {
    let done = h.move_to(conv, there, by_the_rules(Some("go on"))).await;
    assert_eq!(done.unwrap(), outcome(MoveMethod::ResumeInGroup, false));
    h.runtime.set(|state| state.new_session_id = new.to_owned());
    let over = start_over(&h.db.conn, &h.runtime, conv, refused()).await;
    assert_eq!(over.unwrap(), Some(outcome(MoveMethod::FreshWithHandoff, true)));
    assert!(matches!(h.send(conv, "go on").await, HandoffSend::Committed(_)));
}

/// It isn't tried again, and neither is left with the few words the other one began
/// with: each goes on in the session it has.
#[tokio::test]
async fn where_a_session_was_refused_each_keeps_its_own() {
    for kind in [AgentType::Codex, AgentType::ClaudeCode] {
        let h = Harness::new().await;
        let (conv, session, new) = match kind {
            AgentType::Codex => {
                let new = "019a0000-0000-7000-8000-0000000000c1";
                let (conv, dir) = h.codex_shared(None).await;
                write(
                    &rollout(&dir, "10-00-00", new),
                    &meta(serde_json::json!({"id": new, "model_provider": "openai"})),
                );
                (conv, ROOT, new)
            }
            _ => {
                let new = "refused-into";
                let (conv, dir) = h.claude_shared().await;
                write(&claude_file(&dir, new), &claude_line(new, "go on"));
                (conv, CLAUDE_ID, new)
            }
        };
        let (here, there) = (AgentInstanceId::default_for(kind), work(kind));
        h.runtime.set(|state| state.saved_end = Some(ItemId::new("a1")));
        refused_there(&h, conv, &there, new).await;

        for (n, (to, session, why)) in [
            (&here, session, HandoffReason::HoldsLess),
            (&there, new, HandoffReason::Refused),
            (&here, session, HandoffReason::HoldsLess),
            (&there, new, HandoffReason::Refused),
        ]
        .into_iter()
        .enumerate()
        {
            let last = format!("s{}:it:thread:a1", n + 2);
            h.runtime.set(|state| {
                state.items.push(assistant(&last, &format!("answer {n}")));
                state.saved_end = Some(ItemId::new(last.as_str()));
            });
            let back = MovePlan::ResumeWithHandoff { why };
            assert_eq!(h.plan(conv, to).await, back, "{kind} {n}");
            h.move_to(conv, to, by_the_rules(Some("go on"))).await.unwrap();
            let row = h.conv(conv).await;
            assert_eq!(row.external_id.as_deref(), Some(session), "{kind} {n}");
            let (told, _) = h.sent();
            assert_eq!(told.matches("Assistant: answer").count(), 1, "{told}");
            assert!(told.contains(&format!("answer {n}")), "{told}");
        }
    }
}

/// Among several: what one of them couldn't read, another may.
#[tokio::test]
async fn only_the_source_that_refused_a_session_is_kept_from_it() {
    let h = Harness::new().await;
    let kind = AgentType::ClaudeCode;
    let (conv, dir) = h.claude_shared().await;
    let (here, picky) = (AgentInstanceId::default_for(kind), work(kind));
    let (second, third) = (
        AgentInstanceId::new(kind, "second").unwrap(),
        AgentInstanceId::new(kind, "third").unwrap(),
    );
    for id in [&second, &third] {
        h.instance(id, CLAUDE_CONFIG_DIR, &dir);
    }
    write(&claude_file(&dir, "short"), &claude_line("short", "go on"));
    h.runtime.set(|state| state.saved_end = Some(ItemId::new("a1")));
    h.move_to(conv, &second, by_hand()).await.unwrap();
    refused_there(&h, conv, &picky, "short").await;

    // Both had the session that has the rest; the third is as good as any.
    let why = HandoffReason::HoldsLess;
    let back = MovePlan::ResumeWithHandoff { why };
    assert_eq!(h.plan(conv, &here).await, back);
    assert_eq!(h.plan(conv, &second).await, back);
    assert_eq!(h.plan(conv, &third).await, MovePlan::ResumeInGroup);

    // Whoever goes on in that one takes it from there.
    h.move_to(conv, &here, by_the_rules(Some("go on"))).await.unwrap();
    assert_eq!(h.conv(conv).await.external_id.as_deref(), Some(CLAUDE_ID));
    for id in [&second, &third] {
        h.move_to(conv, id, by_hand()).await.unwrap();
        assert_eq!(h.last_move(conv).await.0, "resume_in_group", "{id}");
    }
    let why = HandoffReason::Refused;
    assert_eq!(h.plan(conv, &picky).await, MovePlan::ResumeWithHandoff { why });

    // Another conversation has nothing to do with it.
    let other = h.conversation(kind, Some("another")).await;
    write(&claude_file(&dir, "another"), &claude_line("another", "hi"));
    assert_eq!(h.plan(other, &picky).await, MovePlan::ResumeInGroup);
}

/// Another agent had it in between: what it is told of there says nothing of the session
/// it had on this one that has all of it.
#[tokio::test]
async fn by_way_of_another_agent_the_whole_session_is_found_too() {
    let h = Harness::new().await;
    let (conv, dir) = h.claude_shared().await;
    let (here, there) = (
        AgentInstanceId::default_for(AgentType::ClaudeCode),
        work(AgentType::ClaudeCode),
    );
    let gemini = AgentInstanceId::default_for(AgentType::Gemini);
    h.instance(&gemini, home_var(AgentType::Gemini), &h.dir("gemini"));
    write(&claude_file(&dir, "short"), &claude_line("short", "go on"));
    h.runtime.set(|state| state.saved_end = Some(ItemId::new("a1")));
    refused_there(&h, conv, &there, "short").await;
    h.runtime.set(|state| state.new_session_id = "g-1".to_owned());
    h.move_to(conv, &gemini, by_hand()).await.unwrap();
    assert!(matches!(h.send(conv, "go on").await, HandoffSend::Committed(_)));

    for (to, session, segment) in [(&here, CLAUDE_ID, "s4"), (&there, "short", "s5")] {
        h.move_to(conv, to, by_hand()).await.unwrap();
        assert_eq!(h.opened().last(), Some(&returned(session, segment)), "{to}");
        // Taken back: it is with the other agent still.
        h.move_to(conv, &gemini, by_hand()).await.unwrap();
    }
}

/// Of an agent that doesn't go back to sessions: it is told the latest without trying
/// again, and the other one stays in the session there is.
#[tokio::test]
async fn an_agent_that_never_goes_back_is_not_tried_again() {
    let h = Harness::new().await;
    let kind = AgentType::Gemini;
    let (here, there) = (AgentInstanceId::default_for(kind), work(kind));
    let dir = h.dir("gemini");
    h.instance(&here, home_var(kind), &dir);
    h.instance(&there, home_var(kind), &dir);
    let conv = h.conversation(kind, Some("s-1")).await;
    refused_there(&h, conv, &there, "s-2").await;

    assert_eq!(h.plan(conv, &here).await, MovePlan::ResumeInGroup);
    h.move_to(conv, &here, by_hand()).await.unwrap();
    assert_eq!(h.conv(conv).await.external_id.as_deref(), Some("s-2"));
    let why = HandoffReason::Refused;
    assert_eq!(h.plan(conv, &there).await, MovePlan::FreshWithHandoff { why });
}

/// From before a session went on under every provider: what was cut short then goes on
/// in the one that has all of it.
#[tokio::test]
async fn a_session_that_was_left_for_a_shorter_one_is_gone_back_to() {
    let h = Harness::new().await;
    let (conv, dir) = h.claude_shared().await;
    let (here, there) = (
        AgentInstanceId::default_for(AgentType::ClaudeCode),
        work(AgentType::ClaudeCode),
    );
    h.runtime.set(|state| {
        state.saved_end = Some(ItemId::new("a1"));
        state.reopen_error = Some(doesnt_open());
        state.new_session_id = "short".to_owned();
    });
    h.move_to(conv, &there, by_the_rules(Some("go on"))).await.unwrap();
    write(&claude_file(&dir, "short"), &claude_line("short", "go on"));
    let why = HandoffReason::HoldsLess;
    assert_eq!(h.plan(conv, &here).await, MovePlan::ResumeWithHandoff { why });
}

/// The provider in the agent's own settings is changed, and then changed back.
#[tokio::test]
async fn codex_goes_back_when_its_own_settings_do() {
    let thread = "019a0000-0000-7000-8000-0000000000c1";
    let h = Harness::new().await;
    let (conv, dir) = h.codex_shared(None).await;
    let own = AgentInstanceId::default_for(AgentType::Codex);
    let changed = MoveOpts {
        reason: MoveReason::SourceChanged,
        ..by_the_rules(Some("go on"))
    };
    for (provider, session, method) in [
        (Some("mirror"), thread, MoveMethod::FreshWithHandoff),
        (None, ROOT, MoveMethod::ResumeWithHandoff),
        (Some("mirror"), thread, MoveMethod::ResumeWithHandoff),
    ] {
        h.runtime.set(|state| {
            let view = state.views.get_mut(&own).unwrap();
            view.provider = provider.map(str::to_owned);
            state.saved_end = Some(ItemId::new("a1"));
            state.new_session_id = thread.to_owned();
        });
        let done = h.move_to(conv, &own, changed.clone()).await;
        assert_eq!(done.unwrap(), outcome(method, false), "{provider:?}");
        let row = h.conv(conv).await;
        assert_eq!(row.external_id.as_deref(), Some(session), "{provider:?}");
        let saved = serde_json::json!({"id": thread, "model_provider": "mirror"});
        write(&rollout(&dir, "10-00-00", thread), &meta(saved));
    }
}

/// A tool that swaps the agent's own settings keeps the provider's id: what they led
/// to when a session was refused tells whether it would be again.
#[tokio::test]
async fn swapped_settings_are_another_source() {
    let own = AgentInstanceId::default_for(AgentType::Codex);
    let at = |address: &str| LastRoute {
        base_url: Some(format!("https://{address}.example/v1")),
        credential: Some("key".to_owned()),
        ..LastRoute::default()
    };
    let h = Harness::new().await;
    let (conv, dir) = h.codex_shared(None).await;
    let of_custom = |id: &str| meta(serde_json::json!({"id": id, "model_provider": "custom"}));
    write(&rollout(&dir, "09-00-00", ROOT), &of_custom(ROOT));
    let short = "019a0000-0000-7000-8000-0000000000c1";
    write(&rollout(&dir, "10-00-00", short), &of_custom(short));
    let leads_to = |address: &str| {
        h.runtime.set(|state| {
            let view = state.views.get_mut(&own).unwrap();
            view.provider = Some("custom".to_owned());
            view.route = Some(at(address));
        });
    };
    let last_turn = |address: &str| {
        let (conn, route) = (h.db.conn.clone(), at(address));
        async move {
            conversation_source_service::set_last_route(&conn, conv, Some(&route))
                .await
                .unwrap();
        }
    };
    h.runtime.set(|state| {
        state.saved_end = Some(ItemId::new("a1"));
        state.new_session_id = short.to_owned();
    });
    last_turn("one").await;
    leads_to("two");
    let changed = MoveOpts {
        reason: MoveReason::SourceChanged,
        ..by_the_rules(Some("go on"))
    };
    let done = h.move_to(conv, &own, changed).await;
    assert_eq!(done.unwrap(), outcome(MoveMethod::ResumeInGroup, false));
    last_turn("two").await;
    let over = start_over(&h.db.conn, &h.runtime, conv, refused()).await;
    assert!(over.unwrap().is_some());
    assert!(matches!(h.send(conv, "go on").await, HandoffSend::Committed(_)));
    last_turn("two").await;

    assert_eq!(h.plan(conv, &own).await, MovePlan::ResumeInGroup);
    leads_to("one");
    let why = HandoffReason::HoldsLess;
    assert_eq!(h.plan(conv, &own).await, MovePlan::ResumeWithHandoff { why });
}

/// The latest that goes on, and never one that was refused.
#[tokio::test]
async fn a_session_that_was_refused_isnt_gone_back_to() {
    let h = Harness::new().await;
    let (conv, a, b) = h.claude().await;
    let home = AgentInstanceId::default_for(AgentType::ClaudeCode);
    let target = work(AgentType::ClaudeCode);
    // The session the conversation is in ended with `id`; a new one is `new`.
    let saved = |id: &str, new: &str| {
        h.runtime.set(|state| {
            state.saved_end = Some(ItemId::new(id));
            state.new_session_id = new.to_owned();
        });
    };
    let keep = |dir: &Path, session: &str| {
        let file = claude_file(dir, session);
        write(&file, &claude_line(session, "go on"));
        file
    };
    let why = HandoffReason::OtherFolder;
    let (back, fresh) = (
        MovePlan::ResumeWithHandoff { why },
        MovePlan::FreshWithHandoff { why },
    );
    saved("a1", "two");
    let over = start_over(&h.db.conn, &h.runtime, conv, refused()).await;
    assert_eq!(over.unwrap(), Some(outcome(MoveMethod::FreshWithHandoff, true)));
    assert!(matches!(h.send(conv, "again").await, HandoffSend::Committed(_)));
    saved("s1:claude:two:a1", "three");
    h.move_to(conv, &target, by_the_rules(Some("go on"))).await.unwrap();
    keep(&b, "three");

    // The file of the first one is still there.
    assert_eq!(h.plan(conv, &home).await, fresh);
    keep(&a, "two");
    assert_eq!(h.plan(conv, &home).await, back);
    saved("s2:claude:three:a1", "four");
    h.move_to(conv, &home, by_the_rules(Some("go on"))).await.unwrap();
    assert_eq!(h.conv(conv).await.external_id.as_deref(), Some("two"));

    // Of two there, the one it was in last; when that is gone, the other.
    fs::remove_file(claude_file(&b, "three")).unwrap();
    assert_eq!(h.plan(conv, &target).await, fresh);
    saved("s3:claude:two:a1", "four");
    h.move_to(conv, &target, by_the_rules(Some("go on"))).await.unwrap();
    keep(&b, "three");
    let four = keep(&b, "four");
    saved("s4:claude:four:a1", "five");
    h.move_to(conv, &home, by_the_rules(Some("go on"))).await.unwrap();
    for (gone, session, segment) in [(None, "four", "s6"), (Some(four), "three", "s7")] {
        if let Some(file) = gone {
            fs::remove_file(file).unwrap();
        }
        assert_eq!(h.plan(conv, &target).await, back);
        h.move_to(conv, &target, by_hand()).await.unwrap();
        assert_eq!(h.opened().last(), Some(&returned(session, segment)));
        // It hasn't left yet.
        h.move_to(conv, &home, by_hand()).await.unwrap();
    }
}

/// The last thing the agent saved may not be in the conversation as it is shown.
#[tokio::test]
async fn where_the_end_of_a_session_isnt_shown_the_next_one_begins_what_happened_since() {
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    let home = AgentInstanceId::default_for(AgentType::ClaudeCode);
    let end = "s0:claude:one:only-saved";
    h.runtime.set(|state| state.saved_end = Some(ItemId::new(end)));
    let target = work(AgentType::ClaudeCode);
    h.move_to(conv, &target, by_the_rules(Some("go on"))).await.unwrap();
    let answer = assistant("s1:claude:two:a1", "Went on");
    h.runtime.set(|state| state.items.push(answer));
    h.move_to(conv, &home, by_the_rules(Some("and then"))).await.unwrap();
    let (told, _) = h.sent();
    assert!(told.contains("Went on") && !told.contains("hello there"), "{told}");
    let row = h.rows(conv).await.remove(1);
    assert_eq!(row.to_start.as_deref(), Some(end));
}

// ---------------------------------------------------------------------------
// Else: a new session, told the conversation
// ---------------------------------------------------------------------------

/// One rule, whichever agent it is: the session isn't copied, and it isn't tried
/// whether it opens.
#[tokio::test]
async fn in_another_folder_every_agent_is_told_the_conversation() {
    for kind in [
        AgentType::ClaudeCode,
        AgentType::Codex,
        AgentType::Pi,
        AgentType::OpenCode,
        AgentType::Gemini,
        AgentType::Kiro,
    ] {
        let h = Harness::new().await;
        let target = work(kind);
        let (a, b) = (h.dir("a"), h.dir("b"));
        h.instance(&AgentInstanceId::default_for(kind), home_var(kind), &a);
        h.instance(&target, home_var(kind), &b);
        let conv = h.conversation(kind, Some("s-1")).await;
        assert_eq!(
            h.plan(conv, &target).await,
            MovePlan::FreshWithHandoff {
                why: HandoffReason::OtherFolder
            },
            "{kind}"
        );
        let done = h.move_to(conv, &target, by_the_rules(Some("go on"))).await;
        assert_eq!(done.unwrap(), outcome(MoveMethod::FreshWithHandoff, false));
        assert_eq!(h.opened(), [new_session("s1")], "{kind}");
        let (handoff, message) = h.sent();
        assert!(handoff.contains("User: hello there"), "{kind}: {handoff}");
        assert!(handoff.contains("Assistant: General Kenobi"), "{kind}: {handoff}");
        assert!(!handoff.contains("private reasoning"), "{kind}: {handoff}");
        assert_eq!(message, "go on");
        assert_eq!(fs::read_dir(&b).unwrap().count(), 0, "{kind}: nothing is copied");
        let row = h.conv(conv).await;
        assert_eq!(row.agent_instance, Some(target.to_string()));
        assert_eq!(row.external_id.as_deref(), Some("fresh-session"));
    }
}

#[tokio::test]
async fn with_nothing_saved_there_is_nothing_to_go_on_with() {
    let h = Harness::new().await;
    let kind = AgentType::Gemini;
    let target = work(kind);
    h.instance(&AgentInstanceId::default_for(kind), home_var(kind), &h.dir("a"));
    h.instance(&target, home_var(kind), &h.dir("b"));
    let conv = h.conversation(kind, Some("s-1")).await;
    let mut row = h.conv(conv).await.into_active_model();
    row.message_count = Set(2);
    row.update(&h.db.conn).await.unwrap();
    h.runtime.set(|state| state.items.clear());
    assert_eq!(
        h.move_to(conv, &target, by_hand()).await,
        Err(MoveError::Refused {
            reason: RefuseReason::NoHistory
        })
    );
    assert!(h.rows(conv).await.is_empty());
    assert!(h.runtime.calls().is_empty());

    // With no session yet there is nothing to leave behind.
    let empty = h.conversation(kind, None).await;
    let done = h.move_to(empty, &target, by_hand()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::ResumeInGroup, false));
}

/// An agent of the same kind gets no more than another one does.
#[tokio::test]
async fn a_new_session_is_told_the_latest_and_where_the_rest_is() {
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    h.runtime.set(|state| {
        state.context_window = Some(1_000_000);
        state.looks_up = true;
        let long = "word ".repeat(1_000);
        state.items.extend((0..60).map(|n| assistant(&format!("b{n}"), &long)));
    });
    let target = work(AgentType::ClaudeCode);
    let done = h.move_to(conv, &target, by_the_rules(Some("continue"))).await;
    assert_eq!(done.unwrap(), outcome(MoveMethod::FreshWithHandoff, false));
    let (handoff, message) = h.sent();
    assert!(handoff.contains("User: hello there"), "what it began with");
    let rest = format!("get_session_info (codeg-mcp) with session_id {conv} ");
    assert!(handoff.contains(&rest), "{handoff}");
    let told = estimate_tokens(&handoff);
    assert!((18_000..=20_000).contains(&told), "{told}");
    assert_eq!(message, "continue");
}

/// What the target was when the session was opened there, it isn't any more.
#[tokio::test]
async fn a_session_that_waits_on_what_is_out_of_date_is_replaced() {
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    let target = work(AgentType::ClaudeCode);
    let waits = h.move_to(conv, &target, by_hand()).await.unwrap();
    assert_eq!(waits, outcome(MoveMethod::FreshWithHandoff, true));
    let opts = MoveOpts {
        outdated: true,
        ..by_hand()
    };
    assert_eq!(h.move_to(conv, &target, opts).await.unwrap(), waits);
    let moves: Vec<_> = h.rows(conv).await.into_iter().map(|row| row.status).collect();
    assert_eq!(moves, [MoveStatus::RolledBack, MoveStatus::Pending]);
    assert_eq!(h.opened(), [new_session("s1"), new_session("s2")]);

    // Where it is the source the conversation is on, going back to the session
    // it left isn't enough.
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    let home = AgentInstanceId::default_for(AgentType::ClaudeCode);
    let waits = start_over(&h.db.conn, &h.runtime, conv, refused()).await;
    assert_eq!(waits, Ok(Some(outcome(MoveMethod::FreshWithHandoff, true))));
    let opts = MoveOpts {
        outdated: true,
        ..MoveOpts::new(MoveReason::Reopened)
    };
    let again = h.move_to(conv, &home, opts).await.unwrap();
    assert_eq!(again, outcome(MoveMethod::ResumeInGroup, false));
    let moves: Vec<_> = h.rows(conv).await.into_iter().map(|row| row.status).collect();
    assert_eq!(moves, [MoveStatus::RolledBack, MoveStatus::Committed]);
}

// ---------------------------------------------------------------------------
// The account that is left
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_account_that_is_signed_out_or_gone_can_still_be_left() {
    let h = Harness::new().await;
    let (conv, a) = h.claude_shared().await;
    let home = AgentInstanceId::default_for(AgentType::ClaudeCode);
    let target = work(AgentType::ClaudeCode);
    // Its files are enough.
    h.runtime
        .set(|state| state.views.get_mut(&home).unwrap().ready = false);
    assert_eq!(h.plan(conv, &target).await, MovePlan::ResumeInGroup);

    // So is the saved conversation.
    fs::remove_dir_all(&a).unwrap();
    assert_eq!(
        h.plan(conv, &target).await,
        MovePlan::FreshWithHandoff {
            why: HandoffReason::HistoryUnreadable
        }
    );
    // With neither the move is refused, and says why.
    h.runtime.set(|state| state.items.clear());
    assert_eq!(
        h.move_to(conv, &target, by_hand()).await,
        Err(MoveError::Refused {
            reason: RefuseReason::NoHistory
        })
    );
    assert!(h.rows(conv).await.is_empty());
    h.runtime.set(|state| state.items = transcript());
    let done = h.move_to(conv, &target, by_the_rules(Some("continue"))).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::FreshWithHandoff, false));
}

#[tokio::test]
async fn a_codex_thread_whose_files_are_gone_goes_on_from_what_was_saved() {
    let h = Harness::new().await;
    let (conv, a) = h.codex_shared(None).await;
    fs::remove_dir_all(&a).unwrap();
    assert_eq!(
        h.plan(conv, &work(AgentType::Codex)).await,
        MovePlan::FreshWithHandoff {
            why: HandoffReason::HistoryUnreadable
        }
    );
}

// ---------------------------------------------------------------------------
// The first message
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_new_session_waits_for_the_next_message() {
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    let target = work(AgentType::ClaudeCode);
    let owner = Some("work_task".to_owned());
    let opts = MoveOpts {
        owner: owner.clone(),
        ..by_hand()
    };
    let done = h.move_to(conv, &target, opts).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::FreshWithHandoff, true));
    let moves = h.rows(conv).await;
    assert_eq!(moves[0].status, MoveStatus::Pending);
    assert_eq!(moves[0].method, "fresh_with_handoff");
    assert_eq!(moves[0].to_external_id.as_deref(), Some("fresh-session"));
    assert_eq!(h.conv(conv).await.agent_instance, None, "pending: still A");
    assert!(h.runtime.calls().contains(&FakeMoveCall::ResumeUnder {
        conversation_id: conv,
        target: target.clone(),
        plan: ResumePlan::NewSession {
            segment: "s1".to_owned(),
            owner,
        },
        start: SwitchStart::default(),
    }));

    // The same move again is the same pending move.
    assert_eq!(
        h.move_to(conv, &target, by_hand())
            .await
            .unwrap(),
        outcome(MoveMethod::FreshWithHandoff, true)
    );
    assert_eq!(h.rows(conv).await.len(), 1);

    // The next send carries the handoff and commits.
    assert_eq!(
        h.send(conv, "carry on").await,
        HandoffSend::Committed(outcome(MoveMethod::FreshWithHandoff, false))
    );
    let (handoff, message) = h.sent();
    assert_eq!(message, "carry on");
    assert!(handoff.contains("Assistant: General Kenobi"));
    let row = h.conv(conv).await;
    assert_eq!(row.agent_instance, Some(target.to_string()));
    assert_eq!(row.external_id.as_deref(), Some("fresh-session"));
    assert_eq!(h.rows(conv).await[0].status, MoveStatus::Committed);
    // Nothing is pending any more.
    assert_eq!(h.send(conv, "more").await, HandoffSend::NoPendingMove);
}

#[tokio::test]
async fn a_new_session_whose_first_message_isnt_taken_is_given_up() {
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    h.move_to(conv, &work(AgentType::ClaudeCode), by_hand())
        .await
        .unwrap();
    h.runtime
        .set(|state| state.dispatch = DispatchOutcome::Unknown);

    assert_eq!(
        h.send(conv, "carry on").await,
        HandoffSend::NotCommitted {
            dispatch: DispatchOutcome::Unknown
        }
    );
    let row = h.conv(conv).await;
    assert_eq!(row.agent_instance, None);
    assert_eq!(row.external_id.as_deref(), Some(CLAUDE_ID));
    let moves = h.rows(conv).await;
    assert_eq!(moves[0].status, MoveStatus::RolledBack);
    assert_eq!(moves[0].failure_code.as_deref(), Some("handoff_not_accepted"));
    // B's fresh session was released after the send.
    let calls = h.runtime.calls();
    let sent_at = calls
        .iter()
        .position(|call| matches!(call, FakeMoveCall::SendHandoff { .. }))
        .unwrap();
    assert!(calls[sent_at..].contains(&FakeMoveCall::Release(conv)));
}

/// A CLI reads a command only at the start of a message, so nothing goes ahead of
/// it. The session has it, and the message after it brings the conversation.
#[tokio::test]
async fn a_command_goes_alone_and_the_next_message_brings_the_conversation() {
    for dispatch in [
        DispatchOutcome::Accepted,
        DispatchOutcome::Handled,
        DispatchOutcome::Admitted,
    ] {
        let h = Harness::new().await;
        let (conv, _, _) = h.claude().await;
        let target = work(AgentType::ClaudeCode);
        h.move_to(conv, &target, by_hand()).await.unwrap();
        h.runtime.set(|state| state.dispatch = dispatch);
        assert_eq!(
            h.send(conv, "/status").await,
            HandoffSend::Committed(outcome(MoveMethod::FreshWithHandoff, true))
        );
        assert_eq!(h.sent(), (String::new(), "/status".to_owned()));
        assert_eq!(h.last_move(conv).await.1, MoveStatus::Pending);
        assert_eq!(h.conv(conv).await.agent_instance, None);
        assert_eq!(waiting_handoff(&h.db.conn, conv).await.unwrap(), Some(target.clone()));

        h.runtime.set(|state| {
            state.dispatch = DispatchOutcome::Accepted;
            state.items.push(user("s1:claude:two:u1", "/status"));
            state.items.push(assistant("s1:claude:two:a1", "All is well"));
        });
        assert_eq!(
            h.send(conv, "carry on").await,
            HandoffSend::Committed(outcome(MoveMethod::FreshWithHandoff, false))
        );
        let (handoff, message) = h.sent();
        assert!(handoff.contains("Assistant: General Kenobi"));
        assert!(!handoff.contains("All is well"), "the session has it: {handoff}");
        assert_eq!(message, "carry on");
        assert_eq!(h.conv(conv).await.agent_instance, Some(target.to_string()));
    }

    // It isn't known to have run: the conversation stays.
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    h.move_to(conv, &work(AgentType::ClaudeCode), by_hand()).await.unwrap();
    let dispatch = DispatchOutcome::Unknown;
    h.runtime.set(|state| state.dispatch = dispatch.clone());
    assert_eq!(h.send(conv, "/status").await, HandoffSend::NotCommitted { dispatch });
    assert_eq!(h.last_move(conv).await.1, MoveStatus::RolledBack);
    assert_eq!(h.conv(conv).await.external_id.as_deref(), Some(CLAUDE_ID));
}

/// While what was sent there works, it isn't left for another source.
#[tokio::test]
async fn a_new_session_that_works_on_a_command_isnt_let_go_of() {
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    h.move_to(conv, &work(AgentType::ClaudeCode), by_hand()).await.unwrap();
    h.send(conv, "/compact").await;
    h.runtime
        .set(|state| state.live.running_turn = Some(turn("t1")));
    let home = AgentInstanceId::default_for(AgentType::ClaudeCode);
    let before = h.runtime.calls();
    assert_eq!(
        h.move_to(conv, &home, by_hand()).await,
        Err(MoveError::Ineligible {
            reason: Ineligible::TurnRunning
        })
    );
    assert_eq!(h.runtime.calls(), before);
    assert_eq!(h.last_move(conv).await.1, MoveStatus::Pending);
}

#[tokio::test]
async fn moving_back_before_the_send_costs_nothing() {
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    h.move_to(conv, &work(AgentType::ClaudeCode), by_hand())
        .await
        .unwrap();

    let back = h
        .move_to(
            conv,
            &AgentInstanceId::default_for(AgentType::ClaudeCode),
            by_hand(),
        )
        .await
        .unwrap();
    assert_eq!(back, outcome(MoveMethod::ResumeInGroup, false));
    let moves = h.rows(conv).await;
    assert_eq!(moves.len(), 1);
    assert_eq!(moves[0].status, MoveStatus::RolledBack);
    assert_eq!(moves[0].failure_code.as_deref(), Some("superseded"));
    let row = h.conv(conv).await;
    assert_eq!(row.agent_instance, None);
    assert_eq!(row.external_id.as_deref(), Some(CLAUDE_ID));
    assert_eq!(h.send(conv, "hi").await, HandoffSend::NoPendingMove);
}

#[tokio::test]
async fn starting_over_that_only_cancels_what_waited_hands_the_queue_back() {
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    h.move_to(conv, &work(AgentType::ClaudeCode), by_hand())
        .await
        .unwrap();
    let before = h.runtime.calls().len();

    // The waiting session is let go of, and then a card is in the way.
    h.runtime.set(|state| state.live.turn_requests = 1);
    assert_eq!(
        start_over(&h.db.conn, &h.runtime, conv, refused()).await,
        Err(MoveError::Ineligible {
            reason: Ineligible::PendingRequests
        })
    );
    assert_eq!(h.rows(conv).await[0].status, MoveStatus::RolledBack);
    let calls = &h.runtime.calls()[before..];
    assert_eq!(
        calls,
        [
            FakeMoveCall::Release(conv),
            FakeMoveCall::RestoreQueue(conv)
        ]
    );
}

#[tokio::test]
async fn a_fresh_session_whose_connection_ended_is_rolled_back() {
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    h.move_to(conv, &work(AgentType::ClaudeCode), by_hand())
        .await
        .unwrap();
    assert_eq!(
        waiting_handoff(&h.db.conn, conv).await.unwrap(),
        Some(work(AgentType::ClaudeCode))
    );
    let before = h.runtime.calls();

    drop_waiting_handoff(&h.db.conn, &h.runtime, conv).await.unwrap();
    assert_eq!(waiting_handoff(&h.db.conn, conv).await.unwrap(), None);
    let moves = h.rows(conv).await;
    assert_eq!(moves[0].status, MoveStatus::RolledBack);
    assert_eq!(moves[0].failure_code.as_deref(), Some("connection_ended"));
    assert_eq!(h.conv(conv).await.external_id.as_deref(), Some(CLAUDE_ID));
    // Its session is gone already, and the conversation may be open again.
    assert_eq!(h.runtime.calls(), before);
    // Nothing waits: nothing to do.
    drop_waiting_handoff(&h.db.conn, &h.runtime, conv).await.unwrap();
    assert_eq!(h.rows(conv).await.len(), 1);
}

#[tokio::test]
async fn a_fresh_move_with_a_first_message_commits_right_away() {
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    let target = work(AgentType::ClaudeCode);
    let opts = MoveOpts {
        failure: Some(Failure {
            limit: Some(LimitHit {
                kind: LimitKind::Window,
                scope: LimitScope::Account,
                window_id: Some("five_hour".to_owned()),
                credential_binding: CredentialBinding::from("test".to_owned()),
                provider: "anthropic".to_owned(),
            }),
            ..Failure::new(FailureClass::UsageLimit, "limit")
        }),
        from_model: Some("opus".to_owned()),
        other_model: Some("glm-6".to_owned()),
        ..by_the_rules(Some("continue"))
    };
    let done = h.move_to(conv, &target, opts).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::FreshWithHandoff, false));
    let moves = h.rows(conv).await;
    assert_eq!(moves[0].status, MoveStatus::Committed);
    assert_eq!(moves[0].reason, "switched");
    assert_eq!(moves[0].actor, "unattended");
    assert_eq!(moves[0].carried.as_deref(), Some("recent"));

    // What its divider says, and what the conversation keeps of it.
    let shown = last_boundary(&h.db.conn, conv, MoveStatus::Committed)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shown.because, Some(OutReason::UsageLimit));
    assert_eq!(shown.window.as_deref(), Some("five_hour"));
    assert_eq!(shown.model.as_deref(), Some("glm-6"));
    let home = AgentInstanceId::default_for(AgentType::ClaudeCode);
    assert_eq!(
        h.kept_reason(conv).await,
        Some(PickReason::Switched {
            from: home.clone(),
            because: OutReason::UsageLimit
        })
    );
    let left = last_left(&h.db.conn, conv, &home).await.unwrap();
    assert_eq!(left.as_deref(), Some("opus"));
    assert_eq!(last_left(&h.db.conn, conv, &target).await.unwrap(), None);
}

#[tokio::test]
async fn a_first_message_that_does_not_arrive_says_how_far_it_got() {
    let refusal = Failure::new(FailureClass::UsageLimit, "limit");
    for (dispatch, failure, sent) in [
        (DispatchOutcome::Unknown, None, true),
        (
            DispatchOutcome::Rejected {
                failure: refusal.clone(),
            },
            Some(Box::new(refusal.clone())),
            false,
        ),
    ] {
        let h = Harness::new().await;
        let (conv, _, _) = h.claude().await;
        h.runtime.set(|state| state.dispatch = dispatch);
        let error = h
            .move_to(conv, &work(AgentType::ClaudeCode), by_the_rules(Some("continue")))
            .await
            .unwrap_err();
        assert_eq!(error, MoveError::NotTaken { failure, sent });
        assert_eq!(h.last_move(conv).await.1, MoveStatus::RolledBack);
        assert_eq!(h.conv(conv).await.agent_instance, None);
        assert_eq!(h.kept_reason(conv).await, None);
    }
}

/// The agent has it, and may be working on it already.
#[tokio::test]
async fn a_first_message_that_was_taken_is_sent_whatever_fails_after_it() {
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    let broken = "CREATE TRIGGER broken BEFORE UPDATE ON conversation_instance_move \
                  WHEN NEW.status = 'committed' BEGIN SELECT RAISE(ABORT, 'disk full'); END";
    h.db.conn.execute_unprepared(broken).await.unwrap();
    let error = h
        .move_to(conv, &work(AgentType::ClaudeCode), by_the_rules(Some("continue")))
        .await
        .unwrap_err();
    let sent = true;
    assert_eq!(error, MoveError::NotTaken { failure: None, sent });
    assert_eq!(h.last_move(conv).await.1, MoveStatus::RolledBack);
    assert_eq!(h.conv(conv).await.agent_instance, None);
}

/// The message nobody answered yet goes on its own, not in what the new
/// session is told as well.
#[tokio::test]
async fn the_message_that_is_sent_again_is_not_in_the_handoff() {
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    h.runtime
        .set(|state| state.items.push(user("u2", "now the tests")));
    h.move_to(conv, &work(AgentType::ClaudeCode), by_the_rules(Some("now the tests")))
        .await
        .unwrap();
    let (handoff, message) = h.sent();
    assert!(handoff.contains("User: hello there"));
    assert!(!handoff.contains("now the tests"), "{handoff}");
    assert_eq!(message, "now the tests");
}

// ---------------------------------------------------------------------------
// Crashes and recovery
// ---------------------------------------------------------------------------

/// A pending row for `conv` to `to`, as step 1 writes it.
async fn pending_row(
    h: &Harness,
    conv: i32,
    from: &AgentInstanceId,
    to: &AgentInstanceId,
    to_store: &SegmentStore,
) -> MoveRow {
    record::insert_pending(
        &h.db.conn,
        NewMove {
            conversation_id: conv,
            from,
            to,
            from_external_id: None,
            from_store: None,
            from_route: None,
            to_store: Some(to_store),
            method: MoveMethod::FreshWithHandoff,
            opts: &by_hand(),
            anchor_item: None,
            from_selection: None,
            to_start: None,
            first: None,
            with: None,
        },
    )
    .await
    .unwrap()
    .expect("it goes by no pick")
    .0
}

#[tokio::test]
async fn a_move_a_crash_interrupted_is_rolled_back_at_startup() {
    let h = Harness::new().await;
    let (conv, _, b) = h.claude().await;
    let from = AgentInstanceId::default_for(AgentType::ClaudeCode);
    let to = work(AgentType::ClaudeCode);
    let store = store_of(&to, CLAUDE_CONFIG_DIR, &b);
    // An account's conversations each hold another session.
    let other = h.conversation(AgentType::ClaudeCode, None).await;
    for id in [conv, other] {
        pending_row(&h, id, &from, &to, &store).await;
    }

    assert_eq!(recover_pending_moves(&h.db.conn).await, 2);
    for id in [conv, other] {
        let moves = h.rows(id).await;
        assert_eq!(moves[0].status, MoveStatus::RolledBack);
        assert_eq!(moves[0].failure_code.as_deref(), Some("interrupted"));
        assert!(moves[0].rolled_back_at.is_some());
        assert_eq!(h.conv(id).await.agent_instance, None);
    }
    assert_eq!(h.conv(conv).await.external_id.as_deref(), Some(CLAUDE_ID));
    assert_eq!(recover_pending_moves(&h.db.conn).await, 0);
}

// ---------------------------------------------------------------------------
// Re-checks, refusals
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_stale_card_or_an_external_writer_is_stale() {
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    let target = work(AgentType::ClaudeCode);
    h.runtime
        .set(|state| state.live.latest_turn = Some(turn("t2")));
    let card = MoveOpts {
        expected_turn: Some(turn("t1")),
        ..MoveOpts::new(MoveReason::Answered)
    };
    assert_eq!(h.move_to(conv, &target, card).await, Err(MoveError::Stale));

    h.runtime.set(|state| {
        state.live.latest_turn = None;
        state.live.native_file = Some(NativeFileCheck::Changed);
    });
    assert_eq!(
        h.move_to(conv, &target, by_hand()).await,
        Err(MoveError::Stale)
    );
    assert!(h.rows(conv).await.is_empty());
    assert!(h.runtime.calls().is_empty());
}

#[tokio::test]
async fn ineligible_and_refused_moves_change_nothing() {
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    let target = work(AgentType::ClaudeCode);

    h.runtime
        .set(|state| state.live.running_turn = Some(turn("t1")));
    assert_eq!(
        h.move_to(conv, &target, by_hand()).await,
        Err(MoveError::Ineligible {
            reason: Ineligible::TurnRunning
        })
    );
    h.runtime.set(|state| {
        state.live.running_turn = None;
        state.live.background_tasks = vec!["npm run dev".to_owned()];
    });
    assert_eq!(
        h.move_to(conv, &target, by_hand()).await,
        Err(MoveError::Ineligible {
            reason: Ineligible::BackgroundWork {
                tasks: vec!["npm run dev".to_owned()]
            }
        })
    );
    h.runtime.set(|state| state.live.background_tasks.clear());

    // Another agent is the user's to choose, not the rules'.
    let codex = work(AgentType::Codex);
    h.instance(&codex, CODEX_HOME, &h.dir("codex"));
    assert_eq!(
        h.move_to(conv, &codex, by_the_rules(None)).await,
        Err(MoveError::Refused {
            reason: RefuseReason::DifferentKind
        })
    );
    h.runtime.set(|state| {
        state.views.get_mut(&target).unwrap().ready = false;
    });
    assert_eq!(
        h.move_to(conv, &target, by_hand()).await,
        Err(MoveError::Refused {
            reason: RefuseReason::TargetNotReady
        })
    );
    assert!(h.rows(conv).await.is_empty());
    assert!(h.runtime.calls().is_empty());
}

#[tokio::test]
async fn agreed_background_work_is_stopped_and_reported() {
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    h.runtime
        .set(|state| state.live.background_tasks = vec!["npm run dev".to_owned()]);
    let done = h
        .move_to(
            conv,
            &work(AgentType::ClaudeCode),
            MoveOpts {
                stop_background: true,
                ..by_hand()
            },
        )
        .await
        .unwrap();
    assert_eq!(done.stopped_tasks, vec!["npm run dev".to_owned()]);
    assert_eq!(h.runtime.calls()[0], FakeMoveCall::StopBackground(conv));
}

#[tokio::test]
async fn an_automatic_move_stops_background_work_only_when_it_is_told_to() {
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    let target = work(AgentType::ClaudeCode);
    let tasks = vec!["npm run dev".to_owned()];
    h.runtime
        .set(|state| state.live.background_tasks = tasks.clone());
    assert_eq!(
        h.move_to(conv, &target, by_the_rules(None)).await,
        Err(MoveError::Ineligible {
            reason: Ineligible::BackgroundWork {
                tasks: tasks.clone()
            }
        })
    );
    assert!(h.rows(conv).await.is_empty());
    assert!(h.runtime.calls().is_empty());

    let opts = MoveOpts {
        stop_background: true,
        ..by_the_rules(None)
    };
    let done = h.move_to(conv, &target, opts).await.unwrap();
    assert_eq!(done.stopped_tasks, tasks);
}

#[tokio::test]
async fn a_conversation_without_a_session_just_changes_instance() {
    let h = Harness::new().await;
    let (_, _, _) = h.claude().await;
    let conv = h.conversation(AgentType::ClaudeCode, None).await;
    let target = work(AgentType::ClaudeCode);
    let done = h.move_to(conv, &target, by_hand()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::ResumeInGroup, false));
    assert_eq!(h.conv(conv).await.agent_instance, Some(target.to_string()));
    assert!(!h
        .runtime
        .calls()
        .iter()
        .any(|call| matches!(call, FakeMoveCall::ResumeUnder { .. })));
}

#[tokio::test]
async fn a_move_keeps_what_the_conversation_was_told_about_switching() {
    let h = Harness::new().await;
    h.claude().await;
    let conv = h.conversation(AgentType::ClaudeCode, None).await;
    let mut row = h.conv(conv).await.into_active_model();
    row.instance_pinned = Set(true);
    row.update(&h.db.conn).await.unwrap();
    // By the rules it stays; the user may still move it.
    let target = work(AgentType::ClaudeCode);
    assert_eq!(
        h.move_to(conv, &target, by_the_rules(None)).await,
        Err(MoveError::Ineligible {
            reason: Ineligible::Pinned
        })
    );
    h.move_to(conv, &target, by_hand()).await.unwrap();
    assert!(h.conv(conv).await.instance_pinned);
    assert_eq!(h.kept_reason(conv).await, Some(PickReason::ByHand));
}

#[tokio::test]
async fn the_pick_a_conversation_moved_to_is_used_and_another_stays() {
    let h = Harness::new().await;
    h.claude().await;
    let conv = h.conversation(AgentType::ClaudeCode, None).await;
    let target = work(AgentType::ClaudeCode);
    let home = AgentInstanceId::default_for(AgentType::ClaudeCode);
    let next = |instance: &AgentInstanceId| NextSource::new(instance.clone(), None);
    let picked = || async {
        let row = conversation_source_service::get(&h.db.conn, conv).await.unwrap();
        row.as_ref().and_then(conversation_source_service::next_of)
    };
    for (pick, left) in [(&target, None), (&home, Some(next(&home)))] {
        h.put_on(conv, &home).await;
        conversation_source_service::set_next(&h.db.conn, conv, Some(&next(pick)))
            .await
            .unwrap();
        h.move_to(conv, &target, by_hand()).await.unwrap();
        assert_eq!(picked().await, left);
    }
}

// ---------------------------------------------------------------------------
// The source it is on
// ---------------------------------------------------------------------------

#[tokio::test]
async fn to_the_source_it_is_on_the_session_is_opened_again() {
    let h = Harness::new().await;
    let (conv, a, _) = h.claude().await;
    let home = AgentInstanceId::default_for(AgentType::ClaudeCode);
    let before = fs::read_to_string(claude_file(&a, CLAUDE_ID)).unwrap();
    let done = h
        .move_to(conv, &home, MoveOpts::new(MoveReason::Reopened))
        .await
        .unwrap();
    assert_eq!(done, outcome(MoveMethod::ResumeInGroup, false));
    assert_eq!(fs::read_to_string(claude_file(&a, CLAUDE_ID)).unwrap(), before);
    assert!(h.runtime.calls().iter().any(|call| matches!(
        call,
        FakeMoveCall::ResumeUnder { target, plan: ResumePlan::Existing { session_id, .. }, .. }
            if *target == home && session_id == CLAUDE_ID
    )));
    // Nothing to show, and it is there for the reason it was.
    let shown = last_boundary(&h.db.conn, conv, MoveStatus::Committed).await.unwrap();
    assert_eq!(shown, None);
    assert_eq!(h.kept_reason(conv).await, None);

    h.move_to(conv, &home, MoveOpts::new(MoveReason::SourceChanged))
        .await
        .unwrap();
    let shown = last_boundary(&h.db.conn, conv, MoveStatus::Committed).await.unwrap();
    assert_eq!(shown.map(|shown| shown.reason), Some(MoveReason::SourceChanged));
}

// ---------------------------------------------------------------------------
// Segments, history, starting over
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_chain_of_moves_records_one_row_each() {
    let h = Harness::new().await;
    let (conv, _, b) = h.claude().await;
    let home = AgentInstanceId::default_for(AgentType::ClaudeCode);
    let second = work(AgentType::ClaudeCode);
    let third = AgentInstanceId::new(AgentType::ClaudeCode, "third").unwrap();
    h.instance(&third, CLAUDE_CONFIG_DIR, &b);

    // 1. To another folder: a new session.
    h.move_to(conv, &second, by_hand()).await.unwrap();
    assert!(matches!(h.send(conv, "one").await, HandoffSend::Committed(_)));
    write(
        &claude_file(&b, "fresh-session"),
        &claude_line("fresh-session", "one"),
    );

    // 2. Within that folder: the same one.
    let done = h.move_to(conv, &third, by_hand()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::ResumeInGroup, false));

    // 3. Back to the first folder, nobody knowing where the session there was
    // left: another new one.
    h.runtime
        .set(|state| state.new_session_id = "fresh-2".to_owned());
    h.move_to(conv, &home, by_hand()).await.unwrap();
    assert!(matches!(h.send(conv, "three").await, HandoffSend::Committed(_)));

    let moves = h.rows(conv).await;
    let chain: Vec<_> = moves
        .iter()
        .map(|row| {
            (
                row.seq,
                row.method.as_str(),
                row.from_instance.clone(),
                row.to_instance.clone(),
                row.from_external_id.clone(),
                row.to_external_id.clone(),
                row.status,
            )
        })
        .collect();
    let some = |id: &str| Some(id.to_owned());
    assert_eq!(
        chain,
        vec![
            (
                1,
                "fresh_with_handoff",
                home.to_string(),
                second.to_string(),
                some(CLAUDE_ID),
                some("fresh-session"),
                MoveStatus::Committed
            ),
            (
                2,
                "resume_in_group",
                second.to_string(),
                third.to_string(),
                some("fresh-session"),
                some("fresh-session"),
                MoveStatus::Committed
            ),
            (
                3,
                "fresh_with_handoff",
                third.to_string(),
                home.to_string(),
                some("fresh-session"),
                some("fresh-2"),
                MoveStatus::Committed
            ),
        ]
    );
    let row = h.conv(conv).await;
    assert_eq!(row.agent_instance, None);
    assert_eq!(row.external_id.as_deref(), Some("fresh-2"));
}

#[tokio::test]
async fn history_reads_from_the_recorded_store_without_the_instance() {
    let h = Harness::new().await;
    let (conv, _) = h.claude_shared().await;
    let target = work(AgentType::ClaudeCode);
    h.move_to(conv, &target, by_hand()).await.unwrap();
    // The source instance is gone: nothing resolves it any more.
    h.runtime.set(|state| {
        state
            .views
            .remove(&AgentInstanceId::default_for(AgentType::ClaudeCode));
    });
    let row = &h.rows(conv).await[0];
    for column in [&row.from_store, &row.to_store] {
        let store = SegmentStore::from_json(AgentType::ClaudeCode, column.as_deref()).unwrap();
        let parser = ClaudeParser::for_env(&store.to_agent_env());
        assert_eq!(
            parser.own_record_contains(CLAUDE_ID, "hello there"),
            Some(true)
        );
    }
}

#[tokio::test]
async fn what_a_source_cannot_go_on_with_starts_over_there_once() {
    let h = Harness::new().await;
    let (conv, _) = h.claude_shared().await;
    let target = work(AgentType::ClaudeCode);
    h.move_to(conv, &target, by_hand()).await.unwrap();
    let again = |opts| start_over(&h.db.conn, &h.runtime, conv, opts);
    let waits = again(refused()).await.unwrap();
    assert_eq!(waits, Some(outcome(MoveMethod::FreshWithHandoff, true)));
    let moves = h.rows(conv).await;
    assert_eq!(moves.len(), 2);
    assert_eq!(moves[1].method, "fresh_with_handoff");
    assert_eq!(moves[1].reason, "history_refused");
    assert_eq!(moves[1].status, MoveStatus::Pending);
    assert_eq!(moves[1].from_instance, target.to_string());
    assert_eq!(moves[1].to_instance, target.to_string());
    assert!(matches!(h.send(conv, "again").await, HandoffSend::Committed(_)));
    assert_eq!(
        h.conv(conv).await.external_id.as_deref(),
        Some("fresh-session")
    );
    assert_eq!(h.kept_reason(conv).await, Some(PickReason::ByHand), "as before");

    // It was only told text: there is nothing else to try.
    assert_eq!(again(refused()).await.unwrap(), None);
    assert_eq!(h.rows(conv).await.len(), 2);
}

/// The agent may refuse what the session holds while the move that opened it is
/// still being recorded: that move is the one to go on from.
#[tokio::test]
async fn starting_over_waits_for_the_move_that_led_to_it() {
    let h = Harness::new().await;
    let (conv, _) = h.codex_shared(None).await;
    let target = work(AgentType::Codex);
    let opts = by_the_rules(Some("go on"));
    let (moved, over) = tokio::join!(
        h.move_to(conv, &target, opts),
        start_over(&h.db.conn, &h.runtime, conv, refused())
    );
    assert_eq!(moved.unwrap(), outcome(MoveMethod::ResumeInGroup, false));
    let waits = outcome(MoveMethod::FreshWithHandoff, true);
    assert_eq!(over.unwrap(), Some(waits), "on the target");
    let last = h.rows(conv).await.pop().unwrap();
    assert_eq!(last.from_instance, target.to_string());
    assert_eq!(last.to_instance, target.to_string());
}
