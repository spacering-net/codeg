//! The move engine end to end: a fake runtime, tempdir stores, an in-memory
//! database. Never the real home.

use std::fs;
use std::path::{Path, PathBuf};

use codeg_history::parsers::claude::ClaudeParser;
use codeg_history::parsers::AgentParser;
use codeg_history::segments::SegmentStore;
use codeg_protocol::agent::{
    AgentInstanceId, DispatchOutcome, Failure, FailureClass, HandoffReason, Ineligible, Item,
    ItemBody, ItemId, ItemStatus, MoveActor, MoveError, MoveMethod, MoveOutcome, MovePlan,
    MoveReason, RefuseReason, TurnId, UserBlock, UserMessageSource,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter, QueryOrder, Set,
};

use super::engine::rebind_with;
use super::files::{self, PlannedFile};
use super::record::{self, MoveRow, NewMove};
use super::store::tests::launch_of;
use super::store::{CLAUDE_CONFIG_DIR, CODEX_HOME, PI_AGENT_DIR, PI_SESSION_DIR};
use super::*;
use crate::db::entities::conversation;
use crate::db::entities::conversation_instance_move::{self, MoveStatus};
use crate::db::service::agent_setting_service::{
    self, AgentDefaultInput, AgentSettingsUpdate, ProviderBindingColumns,
};
use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
use crate::db::AppDatabase;
use crate::driver::shell::NativeFileCheck;
use crate::driver::TurnRef;
use crate::models::agent::AgentType;

const GEMINI_HOME: &str = "GEMINI_CLI_HOME";
const CLAUDE_ID: &str = "5d0f4c1e-0000-4000-8000-000000000001";
/// Another Claude session: each conversation row on an account holds its own.
const OTHER_CLAUDE_ID: &str = "5d0f4c1e-0000-4000-8000-000000000002";
const BUCKET: &str = "-Users-demo-app";
const PI_ID: &str = "0f3c1d2e-2222-4000-8000-000000000001";
const ROOT: &str = "019a0000-0000-7000-8000-0000000000c0";
const PARENT: &str = "019a0000-0000-7000-8000-0000000000c1";
const THREAD: &str = "019a0000-0000-7000-8000-0000000000c2";
const SIBLING: &str = "019a0000-0000-7000-8000-0000000000c3";
const SEGMENT: &str = "019a0000-0000-7000-8000-0000000000f1";
const DAY: &str = "sessions/2026/12/20";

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
        let folder = seed_folder(&db, &root.path().to_string_lossy()).await;
        let runtime = FakeMoveRuntime::new();
        runtime.set(|state| state.items = transcript());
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

    let done = h.move_to(conv, &target, MoveOpts::manual(false)).await.unwrap();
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

    let done = h.move_to(conv, &target, MoveOpts::manual(false)).await.unwrap();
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

    let done = h.move_to(conv, &target, MoveOpts::manual(false)).await.unwrap();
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
    }));
}

#[tokio::test]
async fn one_history_group_resumes_in_place_without_copying() {
    let h = Harness::new().await;
    let (conv, a, _) = h.claude().await;
    let target = work(AgentType::ClaudeCode);
    // A preset sharing A's config dir.
    h.instance(&target, CLAUDE_CONFIG_DIR, &a);
    let done = h.move_to(conv, &target, MoveOpts::manual(false)).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::ResumeInGroup, false));
    let moves = h.rows(conv).await;
    assert_eq!(moves[0].method, "resume_in_group");
    assert_eq!(record::planned_of(&moves[0]), Vec::<PlannedFile>::new());
    assert_eq!(
        h.conv(conv).await.agent_instance,
        Some(target.to_string())
    );
}

