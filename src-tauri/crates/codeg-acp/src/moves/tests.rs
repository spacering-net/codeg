//! The move engine end to end: a fake runtime, tempdir stores, an in-memory
//! database. Never the real home.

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
    RefuseReason, SwitchStart, TurnId, UserBlock, UserMessageSource,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, IntoActiveModel, QueryFilter,
    QueryOrder, Set,
};

use super::files::{self, Copied, PlannedFile};
use super::history::tests::{assistant, tool, user};
use super::record::{self, MoveRow, NewMove};
use super::store::tests::launch_of;
use super::store::{CLAUDE_CONFIG_DIR, CODEX_HOME, PI_AGENT_DIR, PI_SESSION_DIR};
use super::*;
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

const GEMINI_HOME: &str = "GEMINI_CLI_HOME";
const CLAUDE_ID: &str = "5d0f4c1e-0000-4000-8000-000000000001";
const BUCKET: &str = "-Users-demo-app";
const PI_ID: &str = "0f3c1d2e-2222-4000-8000-000000000001";
const ROOT: &str = "019a0000-0000-7000-8000-0000000000c0";
const PARENT: &str = "019a0000-0000-7000-8000-0000000000c1";
const THREAD: &str = "019a0000-0000-7000-8000-0000000000c2";
const SIBLING: &str = "019a0000-0000-7000-8000-0000000000c3";
const SEGMENT: &str = "019a0000-0000-7000-8000-0000000000f1";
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

/// `instance`'s native store with `var` at `dir`.
fn native(instance: &AgentInstanceId, var: &str, dir: &Path) -> NativeStore {
    NativeStore::of_launch(&launch(instance, var, dir)).unwrap()
}

/// What a move row records for that store.
fn store_of(instance: &AgentInstanceId, var: &str, dir: &Path) -> SegmentStore {
    native(instance, var, dir).segment
}