/// How a conversation whose Codex thread names `session` moves within one
/// history group, from an account on `from` to one on `to`, the default
/// account being bound to the provider row `bound` when there is one and the
/// group's `config.toml` being `config`.
async fn codex_plan(
    session: &str,
    from: Option<&str>,
    to: Option<&str>,
    bound: Option<i32>,
    config: &str,
) -> MovePlan {
    let h = Harness::new().await;
    let home = h.dir("codex");
    write(&home.join("config.toml"), config);
    write(
        &rollout(&home, "09-00-00", ROOT),
        &meta(serde_json::json!({"id": ROOT, "model_provider": session})),
    );
    let source = AgentInstanceId::default_for(AgentType::Codex);
    let target = work(AgentType::Codex);
    for (instance, provider) in [(&source, from), (&target, to)] {
        let mut view = view(instance, CODEX_HOME, &home);
        view.provider = provider.map(str::to_owned);
        h.runtime.set(|state| {
            state.views.insert(instance.clone(), view);
        });
    }
    agent_setting_service::ensure_defaults(
        &h.db.conn,
        &[AgentDefaultInput {
            agent_type: AgentType::Codex,
            registry_id: "codex".to_owned(),
            default_sort_order: 0,
        }],
    )
    .await
    .unwrap();
    agent_setting_service::update(
        &h.db.conn,
        AgentType::Codex,
        AgentSettingsUpdate {
            enabled: true,
            env_json: None,
            binding: ProviderBindingColumns {
                provider_id: bound,
                protocol: None,
                model: None,
            },
        },
    )
    .await
    .unwrap();
    let conv = h.conversation(AgentType::Codex, Some(ROOT)).await;
    move_plan(&h.db.conn, &h.runtime, conv, &target)
        .await
        .unwrap()
}

#[tokio::test]
async fn codex_provider_ids_match_by_what_they_stand_for() {
    let resumes = MovePlan::ResumeInGroup;
    let fresh = MovePlan::FreshWithHandoff {
        why: HandoffReason::ProviderMismatch,
    };
    for (session, from, to, bound, plan) in [
        // From before the group, to an account that shares it; and back once
        // that account is deleted.
        ("openai", Some("codeg-openai"), Some("codeg-openai"), None, &resumes),
        ("codeg-openai", Some("codeg-openai"), None, None, &resumes),
        // The default account's bound provider, by either of its ids.
        ("codeg", Some("codeg-provider-7"), Some("codeg-provider-7"), Some(7), &resumes),
        ("codeg-provider-7", Some("codeg-provider-7"), Some("codeg"), Some(7), &resumes),
        // Other endpoints.
        ("codeg", Some("codeg-provider-7"), Some("codeg-provider-8"), Some(7), &fresh),
        ("codeg", Some("codeg-provider-7"), Some("codeg-openai"), Some(7), &fresh),
        ("openai", Some("codeg-openai"), Some("codeg"), Some(7), &fresh),
        ("codeg", Some("codeg"), Some("codeg-openai"), None, &fresh),
    ] {
        assert_eq!(
            &codex_plan(session, from, to, bound, "").await,
            plan,
            "{session} to {to:?}, bound to {bound:?}"
        );
    }
}

/// A base bound to no provider runs on what its file says; an account that
/// shares it has a login of its own, which its threads must never be sent.
#[tokio::test]
async fn a_thread_of_the_bases_own_endpoint_never_resumes_on_another_login() {
    let fresh = MovePlan::FreshWithHandoff {
        why: HandoffReason::ProviderMismatch,
    };
    let moved = "openai_base_url = \"https://relay.example/v1\"\n";
    let member = Some("codeg-openai");
    for (session, owner, config) in [
        ("codeg", Some("codeg"), ""),
        ("relay", Some("relay"), ""),
        ("openai", None, moved),
    ] {
        let there = codex_plan(session, owner, member, None, config).await;
        assert_eq!(there, fresh, "{session} to a member");
        // Its own threads are its own, also for a preset in its folder.
        let own = codex_plan(session, owner, owner, None, config).await;
        assert_eq!(own, MovePlan::ResumeInGroup, "{session} in its folder");
        let back = codex_plan("codeg-openai", member, owner, None, config).await;
        assert_eq!(back, fresh, "a member's to {session}");
    }
}