fn view(instance: &AgentInstanceId, var: &str, dir: &Path) -> InstanceView {
    InstanceView {
        launch: launch(instance, var, dir),
        ready: true,
        cli_version: None,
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

fn same(a: &Path, b: &Path) {
    assert_eq!(
        fs::read_to_string(a).unwrap(),
        fs::read_to_string(b).unwrap(),
        "{} and {}",
        a.display(),
        b.display()
    );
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
        first_message: first_message.map(|text| {
            vec![PromptInputBlock::Text {
                text: text.to_owned(),
            }]
        }),
        ..MoveOpts::new(MoveReason::Switched)
    }
}

/// What starts over because the source couldn't read what it was given.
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
        commit_pending_handoff_on_send(&self.db.conn, &self.runtime, id, message)
            .await
            .unwrap()
    }

    /// Claude: A (the default instance) holds the session, B (`work`) is
    /// empty. Returns the conversation and both config dirs.
    async fn claude(&self) -> (i32, PathBuf, PathBuf) {
        let a = self.dir("claude-a");
        let b = self.dir("claude-b");
        write(&claude_file(&a, CLAUDE_ID), &claude_line(CLAUDE_ID, "hello there"));
        write(
            &a.join(format!("projects/{BUCKET}/{CLAUDE_ID}/subagents/agent-1.jsonl")),
            "{}\n",
        );
        write(&a.join(format!("file-history/{CLAUDE_ID}/v1")), "before\n");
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

    /// Codex: A (the default instance) holds the thread `ROOT`, B (`work`) is
    /// empty and runs on `provider`. Returns the conversation and both homes.
    async fn codex(&self, provider: Option<&str>) -> (i32, PathBuf, PathBuf) {
        let a = self.dir("codex-a");
        let b = self.dir("codex-b");
        write(
            &rollout(&a, "09-00-00", ROOT),
            &meta(serde_json::json!({"id": ROOT, "model_provider": "openai"})),
        );
        self.instance(&AgentInstanceId::default_for(AgentType::Codex), CODEX_HOME, &a);
        self.instance(&work(AgentType::Codex), CODEX_HOME, &b);
        self.runtime.set(|state| {
            let view = state.views.get_mut(&work(AgentType::Codex)).unwrap();
            view.provider = provider.map(str::to_owned);
        });
        let conv = self.conversation(AgentType::Codex, Some(ROOT)).await;
        (conv, a, b)
    }

    async fn plan(&self, id: i32, target: &AgentInstanceId) -> MovePlan {
        move_plan(&self.db.conn, &self.runtime, id, target, &OnModel::AsItWas)
            .await
            .unwrap()
    }

    /// The items the last new session was given.
    fn given(&self) -> Vec<Item> {
        self.runtime
            .calls()
            .into_iter()
            .rev()
            .find_map(|call| match call {
                FakeMoveCall::ResumeUnder {
                    plan: ResumePlan::NewSession { history, .. },
                    ..
                } => Some(history),
                _ => None,
            })
            .expect("a new session")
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
        withdrawn_requests: 0,
        stopped_tasks: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Transplant per agent
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_claude_transplant_copies_the_session_and_commits() {
    let h = Harness::new().await;
    let (conv, a, b) = h.claude().await;
    let target = work(AgentType::ClaudeCode);

    let done = h.move_to(conv, &target, by_hand()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::Transplant, false));

    for rel in [
        format!("projects/{BUCKET}/{CLAUDE_ID}.jsonl"),
        format!("projects/{BUCKET}/{CLAUDE_ID}/subagents/agent-1.jsonl"),
        format!("file-history/{CLAUDE_ID}/v1"),
    ] {
        assert_eq!(
            fs::read(b.join(&rel)).unwrap(),
            fs::read(a.join(&rel)).unwrap(),
            "{rel}"
        );
    }
    assert!(claude_file(&a, CLAUDE_ID).exists(), "copied, never moved");
    assert!(files::files_under(&b)
        .iter()
        .all(|path| !path.to_string_lossy().ends_with(".codeg-tmp")));

    let row = h.conv(conv).await;
    assert_eq!(row.agent_instance, Some(target.to_string()));
    assert_eq!(row.external_id.as_deref(), Some(CLAUDE_ID));
    let moves = h.rows(conv).await;
    assert_eq!(moves.len(), 1);
    let only = &moves[0];
    assert_eq!(only.status, MoveStatus::Committed);
    assert_eq!(only.seq, 1);
    assert_eq!(only.method, "transplant");
    assert_eq!(only.reason, "manual");
    assert_eq!(only.actor, "interactive");
    assert_eq!(only.from_instance, "claude_code");
    assert_eq!(only.to_instance, target.to_string());
    assert_eq!(only.from_external_id.as_deref(), Some(CLAUDE_ID));
    assert_eq!(only.to_external_id.as_deref(), Some(CLAUDE_ID));
    assert_eq!(
        SegmentStore::from_json(AgentType::ClaudeCode, only.to_store.as_deref()),
        Some(store_of(&target, CLAUDE_CONFIG_DIR, &b))
    );
    let planned = record::planned_of(only);
    assert_eq!(planned.len(), 3);
    assert!(planned
        .iter()
        .all(|file| !file.existed && file.tmp.is_none() && file.publish.is_some()));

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
async fn a_codex_transplant_brings_the_segment_chain_and_resumes_the_current_rollout() {
    let h = Harness::new().await;
    let a = h.dir("codex-a");
    let b = h.dir("codex-b");
    write(
        &rollout(&a, "09-00-00", ROOT),
        &meta(serde_json::json!({"id": ROOT, "cli_version": "0.170.0"})),
    );
    let parent = meta(serde_json::json!({"id": PARENT, "forked_from_id": ROOT}));
    let parent_zst = a.join(format!("{DAY}/rollout-2026-12-20T10-00-00-{PARENT}.jsonl.zst"));
    fs::write(
        &parent_zst,
        zstd::stream::encode_all(parent.as_bytes(), 0).unwrap(),
    )
    .unwrap();
    write(
        &rollout(&a, "11-00-00", THREAD),
        &meta(serde_json::json!({
            "id": THREAD,
            "history_base": {"thread_id": PARENT, "end_ordinal_exclusive": 2},
            "model_provider": "openai"
        })),
    );
    let segment = meta(serde_json::json!({
        "id": THREAD,
        "history_base": {"thread_id": THREAD, "end_ordinal_exclusive": 4},
        "model_provider": "openai"
    }));
    let segment_path = rollout(&a, "12-00-00", &format!("{THREAD}_{SEGMENT}"));
    write(&segment_path, &segment);
    fs::write(
        segment_path.with_extension("jsonl.zst"),
        zstd::stream::encode_all(segment.as_bytes(), 0).unwrap(),
    )
    .unwrap();
    let source = AgentInstanceId::default_for(AgentType::Codex);
    let target = work(AgentType::Codex);
    h.instance(&source, CODEX_HOME, &a);
    h.instance(&target, CODEX_HOME, &b);
    let conv = h.conversation(AgentType::Codex, Some(THREAD)).await;

    let done = h.move_to(conv, &target, by_hand()).await.unwrap();
    assert_eq!(done.method, MoveMethod::Transplant);
    for file in files::files_under(&a) {
        let rel = file.strip_prefix(&a).unwrap();
        assert_eq!(fs::read(b.join(rel)).unwrap(), fs::read(&file).unwrap());
    }
    let current = b.join(format!(
        "{DAY}/rollout-2026-12-20T12-00-00-{THREAD}_{SEGMENT}.jsonl"
    ));
    assert!(h.runtime.calls().contains(&FakeMoveCall::ResumeUnder {
        conversation_id: conv,
        target: target.clone(),
        plan: ResumePlan::Existing {
            session_id: THREAD.to_owned(),
            store: Some(current),
        },
        start: SwitchStart::default(),
    }));
}

#[tokio::test]
async fn a_pi_transplant_copies_into_bs_session_dir_and_names_the_file() {
    let h = Harness::new().await;
    let a = h.dir("pi-a");
    let b = h.dir("pi-b");
    let rel = format!("sessions/--Users-demo-app--/2026-12-20T10-00-00-000Z_{PI_ID}.jsonl");
    write(
        &a.join(&rel),
        &format!(
            "{}\n{}\n",
            serde_json::json!({"type": "session", "id": PI_ID}),
            serde_json::json!({"type": "model_change", "provider": "anthropic"}),
        ),
    );
    let source = AgentInstanceId::default_for(AgentType::Pi);
    let target = work(AgentType::Pi);
    h.instance(&source, PI_AGENT_DIR, &a);
    h.instance(&target, PI_AGENT_DIR, &b);
    let conv = h.conversation(AgentType::Pi, Some(PI_ID)).await;

    let done = h.move_to(conv, &target, by_hand()).await.unwrap();
    assert_eq!(done.method, MoveMethod::Transplant);
    assert_eq!(
        fs::read(b.join(&rel)).unwrap(),
        fs::read(a.join(&rel)).unwrap()
    );
    assert!(h.runtime.calls().contains(&FakeMoveCall::ResumeUnder {
        conversation_id: conv,
        target,
        plan: ResumePlan::Existing {
            session_id: PI_ID.to_owned(),
            store: Some(b.join(&rel)),
        },
        start: SwitchStart::default(),
    }));
}

#[tokio::test]
async fn one_history_group_resumes_in_place_without_copying() {
    let h = Harness::new().await;
    let (conv, a, _) = h.claude().await;
    let target = work(AgentType::ClaudeCode);
    // In A's config dir.
    h.instance(&target, CLAUDE_CONFIG_DIR, &a);
    let done = h.move_to(conv, &target, by_hand()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::ResumeInGroup, false));
    let moves = h.rows(conv).await;
    assert_eq!(moves[0].method, "resume_in_group");
    assert_eq!(record::planned_of(&moves[0]), Vec::<PlannedFile>::new());
    assert_eq!(
        h.conv(conv).await.agent_instance,
        Some(target.to_string())
    );
}

/// How a conversation on Codex's own settings, whose thread names `session`,
/// moves to a source in the same history group that runs on the provider `to`,
/// the group's `config.toml` being `config`.
async fn codex_plan(session: &str, to: &str, config: &str) -> MovePlan {
    codex_plan_between(
        session,
        (&AgentInstanceId::default_for(AgentType::Codex), None),
        (&work(AgentType::Codex), Some(to)),
        config,
    )
    .await
}

/// [`codex_plan`] from one source on its provider to another.
async fn codex_plan_between(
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
        let mut view = view(instance, CODEX_HOME, &home);
        view.provider = provider.map(str::to_owned);
        h.runtime.set(|state| {
            state.views.insert(instance.clone(), view);
        });
    }
    let conv = h.conversation(AgentType::Codex, Some(ROOT)).await;
    h.put_on(conv, from.0).await;
    h.plan(conv, to.0).await
}

#[tokio::test]
async fn a_codex_thread_resumes_only_with_its_own_provider() {
    let fresh = MovePlan::FreshWithHistory {
        why: HandoffReason::ProviderMismatch,
    };
    for (session, to, plan) in [
        ("openai", "openai", &MovePlan::ResumeInGroup),
        ("codeg-0a1b2c3d4e", "codeg-0a1b2c3d4e", &MovePlan::ResumeInGroup),
        ("codeg-0a1b2c3d4e", "codeg-5f6a7b8c9d", &fresh),
        ("codeg-0a1b2c3d4e", "openai", &fresh),
        ("openai", "codeg-0a1b2c3d4e", &fresh),
        ("relay", "openai", &fresh),
    ] {
        assert_eq!(&codex_plan(session, to, "").await, plan, "{session} to {to}");
    }
}

/// `config.toml` may send the built-in provider to another address: its
/// threads must never be sent to a login's, nor a login's there.
#[tokio::test]
async fn a_thread_of_the_agents_own_address_never_resumes_on_a_login() {
    let moved = "openai_base_url = \"https://relay.example/v1\"\n";
    let fresh = MovePlan::FreshWithHistory {
        why: HandoffReason::ProviderMismatch,
    };
    assert_eq!(codex_plan("openai", "openai", moved).await, fresh);

    let own = AgentInstanceId::default_for(AgentType::Codex);
    let login = work(AgentType::Codex);
    let other = AgentInstanceId::new(AgentType::Codex, "other").unwrap();
    let openai = Some("openai");
    let back = codex_plan_between("openai", (&login, openai), (&own, None), moved).await;
    assert_eq!(back, fresh);
    // Between two logins the file says nothing.
    let between = codex_plan_between("openai", (&login, openai), (&other, openai), moved).await;
    assert_eq!(between, MovePlan::ResumeInGroup);
}

#[tokio::test]
async fn an_acp_conversation_goes_to_another_folder_with_the_latest_of_it() {
    let h = Harness::new().await;
    let source = AgentInstanceId::default_for(AgentType::Gemini);
    let target = work(AgentType::Gemini);
    h.instance(&source, GEMINI_HOME, &h.dir("gemini-a"));
    h.instance(&target, GEMINI_HOME, &h.dir("gemini-b"));
    let conv = h.conversation(AgentType::Gemini, Some("s-1")).await;

    // With nothing saved there is nothing to go on with, and nothing changes.
    h.runtime.set(|state| state.items.clear());
    assert_eq!(
        h.move_to(conv, &target, by_hand()).await,
        Err(MoveError::Refused {
            reason: RefuseReason::NoHistory
        })
    );
    assert!(h.rows(conv).await.is_empty());
    assert!(h.runtime.calls().is_empty());

    h.runtime.set(|state| state.items = transcript());
    let done = h.move_to(conv, &target, by_hand()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::FreshWithHandoff, true));
    assert_eq!(h.given(), Vec::<Item>::new());
    assert!(matches!(h.send(conv, "carry on").await, HandoffSend::Committed(_)));
    assert!(h.sent().0.contains("Assistant: General Kenobi"));

    // With no session yet there is nothing to leave behind.
    let empty = h.conversation(AgentType::Gemini, None).await;
    let done = h.move_to(empty, &target, by_hand()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::ResumeInGroup, false));
}

#[tokio::test]
async fn an_acp_session_a_folder_mate_has_open_isnt_taken_from_it() {
    let h = Harness::new().await;
    let target = work(AgentType::Gemini);
    let folder = h.dir("gemini");
    h.instance(
        &AgentInstanceId::default_for(AgentType::Gemini),
        GEMINI_HOME,
        &folder,
    );
    h.instance(&target, GEMINI_HOME, &folder);
    let conv = h.conversation(AgentType::Gemini, Some("s-1")).await;
    assert_eq!(h.plan(conv, &target).await, MovePlan::ResumeInGroup);

    let holder = h.conversation(AgentType::Gemini, None).await;
    h.put_on(holder, &target).await;
    let mut row = h.conv(holder).await.into_active_model();
    row.external_id = Set(Some("s-1".to_owned()));
    row.update(&h.db.conn).await.unwrap();
    assert_eq!(
        h.plan(conv, &target).await,
        MovePlan::FreshWithHandoff {
            why: HandoffReason::DestinationDiffers
        }
    );
}

/// Codeg's own transcript is all there is of such an agent's conversation: it
/// goes on from that, wherever the account keeps its files.
#[tokio::test]
async fn an_agent_whose_history_is_codegs_goes_on_from_the_transcript() {
    let h = Harness::new().await;
    let folder = h.dir("trae");
    let target = work(AgentType::Trae);
    h.instance(
        &AgentInstanceId::default_for(AgentType::Trae),
        "OWN_HOME",
        &folder,
    );
    h.instance(&target, "OWN_HOME", &folder);
    let conv = h.conversation(AgentType::Trae, Some("s-1")).await;
    // More than it can be told.
    h.runtime.set(|state| {
        state.context_window = Some(4_000);
        state.looks_up = true;
        let long = "word ".repeat(200);
        state.items.extend((0..10).map(|n| assistant(&format!("b{n}"), &long)));
    });
    let done = h.move_to(conv, &target, by_the_rules(Some("continue"))).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::FreshWithHandoff, false));
    let (handoff, message) = h.sent();
    assert!(handoff.contains("User: hello there"));
    let rest = format!("get_session_info (codeg-mcp) with session_id {conv} ");
    assert!(handoff.contains(&rest), "{handoff}");
    assert_eq!(message, "continue");
}

// ---------------------------------------------------------------------------
// There and back again
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_claude_session_comes_back_with_what_was_added() {
    let h = Harness::new().await;
    let (conv, a, b) = h.claude().await;
    let home = AgentInstanceId::default_for(AgentType::ClaudeCode);
    let away = work(AgentType::ClaudeCode);
    let main = format!("projects/{BUCKET}/{CLAUDE_ID}.jsonl");
    let agent = |n: u32| format!("projects/{BUCKET}/{CLAUDE_ID}/subagents/agent-{n}.jsonl");
    let task = format!("tasks/{CLAUDE_ID}/1.json");
    write(&a.join(&task), "{\"status\":\"pending\"}");
    h.move_to(conv, &away, by_hand()).await.unwrap();

    // On B the conversation and its sub-agent go on, another one starts, and
    // the task list is written anew.
    append(&b.join(&main), &claude_line(CLAUDE_ID, "on b"));
    append(&b.join(agent(1)), "{\"on\":\"b\"}\n");
    write(&b.join(agent(2)), "{}\n");
    write(&b.join(&task), "{\"status\":\"completed\"}");
    assert_eq!(h.plan(conv, &home).await, MovePlan::Transplant);
    let done = h.move_to(conv, &home, by_hand()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::Transplant, false));
    for rel in [main.clone(), agent(1), agent(2), task.clone()] {
        same(&a.join(&rel), &b.join(&rel));
    }

    // And there once more.
    append(&a.join(&main), &claude_line(CLAUDE_ID, "on a"));
    let done = h.move_to(conv, &away, by_hand()).await.unwrap();
    assert_eq!(done.method, MoveMethod::Transplant);
    same(&a.join(&main), &b.join(&main));
    let row = h.conv(conv).await;
    assert_eq!(row.agent_instance, Some(away.to_string()));
    assert_eq!(row.external_id.as_deref(), Some(CLAUDE_ID));
}