#[tokio::test]
async fn an_acp_conversation_never_leaves_its_folder_nor_is_closed_for_it() {
    let h = Harness::new().await;
    let source = AgentInstanceId::default_for(AgentType::Gemini);
    let target = work(AgentType::Gemini);
    h.instance(&source, GEMINI_HOME, &h.dir("gemini-a"));
    h.instance(&target, GEMINI_HOME, &h.dir("gemini-b"));
    let conv = h.conversation(AgentType::Gemini, Some("s-1")).await;
    assert_eq!(
        h.move_to(conv, &target, MoveOpts::manual(false)).await,
        Err(MoveError::Refused {
            reason: RefuseReason::Other
        })
    );
    assert!(h.rows(conv).await.is_empty());
    assert!(h.runtime.calls().is_empty());

    // With no session yet there is nothing to leave behind.
    let empty = h.conversation(AgentType::Gemini, None).await;
    let done = h.move_to(empty, &target, MoveOpts::manual(false)).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::ResumeInGroup, false));

    // Nor does it go to a folder-mate that has the session open as its own.
    h.instance(&target, GEMINI_HOME, &h.dir("gemini-a"));
    let mut row = h.conv(empty).await.into_active_model();
    row.external_id = Set(Some("s-1".to_owned()));
    row.update(&h.db.conn).await.unwrap();
    assert_eq!(
        h.move_to(conv, &target, MoveOpts::manual(false)).await,
        Err(MoveError::Refused {
            reason: RefuseReason::Other
        })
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
        .move_to(conv, &work(AgentType::ClaudeCode), MoveOpts::manual(false))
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

    let done = h.move_to(conv, &target, MoveOpts::manual(false)).await.unwrap();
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
            segment: "s1".to_owned()
        },
    }));

    // The same move again is the same pending move.
    assert_eq!(
        h.move_to(conv, &target, MoveOpts::manual(false))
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

        let shown = move_facts_and_plan(&h.db.conn, &h.runtime, conv, &target)
            .await
            .unwrap();
        assert_eq!(
            shown.plan,
            MovePlan::FreshWithHandoff {
                why: HandoffReason::DestinationDiffers
            }
        );
        let done = h.move_to(conv, &target, MoveOpts::manual(false)).await.unwrap();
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
    h.move_to(conv, &work(AgentType::ClaudeCode), MoveOpts::manual(false))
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

    h.move_to(conv, &target, MoveOpts::manual(false)).await.unwrap();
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
    h.move_to(conv, &target, MoveOpts::manual(false)).await.unwrap();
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
    h.move_to(conv, &work(AgentType::ClaudeCode), MoveOpts::manual(false))
        .await
        .unwrap();

    let back = h
        .move_to(
            conv,
            &AgentInstanceId::default_for(AgentType::ClaudeCode),
            MoveOpts::manual(false),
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
    h.move_to(conv, &work(AgentType::ClaudeCode), MoveOpts::manual(false))
        .await
        .unwrap();
    let before = h.runtime.calls().len();

    // The waiting session is let go of, and then a card is in the way.
    h.runtime.set(|state| state.live.turn_requests = 1);
    let refused = fresh_under_current(&h.db.conn, &h.runtime, conv, MoveOpts::manual(true)).await;
    assert_eq!(
        refused,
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
    h.move_to(conv, &work(AgentType::ClaudeCode), MoveOpts::manual(false))
        .await
        .unwrap();
    assert!(waiting_handoff(&h.db.conn, conv).await.unwrap());
    let before = h.runtime.calls();

    drop_waiting_handoff(&h.db.conn, &h.runtime, conv).await.unwrap();
    assert!(!waiting_handoff(&h.db.conn, conv).await.unwrap());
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
        reason: MoveReason::UsageLimitAuto,
        actor: MoveActor::Unattended,
        expected_turn: None,
        stop_background: false,
        first_message: Some("continue".to_owned()),
        failure: Some(Failure {
            native_code: Some("usageLimitExceeded".to_owned()),
            ..Failure::new(FailureClass::UsageLimit, "limit")
        }),
    };
    let done = h.move_to(conv, &target, opts).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::FreshWithHandoff, false));
    let moves = h.rows(conv).await;
    assert_eq!(moves[0].status, MoveStatus::Committed);
    assert_eq!(moves[0].reason, "usage_limit_auto");
    assert_eq!(moves[0].actor, "unattended");
    assert_eq!(moves[0].failure_code.as_deref(), Some("usageLimitExceeded"));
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
            opts: &MoveOpts::manual(false),
            anchor_item: None,
        },
    )
    .await
    .unwrap()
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
    let mut planned = files::plan_files(&copies, mid_publish.id, &roots).unwrap();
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
    let torn = files::plan_files(&copies[1..2], mid_copy.id, &roots).unwrap();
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
    let mut planned = files::plan_files(&copies, row.id, &roots).unwrap();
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
        .move_to(second, &target, MoveOpts::manual(false))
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
        reason: MoveReason::UsageLimitManual,
        actor: MoveActor::Interactive,
        expected_turn: Some(turn("t1")),
        stop_background: false,
        first_message: None,
        failure: None,
    };
    assert_eq!(h.move_to(conv, &target, card).await, Err(MoveError::Stale));

    h.runtime.set(|state| {
        state.live.latest_turn = None;
        state.live.native_file = Some(NativeFileCheck::Changed);
    });
    assert_eq!(
        h.move_to(conv, &target, MoveOpts::manual(false)).await,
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
        h.move_to(conv, &target, MoveOpts::manual(false)).await,
        Err(MoveError::Ineligible {
            reason: Ineligible::TurnRunning
        })
    );
    h.runtime.set(|state| {
        state.live.running_turn = None;
        state.live.background_tasks = vec!["npm run dev".to_owned()];
    });
    assert_eq!(
        h.move_to(conv, &target, MoveOpts::manual(false)).await,
        Err(MoveError::Ineligible {
            reason: Ineligible::BackgroundWork {
                tasks: vec!["npm run dev".to_owned()]
            }
        })
    );
    h.runtime.set(|state| state.live.background_tasks.clear());

    let codex = work(AgentType::Codex);
    h.instance(&codex, CODEX_HOME, &h.dir("codex"));
    assert_eq!(
        h.move_to(conv, &codex, MoveOpts::manual(false)).await,
        Err(MoveError::Refused {
            reason: RefuseReason::DifferentKind
        })
    );
    h.runtime.set(|state| {
        state.views.get_mut(&target).unwrap().ready = false;
    });
    assert_eq!(
        h.move_to(conv, &target, MoveOpts::manual(false)).await,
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
        .move_to(conv, &work(AgentType::ClaudeCode), MoveOpts::manual(true))
        .await
        .unwrap();
    assert_eq!(done.stopped_tasks, vec!["npm run dev".to_owned()]);
    assert_eq!(h.runtime.calls()[0], FakeMoveCall::StopBackground(conv));
}