/// The plan the user changed in the first account's folder meanwhile is
/// theirs: the session goes on there with it.
#[tokio::test]
async fn a_file_changed_in_the_account_that_was_left_survives_coming_back() {
    let h = Harness::new().await;
    let (conv, a, b) = h.claude().await;
    let home = AgentInstanceId::default_for(AgentType::ClaudeCode);
    let away = work(AgentType::ClaudeCode);
    let task = format!("tasks/{CLAUDE_ID}/1.json");
    write(&a.join(&task), "as it was");
    h.move_to(conv, &away, by_hand()).await.unwrap();
    same(&a.join(&task), &b.join(&task));

    append(&claude_file(&b, CLAUDE_ID), &claude_line(CLAUDE_ID, "on b"));
    write(&b.join(&task), "as B has it");
    write(&a.join(&task), "as the user has it");
    assert_eq!(h.plan(conv, &home).await, MovePlan::Transplant);
    let done = h.move_to(conv, &home, by_hand()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::Transplant, false));
    same(&claude_file(&a, CLAUDE_ID), &claude_file(&b, CLAUDE_ID));
    assert_eq!(fs::read_to_string(a.join(&task)).unwrap(), "as the user has it");
}

#[tokio::test]
async fn a_codex_thread_comes_back_with_what_was_added() {
    let h = Harness::new().await;
    let (conv, a, b) = h.codex(None).await;
    let home = AgentInstanceId::default_for(AgentType::Codex);
    let away = work(AgentType::Codex);
    let line = |text: &str| format!("{{\"type\":\"event_msg\",\"payload\":\"{text}\"}}\n");
    h.move_to(conv, &away, by_hand()).await.unwrap();
    append(&rollout(&b, "09-00-00", ROOT), &line("on b"));
    let done = h.move_to(conv, &home, by_hand()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::Transplant, false));
    same(&rollout(&a, "09-00-00", ROOT), &rollout(&b, "09-00-00", ROOT));

    // Compacted there, only the login it is on can read the summary.
    append(
        &rollout(&a, "09-00-00", ROOT),
        "{\"type\":\"compacted\",\"payload\":{\"message\":\"\"}}\n",
    );
    assert_eq!(
        h.plan(conv, &away).await,
        MovePlan::FreshWithHistory {
            why: HandoffReason::Compacted
        }
    );
}

#[tokio::test]
async fn a_pi_session_comes_back_with_what_was_added() {
    let h = Harness::new().await;
    let a = h.dir("pi-a");
    let b = h.dir("pi-b");
    let rel = format!("sessions/--Users-demo-app--/2026-12-20T10-00-00-000Z_{PI_ID}.jsonl");
    let header = serde_json::json!({"type": "session", "id": PI_ID});
    write(&a.join(&rel), &format!("{header}\n"));
    let home = AgentInstanceId::default_for(AgentType::Pi);
    let away = work(AgentType::Pi);
    h.instance(&home, PI_AGENT_DIR, &a);
    h.instance(&away, PI_AGENT_DIR, &b);
    let conv = h.conversation(AgentType::Pi, Some(PI_ID)).await;
    h.move_to(conv, &away, by_hand()).await.unwrap();
    append(&b.join(&rel), "{\"type\":\"message\",\"id\":\"m1\"}\n");
    let done = h.move_to(conv, &home, by_hand()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::Transplant, false));
    same(&a.join(&rel), &b.join(&rel));
}

/// What was brought up to date stays when the move fails: it is the same
/// session, only further on.
#[tokio::test]
async fn a_move_back_that_fails_leaves_the_newer_version() {
    let h = Harness::new().await;
    let (conv, a, b) = h.claude().await;
    let home = AgentInstanceId::default_for(AgentType::ClaudeCode);
    h.move_to(conv, &work(AgentType::ClaudeCode), by_hand())
        .await
        .unwrap();
    append(&claude_file(&b, CLAUDE_ID), &claude_line(CLAUDE_ID, "on b"));
    h.runtime.set(|state| {
        state.resume_error = Some(MoveError::Failed {
            message: "A wouldn't start".to_owned(),
        })
    });
    h.move_to(conv, &home, by_hand())
        .await
        .unwrap_err();
    same(&claude_file(&a, CLAUDE_ID), &claude_file(&b, CLAUDE_ID));
    assert_eq!(h.last_move(conv).await.1, MoveStatus::RolledBack);

    h.runtime.set(|state| state.resume_error = None);
    let done = h.move_to(conv, &home, by_hand()).await.unwrap();
    assert_eq!(done.method, MoveMethod::Transplant);
}

#[tokio::test]
async fn two_versions_that_went_on_apart_dont_go_over_each_other() {
    let h = Harness::new().await;
    let (conv, a, b) = h.codex(None).await;
    let home = AgentInstanceId::default_for(AgentType::Codex);
    h.move_to(conv, &work(AgentType::Codex), by_hand())
        .await
        .unwrap();
    append(&rollout(&a, "09-00-00", ROOT), "{\"on\":\"a\"}\n");
    append(&rollout(&b, "09-00-00", ROOT), "{\"on\":\"b\"}\n");
    let was = fs::read_to_string(rollout(&a, "09-00-00", ROOT)).unwrap();
    assert_eq!(
        h.plan(conv, &home).await,
        MovePlan::FreshWithHistory {
            why: HandoffReason::DestinationDiffers
        }
    );
    let done = h.move_to(conv, &home, by_hand()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::FreshWithHistory, true));
    assert_eq!(fs::read_to_string(rollout(&a, "09-00-00", ROOT)).unwrap(), was);
}

// ---------------------------------------------------------------------------
// A new session with the whole conversation
// ---------------------------------------------------------------------------

fn ids(items: &[Item]) -> Vec<&str> {
    items.iter().map(|item| item.id.as_str()).collect()
}