#[tokio::test]
async fn a_conversation_without_a_session_just_changes_instance() {
    let h = Harness::new().await;
    let (_, _, _) = h.claude().await;
    let conv = h.conversation(AgentType::ClaudeCode, None).await;
    let target = work(AgentType::ClaudeCode);
    let done = h.move_to(conv, &target, MoveOpts::manual(false)).await.unwrap();
    assert_eq!(done, outcome(MoveMethod::ResumeInGroup, false));
    assert_eq!(h.conv(conv).await.agent_instance, Some(target.to_string()));
    assert!(!h
        .runtime
        .calls()
        .iter()
        .any(|call| matches!(call, FakeMoveCall::ResumeUnder { .. })));
}

#[tokio::test]
async fn moving_by_hand_ends_staying_on_the_account() {
    let h = Harness::new().await;
    h.claude().await;
    let conv = h.conversation(AgentType::ClaudeCode, None).await;
    let default = AgentInstanceId::default_for(AgentType::ClaudeCode);
    set_stays_on_account(&h.db.conn, conv, true).await.unwrap();

    // Not a move of the person's: it goes on staying, on the new account.
    h.move_to(
        conv,
        &work(AgentType::ClaudeCode),
        MoveOpts::instance_removed(),
    )
    .await
    .unwrap();
    assert!(stays_on_account(&h.db.conn, conv).await.unwrap());

    h.move_to(conv, &default, MoveOpts::manual(false)).await.unwrap();
    assert!(!stays_on_account(&h.db.conn, conv).await.unwrap());
}

#[tokio::test]
async fn a_new_session_on_the_same_account_keeps_it_there() {
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    set_stays_on_account(&h.db.conn, conv, true).await.unwrap();
    fresh_under_current(&h.db.conn, &h.runtime, conv, MoveOpts::manual(true))
        .await
        .unwrap();
    assert!(matches!(h.send(conv, "hi").await, HandoffSend::Committed(_)));
    assert!(stays_on_account(&h.db.conn, conv).await.unwrap());
}