#[tokio::test]
async fn a_codex_conversation_goes_to_another_provider_with_everything() {
    let h = Harness::new().await;
    let (conv, _, b) = h.codex(Some("codeg-provider-8")).await;
    let target = work(AgentType::Codex);
    h.runtime.set(|state| state.items.push(tool("t1", "ok")));
    let done = h.move_to(conv, &target, by_hand()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::FreshWithHistory, true));
    assert_eq!(ids(&h.given()), ["u1", "a1", "t1"], "no reasoning");
    assert!(files::files_under(&b).is_empty(), "nothing is copied");
    // The same move again is the same pending move.
    let again = h.move_to(conv, &target, by_hand()).await.unwrap();
    assert_eq!(again, done);

    // It has the conversation: the message goes on its own, and nobody waits
    // for the store to show it.
    h.runtime.set(|state| state.confirm = Some(false));
    assert_eq!(
        h.send(conv, "carry on").await,
        HandoffSend::Committed(outcome(MoveMethod::FreshWithHistory, false))
    );
    assert_eq!(h.sent(), (String::new(), "carry on".to_owned()));
    assert_eq!(
        h.last_move(conv).await,
        ("fresh_with_history".to_owned(), MoveStatus::Committed)
    );
    let row = h.conv(conv).await;
    assert_eq!(row.agent_instance, Some(target.to_string()));
    assert_eq!(row.external_id.as_deref(), Some("fresh-session"));
}

#[tokio::test]
async fn a_first_command_the_driver_answers_commits_a_session_that_has_it_all() {
    let h = Harness::new().await;
    let (conv, _, _) = h.codex(Some("codeg-provider-8")).await;
    h.runtime
        .set(|state| state.dispatch = DispatchOutcome::Handled);
    h.move_to(conv, &work(AgentType::Codex), by_hand())
        .await
        .unwrap();
    assert!(matches!(h.send(conv, "/status").await, HandoffSend::Committed(_)));
}

#[tokio::test]
async fn the_message_that_is_sent_again_isnt_given_as_well() {
    let h = Harness::new().await;
    let (conv, _, _) = h.codex(Some("codeg-provider-8")).await;
    h.runtime
        .set(|state| state.items.push(user("u2", "now the tests")));
    let done = h
        .move_to(conv, &work(AgentType::Codex), by_the_rules(Some("now the tests")))
        .await
        .unwrap();
    assert_eq!(done, outcome(MoveMethod::FreshWithHistory, false));
    assert_eq!(ids(&h.given()), ["u1", "a1"]);
    assert_eq!(h.sent().1, "now the tests");
}

/// Nor where whoever moves the conversation sends it, as the next message.
#[tokio::test]
async fn the_message_that_comes_next_isnt_given_as_well() {
    let h = Harness::new().await;
    let (conv, _, _) = h.codex(Some("codeg-provider-8")).await;
    h.runtime
        .set(|state| state.items.push(user("u2", "now the tests")));
    let opts = MoveOpts {
        first_message: by_the_rules(Some("now the tests")).first_message,
        ..by_hand()
    };
    let done = h.move_to(conv, &work(AgentType::Codex), opts).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::FreshWithHistory, true));
    assert_eq!(ids(&h.given()), ["u1", "a1"]);
    let sent = |call: &FakeMoveCall| matches!(call, FakeMoveCall::SendHandoff { .. });
    assert!(!h.runtime.calls().iter().any(sent), "it waits for it");
}

/// What the target was when the session was opened there, it isn't any more.
#[tokio::test]
async fn a_session_that_waits_on_what_is_out_of_date_is_replaced() {
    let h = Harness::new().await;
    let (conv, _, _) = h.codex(Some("codeg-provider-8")).await;
    let target = work(AgentType::Codex);
    let waits = h.move_to(conv, &target, by_hand()).await.unwrap();
    let opts = MoveOpts {
        outdated: true,
        ..by_hand()
    };
    assert_eq!(h.move_to(conv, &target, opts).await.unwrap(), waits);
    let moves: Vec<_> = h.rows(conv).await.into_iter().map(|row| row.status).collect();
    assert_eq!(moves, [MoveStatus::RolledBack, MoveStatus::Pending]);
    let calls = h.runtime.calls().into_iter();
    let opened = calls.filter(|call| matches!(call, FakeMoveCall::ResumeUnder { .. }));
    assert_eq!(opened.count(), 2);

    // Where it is the source the conversation is on, going back to the session
    // it left isn't enough.
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    let home = AgentInstanceId::default_for(AgentType::ClaudeCode);
    let waits = one_level_down(&h.db.conn, &h.runtime, conv, refused()).await;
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

#[tokio::test]
async fn a_conversation_too_long_for_the_model_goes_with_the_latest_of_it() {
    let h = Harness::new().await;
    let (conv, _, _) = h.codex(Some("codeg-provider-8")).await;
    let target = work(AgentType::Codex);
    h.runtime.set(|state| {
        state.context_window = Some(4_000);
        state.looks_up = true;
        let long = "word ".repeat(1_000);
        state.items = (0..10)
            .map(|n| assistant(&format!("a{n}"), &long))
            .chain([user("last", "and then?")])
            .collect();
    });
    assert_eq!(
        h.plan(conv, &target).await,
        MovePlan::FreshWithHandoff {
            why: HandoffReason::TooLong
        }
    );
    let done = h.move_to(conv, &target, by_hand()).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::FreshWithHandoff, true));
    let given = h.given();
    assert_eq!(ids(&given)[0], "omitted");
    let note = serde_json::to_string(&given[0]).unwrap();
    assert!(note.contains(&format!("get_session_info (codeg-mcp) with session_id {conv} ")));
    assert_eq!(ids(&given)[given.len() - 1], "last");
    assert!(given.len() < 5);
    // Still as items: the message needs no handoff.
    assert!(matches!(h.send(conv, "carry on").await, HandoffSend::Committed(_)));
    assert_eq!(h.sent().0, "");
}

// ---------------------------------------------------------------------------
// The account that is left
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_account_that_is_signed_out_or_gone_can_still_be_left() {
    let h = Harness::new().await;
    let (conv, a, _) = h.claude().await;
    let home = AgentInstanceId::default_for(AgentType::ClaudeCode);
    let target = work(AgentType::ClaudeCode);
    // Its files are enough.
    h.runtime.set(|state| {
        let view = state.views.get_mut(&home).unwrap();
        view.ready = false;
        view.cli_version = None;
    });
    assert_eq!(h.plan(conv, &target).await, MovePlan::Transplant);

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
    let (conv, a, _) = h.codex(None).await;
    fs::remove_dir_all(&a).unwrap();
    assert_eq!(
        h.plan(conv, &work(AgentType::Codex)).await,
        MovePlan::FreshWithHistory {
            why: HandoffReason::HistoryUnreadable
        }
    );
}