// ---------------------------------------------------------------------------
// Segments, history, the first turn, removal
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
    h.move_to(conv, &second, MoveOpts::manual(false)).await.unwrap();
    assert!(matches!(h.send(conv, "one").await, HandoffSend::Committed(_)));
    write(
        &claude_file(&b, "fresh-session"),
        &claude_line("fresh-session", "one"),
    );

    // 2. Transplant B → C.
    let done = h.move_to(conv, &third, MoveOpts::manual(false)).await.unwrap();
    assert_eq!(done.method, MoveMethod::Transplant);
    assert!(claude_file(&c, "fresh-session").exists());

    // 3. Fresh C → A: A holds something else under the id.
    write(&claude_file(&a, "fresh-session"), "someone else's\n");
    h.runtime
        .set(|state| state.new_session_id = "fresh-2".to_owned());
    h.move_to(conv, &home, MoveOpts::manual(false)).await.unwrap();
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
    h.move_to(conv, &target, MoveOpts::manual(false)).await.unwrap();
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
async fn a_history_failure_after_an_automatic_move_starts_fresh_a_manual_one_asks() {
    let h = Harness::new().await;
    let (conv, _, _) = h.claude().await;
    let target = work(AgentType::ClaudeCode);
    let incompatible = Failure {
        history_incompatible: true,
        ..Failure::new(FailureClass::Request, "invalid_encrypted_content")
    };
    let other = Failure::new(FailureClass::Auth, "signed out");

    let relay = MoveOpts {
        reason: MoveReason::UsageLimitAuto,
        actor: MoveActor::Unattended,
        expected_turn: None,
        stop_background: false,
        first_message: None,
        failure: None,
    };
    h.move_to(conv, &target, relay).await.unwrap();
    assert_eq!(
        first_turn_failed(&h.db.conn, &h.runtime, conv, &other)
            .await
            .unwrap(),
        FirstTurnVerdict::NotAHistoryFailure
    );
    assert_eq!(
        first_turn_failed(&h.db.conn, &h.runtime, conv, &incompatible)
            .await
            .unwrap(),
        FirstTurnVerdict::FreshOnNextSend
    );
    let moves = h.rows(conv).await;
    assert_eq!(moves.len(), 2);
    assert_eq!(moves[1].method, "fresh_with_handoff");
    assert_eq!(moves[1].status, MoveStatus::Pending);
    assert_eq!(moves[1].from_instance, target.to_string());
    assert_eq!(moves[1].to_instance, target.to_string());
    assert!(matches!(h.send(conv, "again").await, HandoffSend::Committed(_)));
    assert_eq!(
        h.conv(conv).await.external_id.as_deref(),
        Some("fresh-session")
    );

    // A manual move asks instead: another conversation, with its own
    // session in A.
    let a = h.root.path().join("claude-a");
    write(
        &claude_file(&a, OTHER_CLAUDE_ID),
        &claude_line(OTHER_CLAUDE_ID, "manual"),
    );
    let manual = h
        .conversation(AgentType::ClaudeCode, Some(OTHER_CLAUDE_ID))
        .await;
    // `work` now shares A's config dir: the move resumes in place.
    h.instance(&target, CLAUDE_CONFIG_DIR, &a);
    h.move_to(manual, &target, MoveOpts::manual(false))
        .await
        .unwrap();
    assert_eq!(
        first_turn_failed(&h.db.conn, &h.runtime, manual, &incompatible)
            .await
            .unwrap(),
        FirstTurnVerdict::AskUser {
            why: codeg_protocol::agent::HandoffReason::HistoryUnreadable
        }
    );
}

#[tokio::test]
async fn a_removed_instances_conversations_move_to_the_default() {
    let h = Harness::new().await;
    let a = h.dir("claude-a");
    let removed = work(AgentType::ClaudeCode);
    // Both share one config dir: the move resumes in place.
    h.instance(
        &AgentInstanceId::default_for(AgentType::ClaudeCode),
        CLAUDE_CONFIG_DIR,
        &a,
    );
    h.instance(&removed, CLAUDE_CONFIG_DIR, &a);
    write(&claude_file(&a, CLAUDE_ID), &claude_line(CLAUDE_ID, "hi"));
    let conv = h
        .conversation(AgentType::ClaudeCode, Some(CLAUDE_ID))
        .await;
    h.put_on(conv, &removed).await;
    let untouched = h.conversation(AgentType::ClaudeCode, None).await;

    assert_eq!(rebind_with(&h.db.conn, &h.runtime, &removed).await, 1);
    assert_eq!(h.conv(conv).await.agent_instance, None);
    let moves = h.rows(conv).await;
    assert_eq!(moves[0].reason, "instance_removed");
    assert_eq!(moves[0].actor, "unattended");
    assert_eq!(moves[0].status, MoveStatus::Committed);
    assert!(h.rows(untouched).await.is_empty());
}