// ---------------------------------------------------------------------------
// Destinations
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_identical_destination_is_reused_and_survives_a_rollback() {
    let h = Harness::new().await;
    let (conv, a, b) = h.claude().await;
    let dest = claude_file(&b, CLAUDE_ID);
    write(&dest, &fs::read_to_string(claude_file(&a, CLAUDE_ID)).unwrap());
    h.runtime.set(|state| {
        state.resume_error = Some(MoveError::Failed {
            message: "B wouldn't start".to_owned(),
        })
    });

    let error = h
        .move_to(conv, &work(AgentType::ClaudeCode), by_hand())
        .await
        .unwrap_err();
    assert!(matches!(error, MoveError::Failed { .. }));
    assert!(dest.exists(), "it was there before: never deleted");
    assert!(
        !b.join(format!("file-history/{CLAUDE_ID}/v1")).exists(),
        "what this move published goes"
    );
    let moves = h.rows(conv).await;
    assert_eq!(moves[0].status, MoveStatus::RolledBack);
    assert_eq!(moves[0].failure_code.as_deref(), Some("resume_failed"));
    assert!(record::planned_of(&moves[0])
        .iter()
        .any(|file| file.path == dest && file.existed));
    assert_eq!(h.conv(conv).await.agent_instance, None, "still on A");
}

#[tokio::test]
async fn a_differing_destination_starts_fresh_and_waits_for_the_next_send() {
    let h = Harness::new().await;
    let (conv, _, b) = h.claude().await;
    let target = work(AgentType::ClaudeCode);
    let dest = claude_file(&b, CLAUDE_ID);
    write(&dest, "someone else's\n");

    let owner = Some("work_task".to_owned());
    let opts = MoveOpts {
        owner: owner.clone(),
        ..by_hand()
    };
    let done = h.move_to(conv, &target, opts).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::FreshWithHandoff, true));
    assert_eq!(fs::read_to_string(&dest).unwrap(), "someone else's\n");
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
            history: Vec::new(),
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
    let sent = h
        .runtime
        .calls()
        .into_iter()
        .find_map(|call| match call {
            FakeMoveCall::SendHandoff {
                handoff,
                first_message,
                ..
            } => Some((handoff, first_message)),
            _ => None,
        })
        .unwrap();
    assert_eq!(sent.1, "carry on");
    assert!(sent.0.contains("User: hello there"));
    assert!(sent.0.contains("Assistant: General Kenobi"));
    assert!(!sent.0.contains("private reasoning"));
    let row = h.conv(conv).await;
    assert_eq!(row.agent_instance, Some(target.to_string()));
    assert_eq!(row.external_id.as_deref(), Some("fresh-session"));
    assert_eq!(h.rows(conv).await[0].status, MoveStatus::Committed);
    // Nothing is pending any more.
    assert_eq!(h.send(conv, "more").await, HandoffSend::NoPendingMove);
}

#[tokio::test]
async fn a_session_another_conversation_holds_on_the_target_starts_fresh() {
    let target = work(AgentType::ClaudeCode);
    for shared in [false, true] {
        let h = Harness::new().await;
        let (conv, a, b) = h.claude().await;
        if shared {
            // One history group, which would resume the session in place.
            h.instance(&target, CLAUDE_CONFIG_DIR, &a);
        } else {
            // The same copy, which would be reused.
            let own = fs::read_to_string(claude_file(&a, CLAUDE_ID)).unwrap();
            write(&claude_file(&b, CLAUDE_ID), &own);
        }
        let holder = h.conversation(AgentType::ClaudeCode, None).await;
        h.put_on(holder, &target).await;
        let mut row = h.conv(holder).await.into_active_model();
        row.external_id = Set(Some(CLAUDE_ID.to_owned()));
        row.update(&h.db.conn).await.unwrap();

        assert_eq!(
            h.plan(conv, &target).await,
            MovePlan::FreshWithHandoff {
                why: HandoffReason::DestinationDiffers
            }
        );
        let done = h.move_to(conv, &target, by_hand()).await.unwrap();
        assert_eq!(done, outcome(MoveMethod::FreshWithHandoff, true));
        assert_eq!(
            h.send(conv, "carry on").await,
            HandoffSend::Committed(outcome(MoveMethod::FreshWithHandoff, false))
        );
        assert_eq!(
            h.conv(conv).await.external_id.as_deref(),
            Some("fresh-session")
        );
        assert_eq!(
            h.conv(holder).await.external_id.as_deref(),
            Some(CLAUDE_ID),
            "the holder keeps its session"
        );
    }
}

#[tokio::test]
async fn a_fresh_send_that_isnt_accepted_stays_on_a() {
    let h = Harness::new().await;
    let (conv, _, b) = h.claude().await;
    write(&claude_file(&b, CLAUDE_ID), "someone else's\n");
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

#[tokio::test]
async fn a_fresh_session_commits_only_once_bs_store_holds_the_message() {
    let h = Harness::new().await;
    let (conv, _, b) = h.claude().await;
    let target = work(AgentType::ClaudeCode);
    write(&claude_file(&b, CLAUDE_ID), "someone else's\n");
    // Read the files for real.
    h.runtime.set(|state| state.confirm = None);

    h.move_to(conv, &target, by_hand()).await.unwrap();
    // Accepted, but the store never shows it.
    assert_eq!(
        h.send(conv, "carry on").await,
        HandoffSend::NotCommitted {
            dispatch: DispatchOutcome::Accepted
        }
    );
    assert_eq!(h.rows(conv).await[0].failure_code.as_deref(), Some("handoff_unconfirmed"));
    assert_eq!(h.conv(conv).await.agent_instance, None);

    // Again, and this time B writes it.
    h.move_to(conv, &target, by_hand()).await.unwrap();
    write(
        &claude_file(&b, "fresh-session"),
        &claude_line("fresh-session", "carry on"),
    );
    assert!(matches!(
        h.send(conv, "carry on").await,
        HandoffSend::Committed(_)
    ));
    let moves = h.rows(conv).await;
    assert_eq!(moves.len(), 2);
    assert_eq!(moves[1].seq, 2);
    assert_eq!(moves[1].status, MoveStatus::Committed);
    assert_eq!(h.conv(conv).await.agent_instance, Some(target.to_string()));
}

#[tokio::test]
async fn moving_back_before_the_send_costs_nothing() {
    let h = Harness::new().await;
    let (conv, _, b) = h.claude().await;
    write(&claude_file(&b, CLAUDE_ID), "someone else's\n");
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
    let (conv, _, b) = h.claude().await;
    write(&claude_file(&b, CLAUDE_ID), "someone else's\n");
    h.move_to(conv, &work(AgentType::ClaudeCode), by_hand())
        .await
        .unwrap();
    let before = h.runtime.calls().len();

    // The waiting session is let go of, and then a card is in the way.
    h.runtime.set(|state| state.live.turn_requests = 1);
    assert_eq!(
        one_level_down(&h.db.conn, &h.runtime, conv, refused()).await,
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
    let (conv, _, b) = h.claude().await;
    write(&claude_file(&b, CLAUDE_ID), "someone else's\n");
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
    let (conv, _, b) = h.claude().await;
    let target = work(AgentType::ClaudeCode);
    write(&claude_file(&b, CLAUDE_ID), "someone else's\n");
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
        let (conv, _, b) = h.claude().await;
        write(&claude_file(&b, CLAUDE_ID), "someone else's\n");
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
    let (conv, _, b) = h.claude().await;
    write(&claude_file(&b, CLAUDE_ID), "someone else's\n");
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
    let (conv, _, b) = h.claude().await;
    write(&claude_file(&b, CLAUDE_ID), "someone else's\n");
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
            to_store: Some(to_store),
            method: MoveMethod::Transplant,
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
async fn a_crash_mid_copy_or_mid_publish_is_rolled_back_at_startup() {
    let h = Harness::new().await;
    let (conv, a, b) = h.claude().await;
    let from = AgentInstanceId::default_for(AgentType::ClaudeCode);
    let to = work(AgentType::ClaudeCode);
    let b_store = native(&to, CLAUDE_CONFIG_DIR, &b);
    let roots = b_store.write_roots();
    let copies = super::collect::collect(
        AgentType::ClaudeCode,
        &native(&from, CLAUDE_CONFIG_DIR, &a),
        &b_store,
        CLAUDE_ID,
    )
    .unwrap()
    .copies;
    assert_eq!(copies.len(), 3);

    // Mid-publish: staged, the first file published, then the crash.
    let mid_publish = pending_row(&h, conv, &from, &to, &b_store.segment).await;
    let mut planned =
        files::plan_files(&copies, &Copied::default(), mid_publish.id, &roots).unwrap();
    record::set_planned_files(&h.db.conn, mid_publish.id, &planned)
        .await
        .unwrap();
    files::stage(&mut planned, &roots).unwrap();
    record::set_planned_files(&h.db.conn, mid_publish.id, &planned)
        .await
        .unwrap();
    files::publish(&mut planned[..1], &roots).unwrap();
    let published = planned[0].path.clone();
    let staged = planned[1].tmp.clone().unwrap();
    assert!(published.exists() && staged.exists());

    // Mid-copy, on another conversation (with no session of its own: an
    // account's conversations each hold another one): a torn temp file.
    let other = h.conversation(AgentType::ClaudeCode, None).await;
    let mid_copy = pending_row(&h, other, &from, &to, &b_store.segment).await;
    let nothing = Copied::default();
    let torn = files::plan_files(&copies[1..2], &nothing, mid_copy.id, &roots).unwrap();
    record::set_planned_files(&h.db.conn, mid_copy.id, &torn)
        .await
        .unwrap();
    let torn_tmp = torn[0].tmp.clone().unwrap();
    write(&torn_tmp, "half");

    assert_eq!(recover_pending_moves(&h.db.conn).await, 2);
    assert!(!published.exists(), "published by the move, unchanged");
    assert!(!staged.exists());
    assert!(!torn_tmp.exists());
    assert!(claude_file(&a, CLAUDE_ID).exists());
    for id in [conv, other] {
        let moves = h.rows(id).await;
        assert_eq!(moves[0].status, MoveStatus::RolledBack);
        assert_eq!(moves[0].failure_code.as_deref(), Some("interrupted"));
        assert!(moves[0].rolled_back_at.is_some());
        assert_eq!(h.conv(id).await.agent_instance, None);
    }
    assert_eq!(recover_pending_moves(&h.db.conn).await, 0);
}

#[tokio::test]
async fn a_shared_codex_ancestor_survives_a_rollback_after_another_move_commits() {
    let h = Harness::new().await;
    let a = h.dir("codex-a");
    let b = h.dir("codex-b");
    write(
        &rollout(&a, "09-00-00", ROOT),
        &meta(serde_json::json!({"id": ROOT})),
    );
    write(
        &rollout(&a, "10-00-00", THREAD),
        &meta(serde_json::json!({"id": THREAD, "forked_from_id": ROOT})),
    );
    write(
        &rollout(&a, "11-00-00", SIBLING),
        &meta(serde_json::json!({"id": SIBLING, "forked_from_id": ROOT})),
    );
    let source = AgentInstanceId::default_for(AgentType::Codex);
    let target = work(AgentType::Codex);
    h.instance(&source, CODEX_HOME, &a);
    h.instance(&target, CODEX_HOME, &b);
    let a_store = native(&source, CODEX_HOME, &a);
    let b_store = native(&target, CODEX_HOME, &b);
    let roots = b_store.write_roots();

    // The first move published the ancestor and its thread, then stopped.
    let first = h.conversation(AgentType::Codex, Some(THREAD)).await;
    let row = pending_row(&h, first, &source, &target, &b_store.segment).await;
    let copies = super::collect::collect(AgentType::Codex, &a_store, &b_store, THREAD)
        .unwrap()
        .copies;
    let mut planned = files::plan_files(&copies, &Copied::default(), row.id, &roots).unwrap();
    files::stage(&mut planned, &roots).unwrap();
    record::set_planned_files(&h.db.conn, row.id, &planned)
        .await
        .unwrap();
    files::publish(&mut planned, &roots).unwrap();
    record::set_planned_files(&h.db.conn, row.id, &planned)
        .await
        .unwrap();

    // The second reuses the identical ancestor and commits.
    let second = h.conversation(AgentType::Codex, Some(SIBLING)).await;
    let done = h
        .move_to(second, &target, by_hand())
        .await
        .unwrap();
    assert_eq!(done.method, MoveMethod::Transplant);
    let ancestor = rollout(&b, "09-00-00", ROOT);
    assert!(record::planned_of(&h.rows(second).await[0])
        .iter()
        .any(|file| file.path == ancestor && file.existed));

    // The first rolls back: its own thread goes, the shared ancestor stays.
    assert_eq!(recover_pending_moves(&h.db.conn).await, 1);
    assert!(ancestor.exists());
    assert!(!rollout(&b, "10-00-00", THREAD).exists());
    assert!(rollout(&b, "11-00-00", SIBLING).exists());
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

/// A tool that swaps the agent's own settings keeps the provider's id: where
/// the last turn went tells.
#[tokio::test]
async fn a_codex_thread_goes_on_only_where_its_last_turn_went() {
    let own = AgentInstanceId::default_for(AgentType::Codex);
    let at = |address: Option<&str>, credential: &str| LastRoute {
        base_url: address.map(str::to_owned),
        credential: Some(credential.to_owned()),
        ..LastRoute::default()
    };
    let there = at(Some("https://one.example/v1"), "key-1");
    let changed = MovePlan::FreshWithHistory {
        why: HandoffReason::ProviderMismatch,
    };
    let compacted = MovePlan::FreshWithHistory {
        why: HandoffReason::Compacted,
    };
    for (now, plan) in [
        (there.clone(), MovePlan::ResumeInGroup),
        (at(Some("https://two.example/v1"), "key-1"), changed.clone()),
        (at(None, "key-1"), changed),
        // Another key's holder can't read the summary.
        (at(Some("https://one.example/v1"), "key-2"), compacted),
    ] {
        let h = Harness::new().await;
        let (conv, a, _) = h.codex(None).await;
        let config = "[model_providers.custom]\nbase_url = \"https://two.example/v1\"\n";
        write(&a.join("config.toml"), config);
        write(
            &rollout(&a, "09-00-00", ROOT),
            &meta(serde_json::json!({"id": ROOT, "model_provider": "custom"})),
        );
        append(
            &rollout(&a, "09-00-00", ROOT),
            "{\"type\":\"compacted\",\"payload\":{\"message\":\"\"}}\n",
        );
        h.runtime.set(|state| {
            let view = state.views.get_mut(&own).unwrap();
            view.provider = Some("custom".to_owned());
            view.route = Some(now.clone());
        });
        conversation_source_service::set_last_route(&h.db.conn, conv, Some(&there))
            .await
            .unwrap();
        assert_eq!(h.plan(conv, &own).await, plan, "{now:?}");
        if plan != MovePlan::ResumeInGroup {
            let reopen = MoveOpts::new(MoveReason::Reopened);
            h.move_to(conv, &own, reopen).await.unwrap();
            let row = h.rows(conv).await.pop().unwrap();
            assert_eq!(row.reason, "history_refused");
        }
    }
}

// ---------------------------------------------------------------------------
// Segments, history, one level down
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_fresh_transplant_fresh_chain_records_one_row_per_segment() {
    let h = Harness::new().await;
    let (conv, a, b) = h.claude().await;
    let home = AgentInstanceId::default_for(AgentType::ClaudeCode);
    let second = work(AgentType::ClaudeCode);
    let third = AgentInstanceId::new(AgentType::ClaudeCode, "third").unwrap();
    let c = h.dir("claude-c");
    h.instance(&third, CLAUDE_CONFIG_DIR, &c);

    // 1. Fresh: B holds something else under the id.
    write(&claude_file(&b, CLAUDE_ID), "someone else's\n");
    h.move_to(conv, &second, by_hand()).await.unwrap();
    assert!(matches!(h.send(conv, "one").await, HandoffSend::Committed(_)));
    write(
        &claude_file(&b, "fresh-session"),
        &claude_line("fresh-session", "one"),
    );

    // 2. Transplant B → C.
    let done = h.move_to(conv, &third, by_hand()).await.unwrap();
    assert_eq!(done.method, MoveMethod::Transplant);
    assert!(claude_file(&c, "fresh-session").exists());

    // 3. Fresh C → A: A holds something else under the id.
    write(&claude_file(&a, "fresh-session"), "someone else's\n");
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
                "transplant",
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
    let (conv, _, _) = h.claude().await;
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
async fn what_a_source_cannot_go_on_with_starts_over_there_with_less() {
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    let target = work(AgentType::ClaudeCode);
    h.move_to(conv, &target, by_hand()).await.unwrap();
    let less = |opts| one_level_down(&h.db.conn, &h.runtime, conv, opts);
    let waits = less(refused()).await.unwrap();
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

    // There is no level below it.
    assert_eq!(less(refused()).await.unwrap(), None);
    assert_eq!(h.rows(conv).await.len(), 2);
}

/// The agent may refuse what it was given before the word that the first
/// message arrived is in: the move that sent it is the one to go on from.
#[tokio::test]
async fn a_refusal_waits_for_the_move_that_made_the_attempt() {
    let h = Harness::new().await;
    let (conv, _, _) = h.codex(Some("codeg-provider-8")).await;
    let target = work(AgentType::Codex);
    let opts = by_the_rules(Some("go on"));
    let (moved, less) = tokio::join!(
        h.move_to(conv, &target, opts),
        one_level_down(&h.db.conn, &h.runtime, conv, refused())
    );
    assert_eq!(moved.unwrap(), outcome(MoveMethod::FreshWithHistory, false));
    assert_eq!(
        less.unwrap(),
        Some(outcome(MoveMethod::FreshWithHandoff, true)),
        "one below the whole history, on the target"
    );
    assert_eq!(h.conv(conv).await.agent_instance, Some(target.to_string()));
}

#[tokio::test]
async fn a_codex_thread_goes_down_every_level_once() {
    let h = Harness::new().await;
    // It never moved: the session itself is the level it is on.
    let (conv, _, _) = h.codex(None).await;
    for (method, handoff) in [
        (MoveMethod::FreshWithHistory, false),
        (MoveMethod::FreshWithHandoff, true),
    ] {
        let name = record::wire(&method);
        h.runtime
            .set(|state| state.new_session_id = format!("session-{name}"));
        let done = one_level_down(&h.db.conn, &h.runtime, conv, refused()).await;
        assert_eq!(done.unwrap(), Some(outcome(method, true)));
        assert_eq!(h.last_move(conv).await, (name.clone(), MoveStatus::Pending));
        // What it was given the first time was refused: the second time it
        // reads the latest instead.
        assert_eq!(h.given().is_empty(), handoff);
        assert!(matches!(h.send(conv, "again").await, HandoffSend::Committed(_)));
        assert_eq!(!h.sent().0.is_empty(), handoff);
        assert_eq!(h.last_move(conv).await, (name, MoveStatus::Committed));
    }
    let done = one_level_down(&h.db.conn, &h.runtime, conv, refused()).await;
    assert_eq!(done.unwrap(), None);
    assert_eq!(h.conv(conv).await.agent_instance, None);
}
