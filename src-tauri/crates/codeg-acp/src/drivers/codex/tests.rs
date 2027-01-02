//! Codex driver tests (task D2): a scripted app-server ([`super::testing`])
//! and the 0.179.0 recordings (`tests/recordings/codex/0.179.0`) replayed
//! over in-memory pipes. Nothing here starts a binary or reads a real home:
//! paths are fixture names, and the A29 comparison reads the recording's own
//! `transcript/sessions`.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codeg_history::acp::agent_mentions::tells_of_ended_commands;
use codeg_history::acp::types::PromptInputBlock;
use codeg_history::history_events::native_call_id;
use codeg_history::item_ids::codex::{history_id, HistoryRef};
use codeg_history::parsers::codex::CodexParser;
use codeg_history::parsers::AgentParser;
use codeg_protocol::agent::{
    AgentEvent, AgentInstanceId, AnswerOrigin, BackgroundTaskKind, CancelCause, ConfigOption,
    ContextUsage, CredentialBinding, DispatchOutcome, Failure, FailureClass, GoalAction,
    InitialOption, InitialOptionOutcome, IntentAction, Item, ItemBody, ItemId, ItemStatus,
    LimitScope, NoticeCode, OptionKind, OptionValue, QuestionReply, Request, RequestAnswer,
    ResolvedLaunch, SessionPatch, SetterOutcome, SteerOutcome, StopReason, ToolApproval, ToolCall,
    ToolCanonical, TurnId,
};
use codeg_protocol::cli_run::CLI_CALLER_ENV;
use codeg_protocol::models::agent::AgentType;
use serde_json::{json, Value};
use tokio::time::Instant;

use super::items::{ItemCx, Items};
use super::limits::OPENAI;
use super::options;
use super::pool::{CodexPool, PoolConfig};
use super::session::{mcp_name, split_launch};
use super::suggestions::SUGGESTIONS_VAR;
use super::testing::{FakeCodex, ScriptedSpawner};
use super::transport::TransportConfig;
use super::turn::IDLE_GRACE;
use super::types::ThreadItem;
use super::{
    lock, CodexFactory, LIST_BACKGROUND, LOOK_UP_AGAIN, QUERY_WAIT, STOP_WAIT, TERMINATE_BACKGROUND,
};
use crate::acp::session_state::Transcript;
use crate::driver::fake::{FakeHost, FakeHostLog, FakeTurnCall};
use crate::driver::shell::SessionTarget;
use crate::driver::{
    create_driver, AgentDriver, Dispatch, DriverError, Fence, McpServer, OneShot, OpenSession,
    ResumeSession, StopVerdict, TrustDecision, TurnEnd, TurnRef,
};
use crate::drivers::error_output;
use crate::drivers::safety_checks::SKIP_VAR;
use crate::drivers::unknown::testing::Heard;
use crate::drivers::CODEG_MCP_SERVER;
use crate::usage_limits::{self, evidence::codex_limit_hit};
use crate::web::event_bridge::EventEmitter;

const FENCE: Fence = Fence(1);
const THREAD: &str = "thread-1";
/// The thread the default script forks to.
const FORK: &str = "thread-fork";
const MODEL: &str = "gpt-fixture";
const SEGMENT: &str = "s0";

// ---------------------------------------------------------------------------
// The rig.
// ---------------------------------------------------------------------------

/// What a test answers itself; `false` leaves the frame to
/// [`default_answer`].
type Script = dyn Fn(&FakeCodex, &Value) -> bool + Send + Sync;

struct Rig {
    host: Arc<FakeHost>,
    driver: Arc<dyn AgentDriver>,
    fake: FakeCodex,
}

fn launch() -> ResolvedLaunch {
    ResolvedLaunch {
        instance: AgentInstanceId::default_for(AgentType::Codex),
        program: PathBuf::from("codex"),
        args: Vec::new(),
        env_set: BTreeMap::new(),
        env_remove: Vec::new(),
        home: BTreeMap::new(),
        credential_binding: CredentialBinding::new("codex:driver-tests"),
        provider_binding: None,
    }
}

fn open_session() -> OpenSession {
    OpenSession {
        // A name only: nothing reads it.
        cwd: PathBuf::from("codex-fixture-ws"),
        segment: SEGMENT.to_owned(),
        mcp_servers: Vec::new(),
        initial_options: Vec::new(),
        instructions: None,
        trust: TrustDecision::NotAsked,
        one_shot: None,
        suggest_prompts: false,
    }
}

fn turn_ref(turn_id: &str) -> TurnRef {
    TurnRef {
        turn_id: TurnId::new(turn_id),
        attempt: 1,
    }
}

fn dispatch(op_id: &str, turn_id: &str) -> Dispatch {
    Dispatch {
        op_id: op_id.to_owned(),
        turn: turn_ref(turn_id),
        input: vec![PromptInputBlock::Text {
            text: "Run the tests.".to_owned(),
        }],
    }
}

/// The native turn the default script gives the dispatch `op_id`.
fn native_of(op_id: &str) -> String {
    format!("native-{op_id}")
}

async fn rig(script: impl Fn(&FakeCodex, &Value) -> bool + Send + Sync + 'static) -> Rig {
    rig_with(TransportConfig::default(), launch(), Arc::new(script)).await
}

async fn rig_with(config: TransportConfig, launch: ResolvedLaunch, script: Arc<Script>) -> Rig {
    let spawner = ScriptedSpawner::with_config(config, move |fake: FakeCodex| {
        let mut frames = fake.frames();
        let script = script.clone();
        tokio::spawn(async move {
            while let Some(frame) = frames.recv().await {
                if fake.handshake(&frame) || script(&fake, &frame) {
                    continue;
                }
                default_answer(&fake, &frame);
            }
        });
    });
    start_rig(spawner, launch).await
}

async fn start_rig(spawner: Arc<ScriptedSpawner>, launch: ResolvedLaunch) -> Rig {
    let pool = CodexPool::with_spawner(PoolConfig::default(), spawner.clone());
    let factory = CodexFactory::new(pool);
    let host = FakeHost::new(FENCE);
    let driver = create_driver(&factory, FENCE, launch, host.context())
        .await
        .expect("the driver is created");
    let fake = spawner.spawned().pop().expect("an app-server was started");
    Rig { host, driver, fake }
}

/// A rig with a thread open (`initialize` + `new_session`) and its commands
/// told, which happens beside the open: what a test sees next is its own.
async fn session(script: impl Fn(&FakeCodex, &Value) -> bool + Send + Sync + 'static) -> Rig {
    opened(rig(script).await).await
}

/// How often Codeg wrote a request with `method`.
fn count(fake: &FakeCodex, method: &str) -> usize {
    fake.requests(method).len()
}

async fn opened(rig: Rig) -> Rig {
    opened_with(rig, open_session()).await
}

async fn opened_with(rig: Rig, open: OpenSession) -> Rig {
    rig.driver.initialize(FENCE).await.expect("initialize");
    rig.driver
        .new_session(FENCE, open)
        .await
        .expect("new_session");
    until(&rig.host, "the commands", |log| {
        patched(log, |patch| patch.commands.is_some())
    })
    .await;
    rig
}

/// A test that answers nothing itself.
fn plain(_: &FakeCodex, _: &Value) -> bool {
    false
}

/// What a plain app-server answers.
fn default_answer(fake: &FakeCodex, frame: &Value) {
    let (Some(method), Some(_)) = (frame["method"].as_str(), frame.get("id")) else {
        return;
    };
    let params = &frame["params"];
    let result = match method {
        "model/list" => json!({ "data": [], "nextCursor": null }),
        "collaborationMode/list" => json!({ "data": [] }),
        "configRequirements/read" => json!({ "requirements": null }),
        "thread/start" => json!({ "thread": { "id": THREAD }, "model": MODEL }),
        "thread/resume" => json!({ "thread": { "id": params["threadId"] }, "model": MODEL }),
        "thread/fork" => json!({ "thread": { "id": FORK }, "model": MODEL }),
        "thread/revert" => json!({ "thread": { "id": params["threadId"] } }),
        "thread/read" => json!({
            "thread": { "id": params["threadId"], "status": { "type": "idle" } },
            "readState": null,
        }),
        "thread/turns/list" | "thread/items/list" => json!({ "data": [], "nextCursor": null }),
        "thread/unsubscribe" => json!({ "status": "notLoaded" }),
        "turn/start" => {
            let op_id = params["clientUserMessageId"].as_str().unwrap_or("op");
            let native = native_of(op_id);
            fake.respond(frame, json!({ "turn": turn(&native, "inProgress") }));
            let thread = params["threadId"].as_str().unwrap_or(THREAD);
            started_on(fake, thread, &native, op_id);
            return;
        }
        "turn/steer" => json!({ "turnId": params["expectedTurnId"] }),
        TERMINATE_BACKGROUND => json!({ "terminated": false }),
        "thread/settings/update" | "thread/compact/start" | "turn/interrupt"
        | "thread/name/set" => json!({}),
        _ => {
            fake.respond_error(frame, -32601, "not in this script");
            return;
        }
    };
    fake.respond(frame, result);
}

/// `turn/started` and the prompt's echo.
fn started(fake: &FakeCodex, native: &str, op_id: &str) {
    started_on(fake, THREAD, native, op_id);
}

fn started_on(fake: &FakeCodex, thread: &str, native: &str, op_id: &str) {
    fake.notify(
        "turn/started",
        json!({ "threadId": thread, "turn": turn(native, "inProgress") }),
    );
    let echo = user_message(&format!("user-{native}"), Some(op_id));
    item_on(fake, thread, "item/started", native, echo.clone());
    item_on(fake, thread, "item/completed", native, echo);
}

fn turn(id: &str, status: &str) -> Value {
    json!({ "id": id, "items": [], "status": status })
}

fn user_message(id: &str, client_id: Option<&str>) -> Value {
    json!({
        "type": "userMessage",
        "id": id,
        "clientId": client_id,
        "content": [{ "type": "text", "text": "Run the tests.", "text_elements": [] }],
    })
}

fn agent_message(id: &str, text: &str) -> Value {
    json!({ "type": "agentMessage", "id": id, "text": text, "phase": null })
}

fn command(id: &str, status: &str) -> Value {
    json!({
        "type": "commandExecution",
        "id": id,
        "command": "cargo test",
        "cwd": "codex-fixture-ws",
        "processId": null,
        "source": null,
        "status": status,
        "commandActions": [],
        "aggregatedOutput": null,
        "exitCode": null,
        "durationMs": null,
    })
}

/// A command the model runs as the process `process`, as Codex 0.179.0
/// reports it.
fn model_command(id: &str, process: &str, status: &str, exit_code: Option<i64>) -> Value {
    let mut command = command(id, status);
    command["processId"] = json!(process);
    command["source"] = json!("unifiedExecStartup");
    command["exitCode"] = json!(exit_code);
    command
}

/// `clock.sleep`, `slept` milliseconds in once it ended.
fn sleep(id: &str, duration_ms: i64, slept: Option<i64>) -> Value {
    let started = 1_797_985_796_368_i64;
    json!({
        "type": "sleep",
        "id": id,
        "durationMs": duration_ms,
        "startedAtMs": started,
        "completedAtMs": slept.map(|slept| started + slept),
    })
}

/// Codex has the results of the commands of `native` that ran.
fn token_usage(fake: &FakeCodex, native: &str) {
    token_usage_on(fake, THREAD, native);
}

fn token_usage_on(fake: &FakeCodex, thread: &str, native: &str) {
    fake.notify(
        "thread/tokenUsage/updated",
        json!({
            "threadId": thread,
            "turnId": native,
            "tokenUsage": {
                "total": { "totalTokens": 9_000 },
                "last": { "totalTokens": 4_000 },
                "modelContextWindow": 200_000,
            },
        }),
    );
}

fn item(fake: &FakeCodex, method: &str, native: &str, item: Value) {
    item_on(fake, THREAD, method, native, item);
}

fn item_on(fake: &FakeCodex, thread: &str, method: &str, native: &str, item: Value) {
    fake.notify(
        method,
        json!({ "item": item, "threadId": thread, "turnId": native }),
    );
}

fn complete(fake: &FakeCodex, native: &str, status: &str) {
    complete_on(fake, THREAD, native, status);
}

fn complete_on(fake: &FakeCodex, thread: &str, native: &str, status: &str) {
    fake.notify(
        "turn/completed",
        json!({ "threadId": thread, "turn": turn(native, status) }),
    );
}

fn approval(fake: &FakeCodex, id: i64, native: &str, item_id: &str) {
    approval_on(fake, id, THREAD, native, item_id);
}

fn approval_on(fake: &FakeCodex, id: i64, thread: &str, native: &str, item_id: &str) {
    fake.request(
        id,
        "item/commandExecution/requestApproval",
        json!({
            "threadId": thread,
            "turnId": native,
            "itemId": item_id,
            "command": "cargo test",
            "cwd": "codex-fixture-ws",
        }),
    );
}

/// The live id of a non-message item.
fn item_id(native: &str, native_id: &str) -> ItemId {
    history_id(SEGMENT, THREAD, native, HistoryRef::Other { native_id })
}

// ---------------------------------------------------------------------------
// Waiting.
// ---------------------------------------------------------------------------

/// Let the driver catch up until `done` holds (virtual time: the clock is
/// paused).
async fn until(host: &FakeHost, what: &str, done: impl Fn(&FakeHostLog) -> bool) {
    for _ in 0..2_000 {
        if done(&host.log()) {
            return;
        }
        tokio::task::yield_now().await;
    }
    for _ in 0..100 {
        if done(&host.log()) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}: {:#?}", host.log());
}

/// The requests with `method` Codeg wrote, once there are `count`.
async fn sent(fake: &FakeCodex, method: &str, count: usize) -> Vec<Value> {
    for _ in 0..2_000 {
        let frames = fake.requests(method);
        if frames.len() >= count {
            return frames;
        }
        tokio::task::yield_now().await;
    }
    for _ in 0..100 {
        let frames = fake.requests(method);
        if frames.len() >= count {
            return frames;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("Codeg never sent {count} {method}: {:#?}", fake.seen());
}

/// The params of the first request with `method` Codeg wrote.
async fn params_of(fake: &FakeCodex, method: &str) -> Value {
    sent(fake, method, 1).await[0]["params"].clone()
}

/// Codeg's answer to the server request `id`, once written.
async fn reply_to(fake: &FakeCodex, id: i64) -> Value {
    let find = || {
        fake.seen()
            .into_iter()
            .find(|frame| frame["id"] == id && frame.get("method").is_none())
    };
    for _ in 0..2_000 {
        if let Some(reply) = find() {
            return reply;
        }
        tokio::task::yield_now().await;
    }
    for _ in 0..100 {
        if let Some(reply) = find() {
            return reply;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("Codeg never answered request {id}: {:#?}", fake.seen());
}

fn ends(log: &FakeHostLog) -> Vec<TurnEnd> {
    log.turns
        .iter()
        .filter_map(|call| match call {
            FakeTurnCall::TurnEnded(end) => Some(end.clone()),
            _ => None,
        })
        .collect()
}

fn closes(log: &FakeHostLog, id: &ItemId) -> Vec<ItemStatus> {
    log.events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ItemClose { item_id, status } if item_id == id => Some(*status),
            AgentEvent::ItemUpsert { item } if item.id == *id && !is_open(item.status) => {
                Some(item.status)
            }
            _ => None,
        })
        .collect()
}

/// The item `id` as last upserted.
fn upserted(log: &FakeHostLog, id: &ItemId) -> Option<Item> {
    log.events.iter().rev().find_map(|event| match event {
        AgentEvent::ItemUpsert { item } if item.id == *id => Some(item.clone()),
        _ => None,
    })
}

/// The tool call `id`, as last upserted.
fn tool_call(log: &FakeHostLog, id: &ItemId) -> ToolCall {
    match upserted(log, id).map(|item| item.body) {
        Some(ItemBody::ToolCall(call)) => *call,
        other => panic!("{id} is no tool call: {other:?}"),
    }
}

/// Wait for the item `id` to show.
async fn shown(host: &FakeHost, id: &ItemId) {
    until(host, "the item", |log| upserted(log, id).is_some()).await;
}

/// The processes Codeg asked Codex to end, in order.
fn terminated(fake: &FakeCodex) -> Vec<Value> {
    fake.requests(TERMINATE_BACKGROUND)
        .into_iter()
        .map(|frame| {
            assert_eq!(frame["params"]["threadId"], THREAD);
            frame["params"]["processId"].clone()
        })
        .collect()
}

fn patched(log: &FakeHostLog, test: impl Fn(&SessionPatch) -> bool) -> bool {
    log.events
        .iter()
        .any(|event| matches!(event, AgentEvent::SessionPatch { patch } if test(patch)))
}

fn retrying(patch: &SessionPatch) -> bool {
    matches!(patch.retry, Some(Some(_)))
}

fn retry_cleared(patch: &SessionPatch) -> bool {
    patch.retry == Some(None)
}

/// Whether the agent replied `reply`.
fn says(log: &FakeHostLog, reply: &str) -> bool {
    log.events.iter().any(|event| match event {
        AgentEvent::ItemUpsert { item } => {
            matches!(&item.body, ItemBody::AssistantText { text } if text == reply)
        }
        _ => false,
    })
}

fn is_open(status: ItemStatus) -> bool {
    matches!(status, ItemStatus::Pending | ItemStatus::InProgress)
}

fn index_of(fake: &FakeCodex, method: &str) -> usize {
    fake.seen()
        .iter()
        .position(|frame| frame["method"] == method)
        .unwrap_or_else(|| panic!("Codeg never sent {method}"))
}

/// Prompt `op-1` for `t1` and wait for its turn to run.
async fn running(rig: &Rig) -> String {
    let outcome = rig.driver.prompt(FENCE, dispatch("op-1", "t1")).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    native_of("op-1")
}

// ---------------------------------------------------------------------------
// The launch and the thread config.
// ---------------------------------------------------------------------------

#[test]
fn split_launch_moves_unlisted_config_pairs_to_the_thread() {
    let mut launch = launch();
    launch.args = [
        "-c",
        "cli_auth_credentials_store=\"file\"",
        "-c",
        "model_reasoning_summary=\"concise\"",
        "--config=features.\"web.search\"=true",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let split = split_launch(&launch);
    assert_eq!(
        split.launch.args,
        ["-c", "cli_auth_credentials_store=\"file\""]
    );
    assert_eq!(split.config["model_reasoning_summary"], json!("concise"));
    assert_eq!(split.config["features"]["web.search"], json!(true));
}

/// A launch that picks and defines the `codeg` provider on the process.
fn provider_launch() -> ResolvedLaunch {
    let mut launch = launch();
    launch.args = [
        "-c",
        "model_provider=\"codeg\"",
        "-c",
        "model_providers.codeg.name=\"codeg\"",
        "-c",
        "model_providers.codeg.base_url=\"https://gateway.example.com/v1\"",
        "-c",
        "model_providers.codeg.wire_api=\"responses\"",
        "-c",
        "model_providers.codeg.requires_openai_auth=true",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    launch
}

#[test]
fn split_launch_keeps_provider_definitions_on_both_sides() {
    let launch = provider_launch();
    let split = split_launch(&launch);
    // The process keeps every pair, the choice of provider included.
    assert_eq!(split.launch.args, launch.args);
    // Each thread defines the provider, and never picks one.
    assert_eq!(
        split.config["model_providers"]["codeg"],
        json!({
            "name": "codeg",
            "base_url": "https://gateway.example.com/v1",
            "wire_api": "responses",
            "requires_openai_auth": true,
        })
    );
    assert!(split.config.get("model_provider").is_none());
    // Debug shows the config's keys and how many arguments there are, never
    // a definition's values.
    assert_eq!(
        format!("{split:?}"),
        r#"SplitLaunch { args: 10, config: ["model_providers"] }"#
    );
}

#[tokio::test]
async fn an_invalid_whitelisted_pair_is_refused_naming_its_key() {
    let mut launch = launch();
    launch.args = ["-c", "model_providers.codeg={codeg_bogus=1}"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    // It stays on the process, where the pool refuses it.
    let split = split_launch(&launch);
    assert_eq!(split.launch.args, launch.args);
    let spawner = ScriptedSpawner::new(|_: FakeCodex| {});
    let pool = CodexPool::with_spawner(PoolConfig::default(), spawner.clone());
    let factory = CodexFactory::new(pool);
    let host = FakeHost::new(FENCE);
    match create_driver(&factory, FENCE, launch, host.context()).await {
        Err(DriverError::Failed(failure)) => {
            assert!(failure.message.contains("codeg_bogus"), "{failure:?}")
        }
        Err(other) => panic!("expected the pool's refusal, got {other}"),
        Ok(_) => panic!("a launch with an invalid `-c` pair was started"),
    }
    assert!(spawner.spawned().is_empty());
}

#[tokio::test(start_paused = true)]
async fn new_session_sends_the_folder_instructions_and_thread_config() {
    let mut launch = launch();
    launch.args = ["-c", "model_reasoning_summary=\"concise\""]
        .into_iter()
        .map(str::to_owned)
        .collect();
    launch
        .env_set
        .insert(CLI_CALLER_ENV.to_owned(), "conversation-7".to_owned());
    let rig = rig_with(TransportConfig::default(), launch, Arc::new(plain)).await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    let mut open = open_session();
    open.instructions = Some("Be brief.".to_owned());
    open.mcp_servers = ["codeg mcp", CODEG_MCP_SERVER]
        .map(|name| McpServer::Stdio {
            name: name.to_owned(),
            command: PathBuf::from("codeg-mcp"),
            args: Vec::new(),
            env: BTreeMap::new(),
        })
        .to_vec();
    let opened = rig.driver.new_session(FENCE, open).await.expect("opened");
    assert_eq!(opened.session_id, THREAD);

    let start = params_of(&rig.fake, "thread/start").await;
    assert_eq!(start["cwd"], "codex-fixture-ws");
    assert_eq!(start["developerInstructions"], "Be brief.");
    // D3 always sends the approval policy.
    assert!(start.get("approvalPolicy").is_some(), "{start}");
    assert!(start.get("modelProvider").is_none(), "{start}");
    // 0.179.0 doesn't take it (`trust::disable_implicit_trust`).
    assert!(start.get("disableImplicitProjectTrust").is_none(), "{start}");
    let config = &start["config"];
    assert_eq!(config["model_reasoning_summary"], "concise");
    assert_eq!(
        config["shell_environment_policy"]["set"][CLI_CALLER_ENV],
        "conversation-7"
    );
    let server = &config["mcp_servers"][mcp_name("codeg mcp")];
    assert_eq!(server["command"], "codeg-mcp");
    assert_eq!(server["env"][CLI_CALLER_ENV], "conversation-7");
    assert!(server.get("tools").is_none(), "{server}");
    assert!(server.get("tool_timeout_sec").is_none(), "{server}");
    // Codeg's own: what only reads, the question tool, and a word to an agent
    // that runs need no card. Its tools may wait for a person.
    assert_eq!(config["mcp_servers"][CODEG_MCP_SERVER]["tool_timeout_sec"], 86_400);
    let tools = &config["mcp_servers"][CODEG_MCP_SERVER]["tools"];
    assert_eq!(tools["ask_user_question"], json!({"approval_mode": "approve"}));
    assert_eq!(tools["session_list"], json!({"approval_mode": "approve"}));
    assert_eq!(tools["tell_agent"], json!({"approval_mode": "approve"}));
    assert!(tools.get("start_agent").is_none(), "{tools}");
    // The process never got the thread's pair.
    assert!(
        !rig.fake
            .spec()
            .args
            .iter()
            .any(|arg| arg.contains("model_reasoning_summary")),
        "{:?}",
        rig.fake.spec().args
    );
}

/// Without its login Codex would send the message with no login at all: it
/// isn't sent, nor is a command that starts a turn.
#[tokio::test(start_paused = true)]
async fn a_login_source_sends_nothing_until_it_is_signed_in() {
    let signed_in = Arc::new(AtomicBool::new(false));
    let script = {
        let signed_in = signed_in.clone();
        move |fake: &FakeCodex, frame: &Value| {
            let answer = match frame["method"].as_str() {
                Some("config/read") => json!({ "config": {}, "origins": {} }),
                Some("getAuthStatus") => {
                    let there = signed_in.load(Ordering::SeqCst);
                    json!({
                        "authMethod": there.then_some("chatgpt"),
                        "authToken": there.then_some("fixture"),
                        "requiresOpenaiAuth": true,
                    })
                }
                _ => return false,
            };
            fake.respond(frame, answer);
            true
        }
    };
    let mut login = launch();
    login.instance = "codex@work".parse().unwrap();
    let rig = opened(rig_with(TransportConfig::default(), login, Arc::new(script)).await).await;

    let mut review = dispatch("op-2", "t2");
    review.input = vec![PromptInputBlock::Text {
        text: "/review".to_owned(),
    }];
    for refused in [dispatch("op-1", "t1"), review] {
        match rig.driver.prompt(FENCE, refused).await {
            DispatchOutcome::Rejected { failure } => assert_eq!(failure.class, FailureClass::Auth),
            other => panic!("{other:?}"),
        }
    }
    assert!(rig.fake.requests("turn/start").is_empty());
    assert!(rig.fake.requests("review/start").is_empty());

    signed_in.store(true, Ordering::SeqCst);
    for op in ["op-3", "op-4"] {
        let outcome = rig.driver.prompt(FENCE, dispatch(op, op)).await;
        assert_eq!(outcome, DispatchOutcome::Accepted, "{op}");
        complete(&rig.fake, &native_of(op), "completed");
    }
    // Known by now: the last message asked no more.
    assert_eq!(rig.fake.requests("getAuthStatus").len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_one_shot_thread_is_ephemeral_and_has_no_mcp_server_or_environment() {
    let rig = rig(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "config/read" {
            return false;
        }
        let config = json!({
            "mcp_servers": {
                "docs": { "url": "https://example.invalid/mcp" },
                "local db": { "command": "db-mcp", "env": { "DB_KEY": "fixture" } },
            },
        });
        fake.respond(frame, json!({ "config": config, "origins": {} }));
        true
    })
    .await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    let open = OpenSession {
        one_shot: Some(OneShot {
            system_prompt: "You write text.".to_owned(),
            title: "Text".to_owned(),
        }),
        ..open_session()
    };
    rig.driver.new_session(FENCE, open).await.expect("opened");

    let start = params_of(&rig.fake, "thread/start").await;
    assert_eq!(start["ephemeral"], true);
    assert_eq!(start["environments"], json!([]));
    assert!(start.get("approvalPolicy").is_some(), "{start}");
    let config = &start["config"];
    // Each with the user's own transport, and nothing else of the entry.
    assert_eq!(
        config["mcp_servers"],
        json!({
            "docs": { "enabled": false, "url": "https://example.invalid/mcp" },
            "local db": { "enabled": false, "command": "db-mcp" },
        })
    );
    assert_eq!(config["features"], json!({ "plugins": false, "apps": false }));
    // The folder is named, so Codex saves no trust for it.
    assert!(config["projects"].is_object(), "{start}");
    assert!(rig.fake.requests("thread/name/set").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_conversations_thread_is_saved_and_keeps_its_servers() {
    let rig = session(plain).await;
    let start = params_of(&rig.fake, "thread/start").await;
    assert!(start.get("ephemeral").is_none(), "{start}");
    assert!(start.get("environments").is_none(), "{start}");
    assert!(start["config"].get("mcp_servers").is_none(), "{start}");
}

/// Codex starts a turn when a sub-agent ends after the conversation's own, if
/// the user didn't say otherwise.
#[tokio::test(start_paused = true)]
async fn an_ended_sub_agent_wakes_the_conversation() {
    let on = json!({ "wake_on_agent_messages": true });
    for (user, features, quiet) in [
        (json!({}), on.clone(), json!(true)),
        (
            json!({ "features": { "apps": false } }),
            on.clone(),
            json!(true),
        ),
        (
            json!({ "suppress_unstable_features_warning": false }),
            on,
            Value::Null,
        ),
        (
            json!({ "features": { "wake_on_agent_messages": false } }),
            Value::Null,
            Value::Null,
        ),
    ] {
        let config = user.clone();
        let rig = session(move |fake: &FakeCodex, frame: &Value| {
            if frame["method"] != "config/read" {
                return false;
            }
            fake.respond(frame, json!({ "config": config, "origins": {} }));
            true
        })
        .await;
        let start = params_of(&rig.fake, "thread/start").await;
        let config = &start["config"];
        assert_eq!(config["features"], features, "{user}");
        assert_eq!(config["suppress_unstable_features_warning"], quiet, "{user}");
    }
}

/// The end of a sub-agent woke Codex as the prompt was on its way: that turn
/// ends by itself, and the prompt's is the one Codex names for it. Also when
/// its end is the first Codeg can read of it.
#[tokio::test(start_paused = true)]
async fn a_turn_codex_woke_up_for_is_not_the_prompt_s() {
    for started in [true, false] {
        let rig = session(move |fake: &FakeCodex, frame: &Value| {
            if frame["method"] != "turn/start" {
                return false;
            }
            let woken = |status: &str| {
                let mut turn = turn("woken", status);
                turn["rootTurnId"] = json!("an-earlier-turn");
                json!({ "threadId": THREAD, "turn": turn })
            };
            if started {
                fake.notify("turn/started", woken("inProgress"));
            }
            fake.notify("turn/completed", woken("completed"));
            false
        })
        .await;
        let native = running(&rig).await;
        caught_up().await;
        let own = |log: &FakeHostLog| {
            let ends = ends(log).into_iter();
            ends.filter(|end| end.turn == turn_ref("t1")).count()
        };
        assert_eq!(own(&rig.host.log()), 0, "started: {started}");
        complete(&rig.fake, &native, "completed");
        until(&rig.host, "the prompt's end", |log| own(log) == 1).await;
    }
}

// ---------------------------------------------------------------------------
// Resume, fork, rewind, compact.
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn resume_sends_the_path_and_never_a_model_provider() {
    let rig = rig(plain).await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    let resume = ResumeSession {
        session_id: "thread-r".to_owned(),
        store: Some(PathBuf::from("rollouts/thread-r.jsonl")),
        open: open_session(),
    };
    let opened = rig
        .driver
        .resume_session(FENCE, resume)
        .await
        .expect("resumed");
    assert_eq!(opened.session_id, "thread-r");
    let resume = params_of(&rig.fake, "thread/resume").await;
    assert_eq!(resume["threadId"], "thread-r");
    assert_eq!(resume["path"], "rollouts/thread-r.jsonl");
    assert_eq!(resume["excludeTurns"], true);
    assert!(resume.get("modelProvider").is_none(), "{resume}");
    assert!(rig.fake.requests("thread/unsubscribe").is_empty());
}

/// What a copied fork goes on from is opened before it, by its id, and let go of
/// again; one that is put away, or open in a terminal, Codex knows already.
#[tokio::test(start_paused = true)]
async fn what_a_copied_thread_goes_on_from_is_opened_first() {
    let rig = rig(|fake: &FakeCodex, frame: &Value| {
        let why = match frame["params"]["threadId"].as_str() {
            Some("thread-away") => "session thread-away is archived",
            Some("thread-open") => "thread thread-open already has an active writer",
            _ => return false,
        };
        fake.respond_error(frame, -32600, why);
        true
    })
    .await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    let ancestors = ["thread-old", "thread-away", "thread-open", "thread-mid"];
    let open = open_session();
    let ids = ancestors.map(str::to_owned);
    let learned = rig.driver.learn_sessions(FENCE, &ids, &open).await;
    learned.expect("opened, or known");
    let resume = ResumeSession {
        session_id: "thread-r".to_owned(),
        store: None,
        open,
    };
    rig.driver.resume_session(FENCE, resume).await.expect("resumed");
    let of = |method: &str| -> Vec<Value> {
        let frames = rig.fake.requests(method);
        frames.iter().map(|frame| frame["params"]["threadId"].clone()).collect()
    };
    assert_eq!(of("thread/resume")[..4], ancestors);
    assert_eq!(of("thread/resume")[4], "thread-r");
    for frame in rig.fake.requests("thread/resume") {
        assert!(frame["params"].get("path").is_none(), "{frame}");
    }
    assert_eq!(of("thread/unsubscribe"), ["thread-old", "thread-mid"]);
    assert!(rig.fake.requests("thread/unarchive").is_empty());
}

/// A fork without its past isn't opened as if it had none.
#[tokio::test(start_paused = true)]
async fn a_past_codex_does_not_open_stops_the_copied_thread() {
    let rig = rig(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "thread/resume" {
            return false;
        }
        fake.respond_error(frame, -32600, "no rollout found for thread id thread-old");
        true
    })
    .await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    let ancestors = ["thread-old".to_owned()];
    let learned = rig.driver.learn_sessions(FENCE, &ancestors, &open_session()).await;
    assert!(matches!(learned, Err(DriverError::Failed(_))), "{learned:?}");
}

/// A copy may be taken for another thread: nothing is sent to that.
#[tokio::test(start_paused = true)]
async fn a_thread_that_opens_as_another_one_is_refused() {
    let rig = rig(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "thread/resume" {
            return false;
        }
        fake.respond(frame, json!({ "thread": { "id": "thread-x" }, "model": MODEL }));
        true
    })
    .await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    let resume = ResumeSession {
        session_id: "thread-r".to_owned(),
        store: None,
        open: open_session(),
    };
    let refused = rig.driver.resume_session(FENCE, resume).await;
    assert!(matches!(refused, Err(DriverError::Failed(_))), "{refused:?}");
    assert_eq!(rig.fake.requests("thread/unsubscribe").len(), 1);
}

/// A trusted project has settings of its own: what they say of approvals is
/// sent with the thread, and not what the user's say elsewhere.
#[tokio::test(start_paused = true)]
async fn a_projects_own_approval_policy_goes_with_its_threads() {
    for method in ["thread/start", "thread/resume"] {
        let rig = rig(|fake: &FakeCodex, frame: &Value| {
            if frame["method"] != "config/read" {
                return false;
            }
            let policy = match frame["params"]["cwd"].as_str() {
                Some("codex-fixture-ws") => "on-request",
                _ => "never",
            };
            let config = json!({ "approval_policy": policy });
            fake.respond(frame, json!({ "config": config, "origins": {} }));
            true
        })
        .await;
        rig.driver.initialize(FENCE).await.expect("initialize");
        let opened = if method == "thread/start" {
            rig.driver.new_session(FENCE, open_session()).await
        } else {
            let resume = ResumeSession {
                session_id: THREAD.to_owned(),
                store: None,
                open: open_session(),
            };
            rig.driver.resume_session(FENCE, resume).await
        };
        opened.expect("opened");
        let params = params_of(&rig.fake, method).await;
        assert_eq!(params["approvalPolicy"], "on-request", "{method}: {params}");
        assert!(params.get("sandbox").is_none(), "{method}: {params}");
    }
}

/// That the user wants to be asked nothing elsewhere isn't taken for the
/// project's word when that can't be read.
#[tokio::test(start_paused = true)]
async fn a_project_whose_settings_cant_be_read_asks_before_it_acts() {
    let rig = rig(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "config/read" {
            return false;
        }
        if frame["params"]["cwd"].is_null() {
            let config = json!({ "approval_policy": "never" });
            fake.respond(frame, json!({ "config": config, "origins": {} }));
        }
        true
    })
    .await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    rig.driver.new_session(FENCE, open_session()).await.expect("opened");
    let params = params_of(&rig.fake, "thread/start").await;
    assert_eq!(params["approvalPolicy"], "on-request", "{params}");
}

/// Codex takes any name for a model and fails at the turn. One that the user's
/// configuration names is there, listed or not.
#[tokio::test(start_paused = true)]
async fn a_conversation_isnt_opened_on_a_model_that_is_gone() {
    use InitialOptionOutcome::{Confirmed, NotExecuted};
    for (saved, outcome, sent) in [
        ("gpt-retired", NotExecuted, Value::Null),
        ("house-model", Confirmed, json!("house-model")),
        ("gpt-listed", Confirmed, json!("gpt-listed")),
    ] {
        let rig = rig(|fake: &FakeCodex, frame: &Value| {
            let answer = match frame["method"].as_str() {
                Some("config/read") => json!({
                    "config": { "model": "house-model" }, "origins": {},
                }),
                Some("model/list") => json!({
                    "data": [{
                        "id": "gpt-listed", "model": "gpt-listed", "displayName": "Listed",
                        "description": "", "hidden": false, "supportedReasoningEfforts": [],
                        "defaultReasoningEffort": null, "inputModalities": [], "isDefault": true,
                    }],
                    "nextCursor": null,
                }),
                _ => return false,
            };
            fake.respond(frame, answer);
            true
        })
        .await;
        rig.driver.initialize(FENCE).await.expect("initialize");
        let mut open = open_session();
        open.initial_options = vec![InitialOption {
            id: "model".to_owned(),
            value: OptionValue::String(saved.to_owned()),
        }];
        let resume = ResumeSession {
            session_id: "thread-r".to_owned(),
            store: None,
            open,
        };
        let opened = rig.driver.resume_session(FENCE, resume).await;
        let opened = opened.expect("resumed");
        assert_eq!(opened.initial_options[0].outcome, outcome, "{saved}");
        let params = params_of(&rig.fake, "thread/resume").await;
        assert_eq!(params["model"], sent, "{saved}");
    }
}

/// Codex goes on with a thread on the provider it was started with, and says so
/// only in its answer: nothing is sent on one that isn't the source's.
#[tokio::test(start_paused = true)]
async fn a_thread_on_another_provider_than_the_sources_is_refused() {
    for (instance, provider, opens) in [
        ("codex@relay", json!("codeg"), true),
        ("codex@relay", json!("openai"), false),
        ("codex@relay", Value::Null, false),
        // The agent's own settings run on whatever its config.toml says.
        ("codex", json!("openai"), true),
    ] {
        for resumes in [false, true] {
            let case = format!("{instance} on {provider}, resumed: {resumes}");
            let mut launch = provider_launch();
            launch.instance = instance.parse().unwrap();
            let answered = provider.clone();
            let script = move |fake: &FakeCodex, frame: &Value| {
                if !matches!(frame["method"].as_str(), Some("thread/start" | "thread/resume")) {
                    return false;
                }
                let answer = json!({
                    "thread": { "id": THREAD }, "model": MODEL, "modelProvider": answered,
                });
                fake.respond(frame, answer);
                true
            };
            let rig = rig_with(TransportConfig::default(), launch, Arc::new(script)).await;
            rig.driver.initialize(FENCE).await.expect("initialize");
            let opened = if resumes {
                let resume = ResumeSession {
                    session_id: THREAD.to_owned(),
                    store: None,
                    open: open_session(),
                };
                rig.driver.resume_session(FENCE, resume).await
            } else {
                rig.driver.new_session(FENCE, open_session()).await
            };
            let refused = match opened {
                Ok(_) => None,
                Err(DriverError::Failed(failure)) => failure.native_code,
                Err(other) => panic!("{case}: {other:?}"),
            };
            if opens {
                assert_eq!(refused, None, "{case}");
                continue;
            }
            let code = crate::acp::error::SOURCE_NOT_IN_EFFECT;
            assert_eq!(refused.as_deref(), Some(code), "{case}");
            match rig.driver.prompt(FENCE, dispatch("op-1", "t1")).await {
                DispatchOutcome::Rejected { .. } => {}
                other => panic!("{case}: {other:?}"),
            }
            assert!(rig.fake.requests("turn/start").is_empty(), "{case}");
            // Codex keeps a thread that is open from everyone else.
            rig.driver.close(FENCE).await.expect("closed");
            assert_eq!(rig.fake.requests("thread/unsubscribe").len(), 1, "{case}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn new_instructions_unload_the_thread_before_it_resumes() {
    let rig = rig(plain).await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    let mut open = open_session();
    open.instructions = Some("Follow the house rules.".to_owned());
    let resume = ResumeSession {
        session_id: "thread-r".to_owned(),
        store: None,
        open,
    };
    rig.driver
        .resume_session(FENCE, resume)
        .await
        .expect("resumed");
    assert!(index_of(&rig.fake, "thread/unsubscribe") < index_of(&rig.fake, "thread/resume"));
    let resume = params_of(&rig.fake, "thread/resume").await;
    assert_eq!(resume["developerInstructions"], "Follow the house rules.");
    assert!(resume.get("path").is_none(), "{resume}");
}

#[tokio::test(start_paused = true)]
async fn an_archived_thread_is_unarchived_and_resumed() {
    let refused = Arc::new(Mutex::new(false));
    let rig = rig({
        let refused = refused.clone();
        move |fake: &FakeCodex, frame: &Value| match frame["method"].as_str() {
            Some("thread/resume") if !std::mem::replace(&mut *lock(&refused), true) => {
                fake.respond_error(frame, -32600, "thread thread-r is archived");
                true
            }
            Some("thread/unarchive") => {
                fake.respond(frame, json!({ "thread": { "id": "thread-r" } }));
                true
            }
            _ => false,
        }
    })
    .await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    let resume = ResumeSession {
        session_id: "thread-r".to_owned(),
        store: None,
        open: open_session(),
    };
    rig.driver
        .resume_session(FENCE, resume)
        .await
        .expect("resumed after unarchiving");
    assert_eq!(sent(&rig.fake, "thread/resume", 2).await.len(), 2);
    assert_eq!(rig.fake.requests("thread/unarchive").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_thread_codex_never_saved_is_typed_and_leaves_room_for_a_new_one() {
    let rig = rig(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "thread/resume" {
            return false;
        }
        // The 0.179.0 wording (`shadow-x8-deleted`).
        fake.respond_error(frame, -32600, "no rollout found for thread id thread-r");
        true
    })
    .await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    let resume = ResumeSession {
        session_id: "thread-r".to_owned(),
        store: None,
        open: open_session(),
    };
    let error = rig
        .driver
        .resume_session(FENCE, resume)
        .await
        .expect_err("Codex has no such thread");
    let failure = match error {
        DriverError::Failed(failure) => failure,
        other => panic!("{other:?}"),
    };
    assert_eq!(failure.class, FailureClass::Request);
    assert_eq!(failure.native_code.as_deref(), Some(SessionTarget::NOT_FOUND));
    assert!(failure.message.contains("no rollout found"), "{failure:?}");

    // What the host does for a chat never prompted.
    let opened = rig
        .driver
        .new_session(FENCE, open_session())
        .await
        .expect("a new thread on the same driver");
    assert_eq!(opened.session_id, THREAD);
    let native = running(&rig).await;
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    assert_eq!(ends(&rig.host.log())[0].stop_reason, StopReason::EndTurn);
}

#[tokio::test(start_paused = true)]
async fn fork_sends_the_parent_model_and_turn() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    item(&rig.fake, "item/completed", &native, agent_message("msg-1", "Done."));
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;

    let reply = history_id(SEGMENT, THREAD, &native, HistoryRef::Message { ordinal: 1 });
    let forked = rig
        .driver
        .forking()
        .expect("forking")
        .fork(FENCE, Some(reply))
        .await
        .expect("forked");
    assert_eq!(forked.session_id, FORK);
    let fork = params_of(&rig.fake, "thread/fork").await;
    assert_eq!(fork["threadId"], THREAD);
    assert_eq!(fork["model"], MODEL);
    assert_eq!(fork["lastTurnId"], native.as_str());
    assert_eq!(fork["excludeTurns"], true);
    assert!(fork.get("modelProvider").is_none(), "{fork}");
    // The session is the fork now; it lets the parent go, and only that.
    let unsubscribed = sent(&rig.fake, "thread/unsubscribe", 1).await;
    assert_eq!(unsubscribed.len(), 1, "{unsubscribed:#?}");
    assert_eq!(unsubscribed[0]["params"]["threadId"], THREAD);
}

#[tokio::test(start_paused = true)]
async fn fork_sends_the_model_chosen_since_the_thread_opened() {
    let rig = session(plain).await;
    let model = OptionValue::String("gpt-6.3-mini".to_owned());
    let set = rig.driver.set_option(FENCE, "model", model).await;
    assert!(matches!(set, Ok(SetterOutcome::Accepted)), "{set:?}");
    // Every client sees it at once, not only the one it was picked in.
    let told = options_told(&rig.host.log());
    let model = told.into_iter().find(|option| option.id == "model");
    assert!(
        matches!(
            model.map(|option| option.kind),
            Some(OptionKind::Select { value: Some(value), .. }) if value == "gpt-6.3-mini"
        ),
        "the model picked is told"
    );
    let native = running(&rig).await;
    let turn = params_of(&rig.fake, "turn/start").await;
    assert_eq!(turn["model"], "gpt-6.3-mini");
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;

    let forking = rig.driver.forking().expect("forking");
    forking.fork(FENCE, None).await.expect("forked");
    let fork = params_of(&rig.fake, "thread/fork").await;
    // Not the model the thread opened with.
    assert_eq!(fork["model"], "gpt-6.3-mini", "{fork}");
}

/// The options as last told.
fn options_told(log: &FakeHostLog) -> Vec<ConfigOption> {
    let told = log.events.iter().rev().find_map(|event| match event {
        AgentEvent::SessionPatch { patch } => patch.options.clone(),
        _ => None,
    });
    told.unwrap_or_default()
}

#[tokio::test(start_paused = true)]
async fn a_mode_codex_refuses_is_neither_shown_nor_sent_with_the_next_prompt() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "thread/settings/update" {
            return false;
        }
        fake.respond_error(frame, -32600, "not allowed here");
        true
    })
    .await;
    let mode = OptionValue::String("full-access".to_owned());
    let set = rig.driver.set_option(FENCE, "mode", mode).await;
    assert!(matches!(set, Ok(SetterOutcome::Refused { .. })), "{set:?}");
    let told = options_told(&rig.host.log());
    let mode = told.into_iter().find(|option| option.id == "mode");
    let OptionKind::Select { value, .. } = mode.expect("the mode is told").kind else {
        panic!("a choice");
    };
    assert_ne!(value.as_deref(), Some("full-access"));
    let sent = |rig: &Rig| rig.fake.requests("thread/settings/update").len();
    assert_eq!(sent(&rig), 1);
    running(&rig).await;
    assert_eq!(sent(&rig), 1, "it isn't asked for again");
}

#[tokio::test(start_paused = true)]
async fn fork_sends_the_instructions_and_the_mode_chosen_since() {
    let rig = rig(plain).await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    let mut open = open_session();
    open.instructions = Some("Answer in French.".to_owned());
    rig.driver
        .new_session(FENCE, open)
        .await
        .expect("new_session");
    let mode = OptionValue::String("read-only".to_owned());
    rig.driver
        .set_option(FENCE, "mode", mode)
        .await
        .expect("set");

    let forking = rig.driver.forking().expect("forking");
    forking.fork(FENCE, None).await.expect("forked");
    let fork = params_of(&rig.fake, "thread/fork").await;
    assert_eq!(fork["developerInstructions"], "Answer in French.", "{fork}");
    assert_eq!(fork["sandbox"], "read-only", "{fork}");
}

#[tokio::test(start_paused = true)]
async fn a_prompt_after_a_fork_goes_to_the_fork() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    let forking = rig.driver.forking().expect("forking");
    forking.fork(FENCE, None).await.expect("forked");

    let outcome = rig.driver.prompt(FENCE, dispatch("op-2", "t2")).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    let prompts = sent(&rig.fake, "turn/start", 2).await;
    assert_eq!(prompts[1]["params"]["threadId"], FORK);
    // Its items are the fork's, and its turn ends as any other.
    let native = native_of("op-2");
    let ran = command("call-2", "completed");
    item_on(&rig.fake, FORK, "item/completed", &native, ran);
    let native_id = "call-2";
    let id = history_id(SEGMENT, FORK, &native, HistoryRef::Other { native_id });
    shown(&rig.host, &id).await;
    complete_on(&rig.fake, FORK, &native, "completed");
    until(&rig.host, "the fork's turn's end", |log| ends(log).len() == 2).await;
    let end = ends(&rig.host.log()).remove(1);
    assert_eq!(end.turn, turn_ref("t2"));
    assert_eq!(end.stop_reason, StopReason::EndTurn);
}

#[tokio::test(start_paused = true)]
async fn a_failed_fork_leaves_the_parent_live() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "thread/fork" {
            return false;
        }
        fake.respond_error(frame, -32600, "fork refused");
        true
    })
    .await;
    let forking = rig.driver.forking().expect("forking");
    let error = forking.fork(FENCE, None).await.expect_err("refused");
    assert!(error.to_string().contains("fork refused"), "{error}");
    assert!(rig.fake.requests("thread/unsubscribe").is_empty());

    let native = running(&rig).await;
    let prompt = params_of(&rig.fake, "turn/start").await;
    assert_eq!(prompt["threadId"], THREAD);
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    assert_eq!(ends(&rig.host.log())[0].stop_reason, StopReason::EndTurn);
}

#[tokio::test(start_paused = true)]
async fn late_frames_of_a_forks_parent_change_nothing() {
    let rig = session(plain).await;
    let forking = rig.driver.forking().expect("forking");
    forking.fork(FENCE, None).await.expect("forked");
    let outcome = rig.driver.prompt(FENCE, dispatch("op-2", "t2")).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
    let (events, turns) = {
        let log = rig.host.log();
        (log.events.len(), log.turns.len())
    };

    started(&rig.fake, "native-late", "op-late");
    let ran = command("call-late", "completed");
    item(&rig.fake, "item/completed", "native-late", ran);
    approval(&rig.fake, 7, "native-late", "call-late-2");
    complete(&rig.fake, "native-late", "completed");
    // Even one that names the fork's turn.
    complete(&rig.fake, &native_of("op-2"), "interrupted");
    rig.fake
        .notify("thread/closed", json!({ "threadId": THREAD }));
    // Its approval is declined, not shown.
    reply_to(&rig.fake, 7).await;
    assert_eq!(exited_within(&rig.driver).await, None);
    {
        let log = rig.host.log();
        assert_eq!(log.events.len(), events, "{:#?}", log.events);
        assert_eq!(log.turns.len(), turns, "{:#?}", log.turns);
        assert!(log.opened.is_empty(), "{:#?}", log.opened);
    }

    complete_on(&rig.fake, FORK, &native_of("op-2"), "completed");
    until(&rig.host, "the fork's turn's end", |log| !ends(log).is_empty()).await;
    let ends = ends(&rig.host.log());
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0].turn, turn_ref("t2"));
    assert_eq!(ends[0].stop_reason, StopReason::EndTurn);
}

#[tokio::test(start_paused = true)]
async fn a_running_turn_refuses_a_fork() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    let forking = rig.driver.forking().expect("forking");
    let error = forking.fork(FENCE, None).await.expect_err("refused");
    assert!(error.to_string().contains("a turn is running"), "{error}");
    assert!(rig.fake.requests("thread/fork").is_empty());
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    forking.fork(FENCE, None).await.expect("forked");
}

#[tokio::test(start_paused = true)]
async fn rewind_reverts_before_the_turn_and_truncates_at_its_prompt() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;

    let prompt = history_id(SEGMENT, THREAD, &native, HistoryRef::Message { ordinal: 0 });
    let rewinding = rig.driver.rewinding().expect("rewinding");
    match rewinding.rewind(FENCE, prompt.clone(), true).await {
        Err(DriverError::Unsupported { .. }) => {}
        other => panic!("rewinding files should be unsupported, got {other:?}"),
    }
    rewinding
        .rewind(FENCE, prompt.clone(), false)
        .await
        .expect("rewound");
    let revert = params_of(&rig.fake, "thread/revert").await;
    assert_eq!(revert["beforeTurnId"], native.as_str());
    until(&rig.host, "the truncation", |log| {
        log.events.iter().any(|event| {
            matches!(event, AgentEvent::ThreadTruncate { item_id } if *item_id == prompt)
        })
    })
    .await;
}

/// The items history has of the recorded fork's thread, inherited ones
/// first.
fn recorded_fork_history(thread: &str) -> Vec<Item> {
    CodexParser::with_base_dir(recording_dir("fork").join("transcript/sessions"))
        .read_events(thread, SEGMENT)
        .expect("the recorded rollout reads")
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::ItemUpsert { item } => Some(item),
            _ => None,
        })
        .collect()
}

const RECORDED_PARENT: &str = "01a29863-d733-7eb2-8df5-e2cb0054e462";
const RECORDED_FORK: &str = "01a29863-eb18-73d1-afae-1a1087c41339";

/// A fork's inherited turns have the same ids in Codex's list and in the
/// history of the fork's rollout.
#[test]
fn a_forks_turns_keep_their_ids() {
    let wire = std::fs::read_to_string(recording_dir("fork").join("wire.ndjson")).expect("wire");
    // The last list is the fork's, newest turn first.
    let listed = wire
        .lines()
        .rev()
        .map(|line| serde_json::from_str::<Value>(line).expect("a wire record"))
        .filter_map(|record| record["line"]["result"]["data"].as_array().cloned())
        .find(|data| data.iter().any(|turn| turn["items"].is_array()))
        .expect("the fork's turns were listed");
    let mut listed: Vec<String> = listed
        .iter()
        .map(|turn| turn["id"].as_str().expect("a turn id").to_owned())
        .collect();
    listed.reverse();
    assert_eq!(listed.len(), 2, "{listed:?}");

    let items = Items::new(SEGMENT);
    let mut read: Vec<String> = recorded_fork_history(RECORDED_FORK)
        .iter()
        .map(|item| {
            items
                .native_turn_of(RECORDED_FORK, &item.id)
                .expect("the fork's own id, inherited or not")
        })
        .collect();
    read.dedup();
    assert_eq!(read, listed);
}

#[tokio::test(start_paused = true)]
async fn items_only_history_has_can_be_rewound_and_forked_at_after_a_resume() {
    let rig = rig(plain).await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    let resume = ResumeSession {
        session_id: RECORDED_FORK.to_owned(),
        store: None,
        open: open_session(),
    };
    rig.driver
        .resume_session(FENCE, resume)
        .await
        .expect("resumed");
    let history = recorded_fork_history(RECORDED_FORK);
    let prompts: Vec<&Item> = history
        .iter()
        .filter(|item| matches!(item.body, ItemBody::UserMessage { .. }))
        .collect();
    assert_eq!(prompts.len(), 2, "{prompts:#?}");
    let reply = history
        .iter()
        .find(|item| matches!(item.body, ItemBody::AssistantText { .. }))
        .expect("the inherited reply");

    let rewinding = rig.driver.rewinding().expect("rewinding");
    let prompt = prompts[1].id.clone();
    rewinding
        .rewind(FENCE, prompt.clone(), false)
        .await
        .expect("rewound");
    let revert = params_of(&rig.fake, "thread/revert").await;
    assert_eq!(revert["threadId"], RECORDED_FORK);
    assert_eq!(revert["beforeTurnId"], "01a29863-eb35-7f63-ab25-98a314f07a1b");
    until(&rig.host, "the truncation", |log| {
        log.events.iter().any(|event| {
            matches!(event, AgentEvent::ThreadTruncate { item_id } if *item_id == prompt)
        })
    })
    .await;

    let forking = rig.driver.forking().expect("forking");
    let at = Some(reply.id.clone());
    forking.fork(FENCE, at).await.expect("forked");
    let fork = params_of(&rig.fake, "thread/fork").await;
    assert_eq!(fork["threadId"], RECORDED_FORK);
    assert_eq!(fork["lastTurnId"], "01a29863-d7bd-7160-a6ad-332defea178d");
    // The ids say it all: nothing was listed.
    assert!(rig.fake.requests("thread/turns/list").is_empty());
}

#[tokio::test(start_paused = true)]
async fn items_a_fork_inherited_can_be_rewound_and_forked_at() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "thread/fork" || frame["params"]["threadId"] != FORK {
            return false;
        }
        let thread = json!({ "id": "thread-fork-2" });
        fake.respond(frame, json!({ "thread": thread, "model": MODEL }));
        true
    })
    .await;
    let native = running(&rig).await;
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    let forking = rig.driver.forking().expect("forking");
    forking.fork(FENCE, None).await.expect("forked");

    // Under the fork's thread, as its history has them; the turn is the
    // parent's.
    let message = |thread, ordinal| {
        history_id(SEGMENT, thread, &native, HistoryRef::Message { ordinal })
    };
    let rewinding = rig.driver.rewinding().expect("rewinding");
    rewinding
        .rewind(FENCE, message(FORK, 0), false)
        .await
        .expect("rewound");
    let revert = params_of(&rig.fake, "thread/revert").await;
    assert_eq!(revert["threadId"], FORK);
    assert_eq!(revert["beforeTurnId"], native.as_str());

    let at = Some(message(FORK, 1));
    let forked = forking.fork(FENCE, at).await.expect("forked again");
    assert_eq!(forked.session_id, "thread-fork-2");
    let forks = sent(&rig.fake, "thread/fork", 2).await;
    assert_eq!(forks[1]["params"]["threadId"], FORK);
    assert_eq!(forks[1]["params"]["lastTurnId"], native.as_str());
}

#[tokio::test(start_paused = true)]
async fn an_item_of_another_thread_is_refused() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    let forking = rig.driver.forking().expect("forking");
    forking.fork(FENCE, None).await.expect("forked");
    let rewinding = rig.driver.rewinding().expect("rewinding");

    let first = HistoryRef::Message { ordinal: 0 };
    let refused = [
        // The parent's, which the driver sent before the fork.
        history_id(SEGMENT, THREAD, &native, first),
        history_id(SEGMENT, RECORDED_PARENT, &native, first),
        // Its native id quotes the fork's.
        history_id(
            SEGMENT,
            THREAD,
            &native,
            HistoryRef::Other {
                native_id: "s0:codex:thread-fork:turn:m:0",
            },
        ),
        // The fork's, in a turn an old rollout doesn't name.
        history_id(SEGMENT, FORK, "t3", first),
        ItemId::new("no-id-of-codex"),
    ];
    for id in refused {
        let forked = forking.fork(FENCE, Some(id.clone())).await;
        assert!(matches!(forked, Err(DriverError::Failed(_))), "{id}: {forked:?}");
        let rewound = rewinding.rewind(FENCE, id.clone(), false).await;
        assert!(matches!(rewound, Err(DriverError::Failed(_))), "{id}: {rewound:?}");
    }
    assert_eq!(rig.fake.requests("thread/fork").len(), 1);
    assert!(rig.fake.requests("thread/revert").is_empty());
}

/// A rewind to a turn only history has takes the turns the driver saw since
/// with it; one to a turn it saw, those from there on.
#[test]
fn a_turn_from_history_is_before_every_turn_seen() {
    let mut items = Items::new(SEGMENT);
    for turn in ["turn-2", "turn-3"] {
        items.turn_started(THREAD, turn);
    }
    assert_eq!(items.turns_from(THREAD, "turn-1"), ["turn-1", "turn-2", "turn-3"]);
    assert_eq!(items.turns_from(THREAD, "turn-3"), ["turn-3"]);
}

/// An agent message shows a cited file as a link and no heartbeat block, as
/// history does, and never the raw text of either while it streams.
#[test]
fn citations_and_heartbeats_never_show_raw() {
    let citation = r#":codex-file-citation{path="/docs/plan.md"}"#;
    let block = "<heartbeat><automation_id>daily</automation_id>\
        <decision>NOTIFY</decision></heartbeat>";
    let text = format!("See {citation} now.\n{block}");
    let want = "See [/docs/plan.md](/docs/plan.md) now.\n";
    let message = |id: &str, text: &str| -> ThreadItem {
        serde_json::from_value(agent_message(id, text)).expect("an agent message")
    };
    let mut items = Items::new(SEGMENT);
    items.set_cwd("/work");
    items.turn_started(THREAD, "turn-1");
    let cx = ItemCx::new(THREAD, "turn-1", None);

    let mut events = items.observe(&cx, &message("msg-1", ""), false, None);
    for (at, char) in text.char_indices() {
        let delta = &text[at..at + char.len_utf8()];
        events.extend(items.text_delta(&cx, "agentMessage", "msg-1", delta));
    }
    let mut shown = String::new();
    for event in &events {
        match event {
            AgentEvent::ItemAppendText { from, text, .. } => {
                assert_eq!(*from, shown.len() as u64);
                shown.push_str(text);
            }
            AgentEvent::ItemUpsert { .. } => {}
            other => panic!("{other:?}"),
        }
        assert!(want.starts_with(&shown), "{shown:?}");
    }
    assert_eq!(shown, want);

    let body_of = |events: Vec<AgentEvent>| match events.as_slice() {
        [AgentEvent::ItemUpsert { item }] => item.body.clone(),
        other => panic!("{other:?}"),
    };
    let done = items.observe(&cx, &message("msg-1", &text), true, None);
    let text_of = |text: &str| ItemBody::AssistantText {
        text: text.to_owned(),
    };
    assert_eq!(body_of(done), text_of(want));

    // Rejoined in the middle of a citation: its start is held back too.
    let (head, tail) = text.split_at(20);
    let joined = items.observe(&cx, &message("msg-2", head), false, None);
    assert_eq!(body_of(joined), text_of("See "));
    let rest = items.text_delta(&cx, "agentMessage", "msg-2", tail);
    assert!(
        matches!(rest.as_slice(), [AgentEvent::ItemAppendText { from: 4, text, .. }]
            if *text == want[4..]),
        "{rest:?}"
    );

    // Nothing but a heartbeat is no message.
    items.observe(&cx, &message("msg-3", ""), false, None);
    assert!(items.text_delta(&cx, "agentMessage", "msg-3", block).is_empty());
    let closed = items.observe(&cx, &message("msg-3", block), true, None);
    assert!(
        matches!(closed.as_slice(), [AgentEvent::ItemClose { status, .. }]
            if *status == ItemStatus::Retracted),
        "{closed:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn compact_updates_the_settings_before_it_compacts() {
    let rig = session(plain).await;
    rig.driver
        .compacting()
        .expect("compacting")
        .compact(FENCE)
        .await
        .expect("compacted");
    let update = params_of(&rig.fake, "thread/settings/update").await;
    assert_eq!(update["threadId"], THREAD);
    let compact = params_of(&rig.fake, "thread/compact/start").await;
    assert_eq!(compact["threadId"], THREAD);
    let update = index_of(&rig.fake, "thread/settings/update");
    assert!(update < index_of(&rig.fake, "thread/compact/start"));
}

// ---------------------------------------------------------------------------
// Slash commands, hooks and plans (task G1).
// ---------------------------------------------------------------------------

/// The dispatch `op_id` for `turn_id`, saying `text`.
fn says_to(op_id: &str, turn_id: &str, text: &str) -> Dispatch {
    Dispatch {
        input: vec![PromptInputBlock::Text {
            text: text.to_owned(),
        }],
        ..dispatch(op_id, turn_id)
    }
}

/// The command names each `session.patch.commands` told, in order.
fn menus(log: &FakeHostLog) -> Vec<Vec<String>> {
    log.events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::SessionPatch { patch } => patch.commands.as_ref(),
            _ => None,
        })
        .map(|commands| commands.iter().map(|command| command.name.clone()).collect())
        .collect()
}

/// The notices shown: text and detail.
fn notices(log: &FakeHostLog) -> Vec<(String, Option<String>)> {
    log.events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ItemUpsert { item } => match &item.body {
                ItemBody::Notice { text, detail, .. } => Some((text.clone(), detail.clone())),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn the_menu_lists_the_commands_and_the_folders_skills() {
    let listed = Arc::new(Mutex::new(vec!["review-pr"]));
    let skills = listed.clone();
    let rig = session(move |fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "skills/list" {
            return false;
        }
        assert_eq!(frame["params"]["cwds"], json!(["codex-fixture-ws"]));
        let skills: Vec<Value> = lock(&skills)
            .iter()
            .map(|name| json!({ "name": name, "description": "Does it", "enabled": true }))
            .collect();
        fake.respond(
            frame,
            json!({ "data": [{ "cwd": "codex-fixture-ws", "skills": skills, "errors": [] }] }),
        );
        true
    })
    .await;
    until(&rig.host, "the menu", |log| menus(log).len() == 2).await;
    let told = menus(&rig.host.log());
    assert!(told[0].contains(&"status".to_owned()));
    assert!(!told[0].contains(&"$review-pr".to_owned()));
    assert_eq!(told[1].last().map(String::as_str), Some("$review-pr"));

    lock(&listed).push("deploy");
    rig.fake.notify("skills/changed", json!({}));
    until(&rig.host, "the new skill", |log| menus(log).len() == 3).await;
    let told = menus(&rig.host.log());
    assert_eq!(told[2].last().map(String::as_str), Some("$deploy"));
}

#[tokio::test(start_paused = true)]
async fn a_command_is_answered_without_the_model() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "mcpServerStatus/list" {
            return false;
        }
        fake.respond(frame, json!({ "data": [], "nextCursor": null }));
        true
    })
    .await;
    let outcome = rig
        .driver
        .prompt(FENCE, says_to("op-1", "t1", "/mcp"))
        .await;
    assert_eq!(outcome, DispatchOutcome::Handled);
    let log = rig.host.log();
    assert!(says(&log, "No MCP servers are configured."));
    // The turn's end is the controller's.
    assert!(ends(&log).is_empty());

    let outcome = rig
        .driver
        .prompt(FENCE, says_to("op-2", "t2", "/rename Better name"))
        .await;
    assert_eq!(outcome, DispatchOutcome::Handled);
    let renamed = params_of(&rig.fake, "thread/name/set").await;
    assert_eq!(renamed["name"], "Better name");

    let outcome = rig
        .driver
        .prompt(FENCE, says_to("op-3", "t3", "/status"))
        .await;
    assert_eq!(outcome, DispatchOutcome::Handled);
    let status = rig.host.log().events.iter().any(|event| match event {
        AgentEvent::ItemUpsert { item } => {
            matches!(&item.body, ItemBody::AssistantText { text } if text.contains(MODEL))
        }
        _ => false,
    });
    assert!(status);

    // One the app-server refuses fails its turn, and never becomes a prompt.
    let outcome = rig
        .driver
        .prompt(FENCE, says_to("op-4", "t4", "/skills"))
        .await;
    assert!(matches!(outcome, DispatchOutcome::Rejected { .. }), "{outcome:?}");
    assert!(rig.fake.requests("turn/start").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_typed_compact_is_the_dispatchs_turn() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "thread/compact/start" {
            return false;
        }
        fake.respond(frame, json!({}));
        fake.notify(
            "turn/started",
            json!({ "threadId": THREAD, "turn": turn("native-compact", "inProgress") }),
        );
        true
    })
    .await;
    let outcome = rig
        .driver
        .prompt(FENCE, says_to("op-1", "t1", "/compact"))
        .await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    complete(&rig.fake, "native-compact", "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    assert_eq!(ends(&rig.host.log())[0].turn, turn_ref("t1"));
    assert!(rig.fake.requests("turn/start").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_goal_that_starts_no_turn_is_done_at_once() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "thread/goal/set" {
            return false;
        }
        let goal = json!({ "threadId": THREAD, "objective": "Ship it", "status": "active" });
        fake.respond(frame, json!({ "goal": goal }));
        true
    })
    .await;
    let outcome = rig
        .driver
        .prompt(FENCE, says_to("op-1", "t1", "/goal Ship it"))
        .await;
    assert_eq!(outcome, DispatchOutcome::Handled);
    let goal = params_of(&rig.fake, "thread/goal/set").await;
    assert_eq!(goal["objective"], "Ship it");
    assert_eq!(goal["status"], "active");
}

/// Codex says no `turn/completed` for a review that failed before it began.
#[tokio::test(start_paused = true)]
async fn a_review_that_never_begins_ends_its_turn() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "review/start" {
            return false;
        }
        fake.respond(
            frame,
            json!({ "turn": turn("native-review", "inProgress"), "reviewThreadId": THREAD }),
        );
        fake.notify(
            "error",
            json!({
                "threadId": THREAD, "turnId": "native-review", "willRetry": false,
                "error": { "message": "no such branch", "codexErrorInfo": null },
            }),
        );
        true
    })
    .await;
    let outcome = rig
        .driver
        .prompt(FENCE, says_to("op-1", "t1", "/review-branch gone"))
        .await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    let review = params_of(&rig.fake, "review/start").await;
    assert_eq!(review["target"], json!({ "type": "baseBranch", "branch": "gone" }));
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    let end = ends(&rig.host.log())[0].clone();
    assert_eq!(end.turn, turn_ref("t1"));
    assert_eq!(end.stop_reason, StopReason::Error);
    assert!(end.failure.is_some_and(|failure| failure.message.contains("no such branch")));
}

#[tokio::test(start_paused = true)]
async fn a_command_typed_while_a_turn_runs_waits_for_its_own() {
    let rig = session(plain).await;
    running(&rig).await;
    let outcome = rig
        .driver
        .steering()
        .expect("steering")
        .steer(FENCE, says_to("op-2", "t1", "/status"))
        .await
        .expect("answered");
    assert_eq!(outcome, SteerOutcome::PromptRequired);
    assert!(rig.fake.requests("turn/steer").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_hook_that_blocks_a_prompt_says_why() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    for status in ["completed", "blocked"] {
        rig.fake.notify(
            "hook/completed",
            json!({
                "threadId": THREAD, "turnId": native,
                "run": {
                    "id": status, "eventName": "userPromptSubmit", "status": status,
                    "entries": [{ "kind": "feedback", "text": "No secrets, please." }],
                },
            }),
        );
    }
    until(&rig.host, "the notice", |log| !notices(log).is_empty()).await;
    assert_eq!(
        notices(&rig.host.log()),
        [(
            "UserPromptSubmit hook blocked the prompt".to_owned(),
            Some("No secrets, please.".to_owned())
        )]
    );
}

/// Run a turn in plan mode that proposes a plan; its review.
async fn planned(rig: &Rig) -> Request {
    rig.driver
        .set_option(
            FENCE,
            "collaboration_mode",
            OptionValue::String("plan".to_owned()),
        )
        .await
        .expect("set");
    let native = running(rig).await;
    let plan = json!({ "type": "plan", "id": "plan-1", "text": "# Plan" });
    item(&rig.fake, "item/completed", &native, plan);
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the review", |log| !log.opened.is_empty()).await;
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    rig.host.log().opened[0].clone()
}

#[tokio::test(start_paused = true)]
async fn an_approved_plan_is_carried_out_outside_plan_mode() {
    let rig = session(plain).await;
    let review = planned(&rig).await;
    assert!(review.outlives_turn);
    let approve = RequestAnswer::Option {
        option_id: "implement_plan".to_owned(),
        feedback: None,
    };
    rig.driver
        .respond(FENCE, &review.request_id, approve)
        .await
        .expect("answered");
    let turns = sent(&rig.fake, "turn/start", 2).await;
    assert_eq!(turns[0]["params"]["collaborationMode"]["mode"], "plan");
    let carried_out = &turns[1]["params"];
    assert_eq!(carried_out["collaborationMode"]["mode"], "default");
    assert_eq!(carried_out["input"][0]["text"], "Implement the approved plan.");
}

#[tokio::test(start_paused = true)]
async fn the_next_prompt_takes_the_plan_review_away() {
    let rig = session(plain).await;
    let review = planned(&rig).await;
    rig.driver.prompt(FENCE, dispatch("op-2", "t2")).await;
    let withdrawn = (review.request_id, CancelCause::AgentWithdrew);
    assert_eq!(rig.host.log().withdrawn, [withdrawn]);
}

/// Ask an async question in the running turn `op-1` started.
async fn ask_async_question(rig: &Rig) -> Request {
    let native = running(rig).await;
    let question = json!({
        "type": "agentMessage", "id": "msg-1", "text": "", "phase": null, "delivery": "async",
        "questions": [{ "title": "Deploy now?", "options": ["Yes", "No"] }],
    });
    item(&rig.fake, "item/completed", &native, question);
    until(&rig.host, "the question", |log| !log.opened.is_empty()).await;
    rig.host.log().opened[0].clone()
}

async fn answer_async_question(rig: &Rig) {
    let request_id = ask_async_question(rig).await.request_id;
    let yes = RequestAnswer::Answers {
        answers: vec![QuestionReply {
            question_id: "q0".to_owned(),
            labels: vec!["Yes".to_owned()],
        }],
    };
    rig.driver
        .respond(FENCE, &request_id, yes)
        .await
        .expect("answered");
}

#[tokio::test(start_paused = true)]
async fn reverting_an_async_question_withdraws_its_open_form() {
    let rig = session(plain).await;
    let question = ask_async_question(&rig).await;
    let native = native_of("op-1");
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    assert!(rig.host.log().withdrawn.is_empty());
    let prompt = history_id(SEGMENT, THREAD, &native, HistoryRef::Message { ordinal: 0 });
    rig.driver
        .rewinding()
        .unwrap()
        .rewind(FENCE, prompt, false)
        .await
        .unwrap();
    assert_eq!(
        rig.host.log().withdrawn,
        [(question.request_id, CancelCause::AgentWithdrew)]
    );
}

/// Echo exactly what the form sent. A native answer has no client id and
/// must not take the next ordinary steer's place in the dispatch queue.
#[tokio::test(start_paused = true)]
async fn an_async_answer_updates_its_card_without_becoming_a_steer() {
    let rig = session(plain).await;
    answer_async_question(&rig).await;
    let native = native_of("op-1");
    let message = |ordinal| history_id(SEGMENT, THREAD, &native, HistoryRef::Message { ordinal });
    let answer = params_of(&rig.fake, "turn/steer").await;
    assert_eq!(answer["expectedTurnId"], native);
    let echoed = json!({"type": "userMessage", "id": "answer", "content": answer["input"]});
    let steering = rig.driver.steering().expect("steering");
    let sent = steering.steer(FENCE, dispatch("next", "t1")).await.unwrap();
    assert_eq!(sent, SteerOutcome::Injected);
    item(&rig.fake, "item/started", &native, echoed.clone());
    item(&rig.fake, "item/completed", &native, echoed);
    item(
        &rig.fake,
        "item/completed",
        &native,
        agent_message("continue", "Done."),
    );
    shown(&rig.host, &message(3)).await;
    {
        let log = rig.host.log();
        assert!(
            upserted(&log, &message(2)).is_none(),
            "the reply is not a bubble"
        );
        assert!(!log
            .turns
            .iter()
            .any(|t| matches!(t, FakeTurnCall::SteerConsumed(_))));
        let card = tool_call(&log, &message(1));
        assert_eq!(card.canonical, ToolCanonical::Question);
        assert_eq!(card.name, "request_user_input");
        assert_eq!(card.input.unwrap()["questions"][0]["id"], "question_0");
        let output: Value = serde_json::from_str(&card.output.unwrap()).unwrap();
        assert_eq!(
            output,
            json!({"answers": {"question_0": {"answers": ["Yes"]}}})
        );
        assert_eq!(log.opened.len(), 1);
        assert_eq!(log.opened[0].item_id.as_ref(), Some(&message(1)));
    }
    item(
        &rig.fake,
        "item/completed",
        &native,
        user_message("follow-up", None),
    );
    shown(&rig.host, &message(4)).await;
    assert!(
        matches!(upserted(&rig.host.log(), &message(4)).unwrap().body,
        ItemBody::UserMessage { op_id: Some(id), .. } if id == "next")
    );
}

/// The turn can settle just as the user answers: Codex takes no steer then.
#[tokio::test(start_paused = true)]
async fn an_answer_the_ended_turn_refuses_starts_a_turn() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "turn/steer" {
            return false;
        }
        fake.respond_error(frame, -32600, "no active turn to steer");
        true
    })
    .await;
    answer_async_question(&rig).await;
    let turns = sent(&rig.fake, "turn/start", 2).await;
    let text = turns[1]["params"]["input"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(text.contains(r#""answer":"Yes""#), "{text}");
    assert_eq!(rig.fake.requests("turn/steer").len(), 1);
    assert!(notices(&rig.host.log()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_answer_codex_never_takes_is_said() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        // The prompt's own `turn/start` names its message; an answer's doesn't.
        let answer = frame["method"] == "turn/steer"
            || (frame["method"] == "turn/start"
                && frame["params"]["clientUserMessageId"].is_null());
        if answer {
            fake.respond_error(frame, -32600, "thread is archived");
        }
        answer
    })
    .await;
    answer_async_question(&rig).await;
    until(&rig.host, "the notice", |log| !notices(log).is_empty()).await;
    let (text, detail) = notices(&rig.host.log()).remove(0);
    assert_eq!(text, "Codex did not take your answer");
    assert!(
        detail.is_some_and(|detail| detail.contains("thread is archived")),
        "the reason is told"
    );
}

/// The item history has for it, which draws the divider.
#[tokio::test(start_paused = true)]
async fn a_compaction_is_the_item_history_has() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    let compaction = json!({ "type": "contextCompaction", "id": "compact-1" });
    item(&rig.fake, "item/started", &native, compaction.clone());
    item(&rig.fake, "item/completed", &native, compaction);
    let id = item_id(&native, "compact-1");
    until(&rig.host, "the compaction", |log| {
        upserted(log, &id).is_some_and(|item| item.status == ItemStatus::Completed)
    })
    .await;
    let item = upserted(&rig.host.log(), &id).expect("the compaction");
    assert_eq!(
        item.body,
        ItemBody::Unmodelled {
            frame: "context_compaction".to_owned(),
            payload: Some(json!({ "meta": { "contextCompaction": { "version": 1 } } })),
            truncated: false,
        }
    );
}

/// What Codeg records about a call (an approval, a delegated child) is
/// joined on it, live and after a reload.
#[tokio::test(start_paused = true)]
async fn a_tool_call_carries_its_native_id_beside_its_own_extra() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    let patch = json!([{ "path": "a.rs", "kind": { "type": "add" }, "diff": "+a" }]);
    rig.fake.notify(
        "item/fileChange/patchUpdated",
        json!({ "threadId": THREAD, "turnId": native, "itemId": "patch-1", "changes": patch }),
    );
    let command = model_command("call-1", "12", "completed", Some(0));
    item(&rig.fake, "item/completed", &native, command);
    let mcp = json!({
        "type": "mcpToolCall",
        "id": "call-2",
        "server": "codeg-mcp",
        "tool": "start_agent",
        "status": "completed",
        "arguments": {},
        "result": {
            "content": [
                { "type": "text", "text": "a" },
                { "type": "image", "data": "REVG", "mimeType": "image/png" },
                { "type": "text", "text": "b" },
            ],
            "structuredContent": { "task": 7 },
        },
    });
    item(&rig.fake, "item/completed", &native, mcp);
    let last = item_id(&native, "call-2");
    shown(&rig.host, &last).await;
    let log = rig.host.log();
    for native_id in ["patch-1", "call-1", "call-2"] {
        let call = tool_call(&log, &item_id(&native, native_id));
        assert_eq!(native_call_id(&call), Some(native_id));
    }
    // Its texts joined as they are, its images: as history reads them.
    let mcp = tool_call(&log, &last);
    assert_eq!(mcp.output.as_deref(), Some("ab"));
    assert_eq!(mcp.images.len(), 1);
    assert_eq!(mcp.images[0].data.as_deref(), Some("REVG"));
    let extra = mcp.extra.expect("its extra");
    assert_eq!(extra["structuredContent"], json!({ "task": 7 }));
}

// ---------------------------------------------------------------------------
// Dispatch.
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn the_prompt_carries_its_op_id_and_its_echo_accepts_it() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    let start = params_of(&rig.fake, "turn/start").await;
    assert_eq!(start["threadId"], THREAD);
    assert_eq!(start["clientUserMessageId"], "op-1");
    assert_eq!(start["input"][0]["text"], "Run the tests.");
    // The echo is the prompt, under its op id.
    let prompt = history_id(SEGMENT, THREAD, &native, HistoryRef::Message { ordinal: 0 });
    let log = rig.host.log();
    let echo = log
        .events
        .iter()
        .find_map(|event| match event {
            AgentEvent::ItemUpsert { item } if item.id == prompt => Some(item.clone()),
            _ => None,
        })
        .expect("the prompt's echo");
    assert_eq!(echo.turn_id, Some(TurnId::new("t1")));
    match echo.body {
        ItemBody::UserMessage { op_id, .. } => assert_eq!(op_id.as_deref(), Some("op-1")),
        other => panic!("expected a user message, got {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn a_late_echo_upgrades_an_admitted_dispatch() {
    let held = Arc::new(Mutex::new(None::<String>));
    let rig = session({
        let held = held.clone();
        move |fake: &FakeCodex, frame: &Value| {
            if frame["method"] != "turn/start" {
                return false;
            }
            let op_id = frame["params"]["clientUserMessageId"].as_str().unwrap_or("op");
            let native = native_of(op_id);
            fake.respond(frame, json!({ "turn": turn(&native, "inProgress") }));
            *lock(&held) = Some(op_id.to_owned());
            true
        }
    })
    .await;
    let outcome = rig.driver.prompt(FENCE, dispatch("op-1", "t1")).await;
    assert_eq!(outcome, DispatchOutcome::Admitted);
    let op_id = lock(&held).clone().expect("turn/start");
    started(&rig.fake, &native_of(&op_id), &op_id);
    until(&rig.host, "the upgrade", |log| {
        log.turns.iter().any(|call| {
            matches!(call, FakeTurnCall::DispatchUpdate(update)
                if update.op_id == "op-1"
                    && update.outcome == DispatchOutcome::Accepted
                    && update.turn == turn_ref("t1"))
        })
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_completion_before_the_response_ends_the_dispatched_turn() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "turn/start" {
            return false;
        }
        // The whole turn, then the response.
        let native = native_of("op-1");
        started(fake, &native, "op-1");
        item(fake, "item/completed", &native, agent_message("msg-1", "Done."));
        complete(fake, &native, "completed");
        fake.respond(frame, json!({ "turn": turn(&native, "completed") }));
        true
    })
    .await;
    let outcome = rig.driver.prompt(FENCE, dispatch("op-1", "t1")).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    let ends = ends(&rig.host.log());
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0].turn, turn_ref("t1"));
    assert_eq!(ends[0].stop_reason, StopReason::EndTurn);
}

#[tokio::test(start_paused = true)]
async fn a_refused_turn_start_is_rejected_with_nothing_shown() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "turn/start" {
            return false;
        }
        fake.respond_error(frame, -32600, "turn/start refused: unknown model");
        true
    })
    .await;
    let events = rig.host.log().events.len();
    match rig.driver.prompt(FENCE, dispatch("op-1", "t1")).await {
        DispatchOutcome::Rejected { failure } => assert!(!failure.message.is_empty()),
        other => panic!("expected a rejection, got {other:?}"),
    }
    let log = rig.host.log();
    assert_eq!(log.events.len(), events, "{:#?}", log.events);
    assert!(ends(&log).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_stale_fence_is_rejected_unwritten() {
    let rig = session(plain).await;
    match rig.driver.prompt(Fence(0), dispatch("op-1", "t1")).await {
        DispatchOutcome::Rejected { failure } => assert_eq!(failure.class, FailureClass::Transport),
        other => panic!("expected a rejection, got {other:?}"),
    }
    assert!(rig.fake.requests("turn/start").is_empty());
}

// ---------------------------------------------------------------------------
// Steering and cancelling.
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_steer_joins_the_turn_until_the_settings_change() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    let steering = rig.driver.steering().expect("steering");
    let outcome = steering
        .steer(FENCE, dispatch("op-2", "t1"))
        .await
        .expect("steered");
    assert_eq!(outcome, SteerOutcome::Injected);
    let steer = params_of(&rig.fake, "turn/steer").await;
    assert_eq!(steer["expectedTurnId"], native.as_str());
    assert_eq!(steer["clientUserMessageId"], "op-2");

    // The mode changed under the running turn: the shell sends the next
    // steer as a prompt.
    let set = rig
        .driver
        .set_option(FENCE, "mode", OptionValue::String("read-only".to_owned()))
        .await
        .expect("set");
    assert!(
        matches!(set, SetterOutcome::Confirmed { .. }),
        "{set:?}"
    );
    let outcome = steering
        .steer(FENCE, dispatch("op-3", "t1"))
        .await
        .expect("steer answered");
    assert_eq!(outcome, SteerOutcome::PromptRequired);
    assert_eq!(rig.fake.requests("turn/steer").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_turn_waiting_on_an_approval_takes_no_steer() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    item(&rig.fake, "item/started", &native, command("call-1", "inProgress"));
    approval(&rig.fake, 7, &native, "call-1");
    until(&rig.host, "the approval", |log| !log.opened.is_empty()).await;
    let outcome = rig
        .driver
        .steering()
        .expect("steering")
        .steer(FENCE, dispatch("op-2", "t1"))
        .await
        .expect("steer answered");
    assert_eq!(outcome, SteerOutcome::PromptRequired);
    assert!(rig.fake.requests("turn/steer").is_empty());
}

/// Codex asking whether `tool` may run (its MCP tool-call approval), or, with
/// no `tool`, a server's own yes-or-no question.
fn elicitation(fake: &FakeCodex, id: i64, thread: &str, native: &str, tool: Option<&str>) {
    let meta = tool.map(|tool| {
        json!({
            "codex_approval_kind": "mcp_tool_call",
            "tool_name": tool,
            "persist": ["session", "always"],
        })
    });
    fake.request(
        id,
        "mcpServer/elicitation/request",
        json!({
            "threadId": thread,
            "turnId": native,
            "serverName": "codeg-mcp",
            "environmentId": null,
            "mode": "form",
            "message": "Go on?",
            "requestedSchema": {"type": "object", "properties": {}},
            "_meta": meta,
        }),
    );
}

async fn pick_mode(rig: &Rig, mode: &str) {
    let mode = OptionValue::String(mode.to_owned());
    let picked = rig.driver.set_option(FENCE, "mode", mode).await;
    picked.expect("a mode");
}

/// Codex says that the thread has the policy of Full Access.
fn full_access_applies(fake: &FakeCodex) {
    let policy = options::full_access_policy();
    fake.notify(
        "thread/settings/updated",
        json!({ "threadId": THREAD, "threadSettings": { "approvalPolicy": policy } }),
    );
}

#[tokio::test(start_paused = true)]
async fn full_access_lets_an_mcp_tool_run_without_a_card() {
    let rig = session(plain).await;
    pick_mode(&rig, "full-access").await;
    let native = running(&rig).await;
    // Not before Codex took it over.
    elicitation(&rig.fake, 6, THREAD, &native, Some("start_agent"));
    until(&rig.host, "a card", |log| log.opened.len() == 1).await;

    full_access_applies(&rig.fake);
    let allowed = json!({"action": "accept", "content": {}, "_meta": null});
    elicitation(&rig.fake, 7, THREAD, &native, Some("check_user_feedback"));
    assert_eq!(reply_to(&rig.fake, 7).await["result"], allowed);
    running_child(&rig, &native).await;
    elicitation(&rig.fake, 8, "child-1", "child-turn", Some("look"));
    assert_eq!(reply_to(&rig.fake, 8).await["result"], allowed);
    assert_eq!(rig.host.log().opened.len(), 1, "nobody was asked");

    // What a server asks the user is still theirs to answer.
    elicitation(&rig.fake, 9, THREAD, &native, None);
    until(&rig.host, "the server's question", |log| log.opened.len() == 2).await;

    // And any other mode asks before a tool runs.
    pick_mode(&rig, "auto").await;
    elicitation(&rig.fake, 10, THREAD, &native, Some("start_agent"));
    until(&rig.host, "the tool's card", |log| log.opened.len() == 3).await;
}

/// Codex asks about a forced removal in Full Access too: the user's to answer,
/// unless they have Codeg do it.
#[tokio::test(start_paused = true)]
async fn full_access_lets_any_command_run_where_the_user_wants_that() {
    for skips in [false, true] {
        let launch = ResolvedLaunch {
            env_set: BTreeMap::from([(SKIP_VAR.to_owned(), skips.to_string())]),
            ..launch()
        };
        let script: Arc<Script> = Arc::new(plain);
        let rig = opened(rig_with(TransportConfig::default(), launch, script).await).await;
        pick_mode(&rig, "full-access").await;
        full_access_applies(&rig.fake);
        let native = running(&rig).await;
        running_child(&rig, &native).await;
        approval(&rig.fake, 7, &native, "call-1");
        approval_on(&rig.fake, 8, "child-1", "child-turn", "call-2");
        if !skips {
            until(&rig.host, "both cards", |log| log.opened.len() == 2).await;
            continue;
        }
        for id in [7, 8] {
            let answer = reply_to(&rig.fake, id).await;
            assert_eq!(answer["result"], json!({"decision": "accept"}));
        }
        assert!(rig.host.log().opened.is_empty(), "nobody was asked");

        // Any other mode asks.
        pick_mode(&rig, "auto").await;
        approval(&rig.fake, 9, &native, "call-3");
        until(&rig.host, "the card", |log| log.opened.len() == 1).await;
    }
}

/// A sub-agent keeps the policy it was started with.
#[tokio::test(start_paused = true)]
async fn full_access_picked_later_is_not_a_sub_agent_s() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    running_child(&rig, &native).await;
    pick_mode(&rig, "full-access").await;
    full_access_applies(&rig.fake);
    elicitation(&rig.fake, 7, THREAD, &native, Some("look"));
    reply_to(&rig.fake, 7).await;
    assert!(rig.host.log().opened.is_empty(), "nobody was asked");
    elicitation(&rig.fake, 8, "child-1", "child-turn", Some("look"));
    until(&rig.host, "the sub-agent's card", |log| log.opened.len() == 1).await;
}

/// Unloaded, a sub-agent comes back with the policy of the turn that calls on
/// it.
#[tokio::test(start_paused = true)]
async fn a_sub_agent_loaded_again_has_the_policy_of_then() {
    let rig = session(plain).await;
    pick_mode(&rig, "full-access").await;
    full_access_applies(&rig.fake);
    let native = running(&rig).await;
    running_child(&rig, &native).await;
    child_ends(&rig.fake, "child-turn", "completed", 10);
    rig.fake
        .notify("thread/closed", json!({ "threadId": "child-1" }));
    caught_up().await;

    pick_mode(&rig, "auto").await;
    let mut called_on = sub_agent();
    called_on["id"] = json!("sa-2");
    called_on["kind"] = json!("interacted");
    item(&rig.fake, "item/started", &native, called_on);
    caught_up().await;
    child_starts(&rig.fake, "child-turn-2");
    elicitation(&rig.fake, 7, "child-1", "child-turn-2", Some("look"));
    until(&rig.host, "the sub-agent's card", |log| log.opened.len() == 1).await;
}

#[tokio::test(start_paused = true)]
async fn cancel_interrupts_the_running_turn() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    rig.driver.cancel(FENCE).await.expect("cancel");
    let interrupt = params_of(&rig.fake, "turn/interrupt").await;
    assert_eq!(interrupt["threadId"], THREAD);
    assert_eq!(interrupt["turnId"], native.as_str());
    complete(&rig.fake, &native, "interrupted");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    assert_eq!(ends(&rig.host.log())[0].stop_reason, StopReason::Cancelled);
}

#[tokio::test(start_paused = true)]
async fn a_cancel_before_the_response_interrupts_the_turn_once_named() {
    let held = Arc::new(Mutex::new(None::<Value>));
    let rig = session({
        let held = held.clone();
        move |_: &FakeCodex, frame: &Value| {
            if frame["method"] != "turn/start" {
                return false;
            }
            *lock(&held) = Some(frame.clone());
            true
        }
    })
    .await;
    let driver = rig.driver.clone();
    let prompt = tokio::spawn(async move { driver.prompt(FENCE, dispatch("op-1", "t1")).await });
    sent(&rig.fake, "turn/start", 1).await;
    rig.driver.cancel(FENCE).await.expect("cancel");
    assert!(rig.fake.requests("turn/interrupt").is_empty());
    let frame = lock(&held).clone().expect("turn/start");
    rig.fake
        .respond(&frame, json!({ "turn": turn("native-op-1", "inProgress") }));
    let interrupt = params_of(&rig.fake, "turn/interrupt").await;
    assert_eq!(interrupt["turnId"], "native-op-1");
    let outcome = prompt.await.expect("the prompt task");
    assert_eq!(outcome, DispatchOutcome::Admitted);
}

/// A script that answers no `turn/start`, keeping the last one.
fn holding_turn_start(
    held: Arc<Mutex<Option<Value>>>,
) -> impl Fn(&FakeCodex, &Value) -> bool + Send + Sync + 'static {
    move |_: &FakeCodex, frame: &Value| {
        if frame["method"] != "turn/start" {
            return false;
        }
        *lock(&held) = Some(frame.clone());
        true
    }
}

#[tokio::test(start_paused = true)]
async fn cancel_stops_the_agents_turn_and_the_prompt_waiting_on_turn_start() {
    let held = Arc::new(Mutex::new(None::<Value>));
    let rig = session(holding_turn_start(held.clone())).await;
    // The agent runs a turn of its own.
    rig.fake.notify(
        "turn/started",
        json!({ "threadId": THREAD, "turn": turn("wake-1", "inProgress") }),
    );
    until(&rig.host, "the agent turn", |log| {
        log.turns
            .iter()
            .any(|call| matches!(call, FakeTurnCall::AgentTurnStarted(_)))
    })
    .await;
    let driver = rig.driver.clone();
    let prompt = tokio::spawn(async move { driver.prompt(FENCE, dispatch("op-1", "t1")).await });
    sent(&rig.fake, "turn/start", 1).await;

    // Stop stops everything: the agent's turn at once…
    rig.driver.cancel(FENCE).await.expect("cancel");
    let interrupts = sent(&rig.fake, "turn/interrupt", 1).await;
    assert_eq!(interrupts[0]["params"]["turnId"], "wake-1");
    // …and the prompt's as soon as a frame names it, before the response.
    rig.fake.notify(
        "turn/started",
        json!({ "threadId": THREAD, "turn": turn("native-op-1", "inProgress") }),
    );
    let interrupts = sent(&rig.fake, "turn/interrupt", 2).await;
    assert_eq!(interrupts[1]["params"]["turnId"], "native-op-1");
    // The response names it again: it isn't interrupted twice.
    let frame = lock(&held).clone().expect("turn/start");
    rig.fake
        .respond(&frame, json!({ "turn": turn("native-op-1", "inProgress") }));
    let outcome = prompt.await.expect("the prompt task");
    assert_eq!(outcome, DispatchOutcome::Admitted);
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
    assert_eq!(rig.fake.requests("turn/interrupt").len(), 2);

    complete(&rig.fake, "wake-1", "interrupted");
    complete(&rig.fake, "native-op-1", "interrupted");
    until(&rig.host, "both ends", |log| ends(log).len() == 2).await;
    let log = rig.host.log();
    let ends = ends(&log);
    assert!(ends.iter().all(|end| end.stop_reason == StopReason::Cancelled), "{ends:?}");
    assert!(ends.iter().any(|end| end.turn == turn_ref("t1")), "{ends:?}");
}

/// The order recorded from 0.179.0: the interrupt, the terminate, then the
/// killed command's `failed` item before the turn's end.
#[tokio::test(start_paused = true)]
async fn stop_ends_the_running_command_as_cancelled() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    // One that failed by itself before the stop stays failed.
    let done = model_command("call-0", "11", "failed", Some(2));
    item(&rig.fake, "item/completed", &native, done);
    let running = model_command("call-1", "12", "inProgress", None);
    item(&rig.fake, "item/started", &native, running);
    let id = item_id(&native, "call-1");
    shown(&rig.host, &id).await;

    rig.driver.cancel(FENCE).await.expect("cancel");
    sent(&rig.fake, TERMINATE_BACKGROUND, 1).await;
    assert_eq!(terminated(&rig.fake), vec![json!("12")]);
    assert!(index_of(&rig.fake, "turn/interrupt") < index_of(&rig.fake, TERMINATE_BACKGROUND));

    // The interrupted response's tokens don't make it a background command.
    token_usage(&rig.fake, &native);
    let mut killed = model_command("call-1", "12", "failed", Some(-1));
    killed["aggregatedOutput"] = json!("begin\n");
    item(&rig.fake, "item/completed", &native, killed);
    complete(&rig.fake, &native, "interrupted");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    let log = rig.host.log();
    assert_eq!(closes(&log, &id), vec![ItemStatus::Cancelled]);
    let call = tool_call(&log, &id);
    assert_eq!(call.output.as_deref(), Some("begin\n"));
    assert_eq!(call.exit_code, None, "the kill's code isn't the command's");
    let failed = item_id(&native, "call-0");
    assert_eq!(closes(&log, &failed), vec![ItemStatus::Failed]);
    assert_eq!(tool_call(&log, &failed).exit_code, Some(2));
}

/// Codex's reviewer decided `status` about `call`, or about network access.
fn reviews(fake: &FakeCodex, native: &str, call: Option<&str>, status: &str) {
    let action = match call {
        Some(_) => json!({ "type": "command", "source": "unifiedExec", "command": "cargo test" }),
        None => json!({
            "type": "networkAccess", "target": "https://example.test", "host": "example.test",
        }),
    };
    fake.notify(
        "item/autoApprovalReview/completed",
        json!({
            "threadId": THREAD, "turnId": native, "reviewId": "r1", "targetItemId": call,
            "decisionSource": "agent", "action": action,
            "review": { "status": status, "riskLevel": "low", "userAuthorization": "high",
                        "rationale": "Reads only." },
        }),
    );
}

/// The approvals `id` was sent with.
fn approvals(log: &FakeHostLog, id: &ItemId) -> Vec<ToolApproval> {
    log.events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ItemUpsert { item } if item.id == *id => match &item.body {
                ItemBody::ToolCall(call) => call.approval.clone(),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_review_marks_its_call_and_says_nothing_else() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    // One that runs already, and has printed something.
    item(&rig.fake, "item/started", &native, command("call-1", "inProgress"));
    let id = item_id(&native, "call-1");
    shown(&rig.host, &id).await;
    rig.fake.notify(
        "item/commandExecution/outputDelta",
        json!({ "threadId": THREAD, "turnId": native, "itemId": "call-1", "delta": "begin\n" }),
    );
    reviews(&rig.fake, &native, Some("call-1"), "approved");
    until(&rig.host, "the review", |log| !approvals(log, &id).is_empty()).await;
    let log = rig.host.log();
    let approval = approvals(&log, &id).remove(0);
    assert_eq!(approval.origin, Some(AnswerOrigin::AutoReview));
    assert_eq!(approval.intent.unwrap().action, IntentAction::Allow);
    assert_eq!(
        approval.label.as_deref(),
        Some("Risk: low\nAuthorization: high\nRationale: Reads only.")
    );
    assert_eq!(tool_call(&log, &id).output.as_deref(), Some("begin\n"));
    // Told once: what the user may answer later about the call stays.
    item(&rig.fake, "item/completed", &native, command("call-1", "completed"));

    // One whose review comes before it.
    reviews(&rig.fake, &native, Some("call-2"), "denied");
    item(&rig.fake, "item/started", &native, command("call-2", "inProgress"));
    let second = item_id(&native, "call-2");
    until(&rig.host, "the second call", |log| {
        !approvals(log, &second).is_empty()
    })
    .await;

    // No call has network access: only a refusal is told.
    reviews(&rig.fake, &native, None, "approved");
    reviews(&rig.fake, &native, None, "denied");
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    let log = rig.host.log();
    assert_eq!(approvals(&log, &id).len(), 1);
    let refused = approvals(&log, &second);
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].intent.unwrap().action, IntentAction::Reject);
    let told = notices(&log);
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(
        told[0].0,
        "Codex's auto-review declined: network access to https://example.test"
    );
}

/// A command that asked for approval starts without its process (recorded
/// from 0.179.0, `permission`).
#[tokio::test(start_paused = true)]
async fn stop_ends_a_command_whose_start_named_no_process() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != LIST_BACKGROUND {
            return false;
        }
        let page = if frame["params"]["cursor"].is_null() {
            let other = json!({ "itemId": "call-0", "command": "serve", "processId": "11" });
            json!({ "data": [other], "nextCursor": "more" })
        } else {
            let waited = json!({ "itemId": "call-1", "command": "test", "processId": "12" });
            json!({ "data": [waited], "nextCursor": null })
        };
        fake.respond(frame, page);
        true
    })
    .await;
    let native = running(&rig).await;
    let mut running = model_command("call-1", "12", "inProgress", None);
    running["source"] = json!("agent");
    running["processId"] = Value::Null;
    item(&rig.fake, "item/started", &native, running);
    shown(&rig.host, &item_id(&native, "call-1")).await;

    rig.driver.cancel(FENCE).await.expect("cancel");
    sent(&rig.fake, TERMINATE_BACKGROUND, 1).await;
    assert_eq!(terminated(&rig.fake), vec![json!("12")]);
    assert!(index_of(&rig.fake, "turn/interrupt") < index_of(&rig.fake, LIST_BACKGROUND));
}

#[tokio::test(start_paused = true)]
async fn a_killed_commands_item_after_the_turns_end_stays_cancelled() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    let running = model_command("call-1", "12", "inProgress", None);
    item(&rig.fake, "item/started", &native, running);
    let id = item_id(&native, "call-1");
    shown(&rig.host, &id).await;
    rig.driver.cancel(FENCE).await.expect("cancel");
    complete(&rig.fake, &native, "interrupted");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    let killed = model_command("call-1", "12", "failed", Some(-1));
    item(&rig.fake, "item/completed", &native, killed);
    // A later frame of the same thread: the one before was read.
    item(&rig.fake, "item/completed", &native, agent_message("msg-9", "Later."));
    until(&rig.host, "the later message", |log| says(log, "Later.")).await;
    let closes = closes(&rig.host.log(), &id);
    assert!(!closes.is_empty());
    assert!(
        closes.iter().all(|status| *status == ItemStatus::Cancelled),
        "{closes:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn stop_leaves_background_and_user_commands_running() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    // A dev server: the model has its first output and went on.
    let server = model_command("call-1", "12", "inProgress", None);
    item(&rig.fake, "item/started", &native, server);
    token_usage(&rig.fake, &native);
    // The user's own shell command, and input to the server.
    let mut own = model_command("call-2", "13", "inProgress", None);
    own["source"] = json!("userShell");
    item(&rig.fake, "item/started", &native, own);
    let mut poll = model_command("call-3", "12", "inProgress", None);
    poll["source"] = json!("unifiedExecInteraction");
    item(&rig.fake, "item/started", &native, poll);
    let last = item_id(&native, "call-3");
    shown(&rig.host, &last).await;

    rig.driver.cancel(FENCE).await.expect("cancel");
    sent(&rig.fake, "turn/interrupt", 1).await;
    complete(&rig.fake, &native, "interrupted");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    assert!(terminated(&rig.fake).is_empty());
    let log = rig.host.log();
    let server = item_id(&native, "call-1");
    assert_eq!(closes(&log, &server), vec![ItemStatus::Completed]);
    assert_eq!(closes(&log, &last), vec![ItemStatus::Cancelled]);
}

#[tokio::test(start_paused = true)]
async fn stopping_everything_ends_a_returned_command_too() {
    // Its start may leave the process out: Codex lists it.
    for process in [json!("12"), Value::Null] {
        let rig = session(listing(&[("call-1", "12")])).await;
        let native = running(&rig).await;
        let mut server = model_command("call-1", "12", "inProgress", None);
        server["processId"] = process;
        item(&rig.fake, "item/started", &native, server);
        token_usage(&rig.fake, &native);
        until(&rig.host, "the command's return", |log| {
            patched(log, |patch| patch.context_usage.is_some())
        })
        .await;

        rig.driver.cancel_all(FENCE).await.expect("cancel");
        sent(&rig.fake, "turn/interrupt", 1).await;
        sent(&rig.fake, TERMINATE_BACKGROUND, 1).await;
        assert_eq!(terminated(&rig.fake), vec![json!("12")]);
        complete(&rig.fake, &native, "interrupted");
        until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
        caught_up().await;
        let log = rig.host.log();
        assert!(tasks(&log).is_empty(), "nothing is left running");
        let id = item_id(&native, "call-1");
        assert_eq!(closes(&log, &id), vec![ItemStatus::Cancelled]);
    }
}

/// The turn ended just before: its command is a background task, which the
/// host may not have heard of.
#[tokio::test(start_paused = true)]
async fn stopping_everything_ends_the_background_commands_too() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] == TERMINATE_BACKGROUND {
            fake.respond(frame, json!({ "terminated": true }));
            return true;
        }
        listing(&[("call-1", "12")])(fake, frame)
    })
    .await;
    leave_running(&rig).await;
    rig.driver.cancel(FENCE).await.expect("cancel");
    caught_up().await;
    assert!(terminated(&rig.fake).is_empty(), "a plain stop leaves it");
    rig.driver.cancel_all(FENCE).await.expect("cancel all");
    let done = task("12", ItemStatus::Cancelled);
    until(&rig.host, "the command's end", |log| tasks(log) == done).await;
    assert_eq!(terminated(&rig.fake), vec![json!("12")]);
}

#[tokio::test(start_paused = true)]
async fn a_command_started_while_stopping_is_ended_too() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    rig.driver.cancel(FENCE).await.expect("cancel");
    sent(&rig.fake, "turn/interrupt", 1).await;
    assert!(terminated(&rig.fake).is_empty());
    let late = model_command("call-1", "12", "inProgress", None);
    item(&rig.fake, "item/started", &native, late);
    sent(&rig.fake, TERMINATE_BACKGROUND, 1).await;
    assert_eq!(terminated(&rig.fake), vec![json!("12")]);
    let killed = model_command("call-1", "12", "failed", Some(-1));
    item(&rig.fake, "item/completed", &native, killed);
    complete(&rig.fake, &native, "interrupted");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    let id = item_id(&native, "call-1");
    assert_eq!(closes(&rig.host.log(), &id), vec![ItemStatus::Cancelled]);
}

#[tokio::test(start_paused = true)]
async fn goal_control_ends_the_command_of_the_turn_it_stops() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "thread/goal/clear" {
            return false;
        }
        fake.respond(frame, json!({ "cleared": true }));
        true
    })
    .await;
    let native = running(&rig).await;
    let running = model_command("call-1", "12", "inProgress", None);
    item(&rig.fake, "item/started", &native, running);
    shown(&rig.host, &item_id(&native, "call-1")).await;
    rig.driver
        .goals()
        .expect("goals")
        .goal(FENCE, GoalAction::Clear)
        .await
        .expect("the goal is cleared");
    assert_eq!(terminated(&rig.fake), vec![json!("12")]);
    assert!(index_of(&rig.fake, "turn/interrupt") < index_of(&rig.fake, "thread/goal/clear"));
}

#[tokio::test(start_paused = true)]
async fn a_goal_is_resumed_beside_the_turn_that_runs() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        let status = match frame["method"].as_str() {
            Some("thread/goal/get") => "paused",
            Some("thread/goal/set") => "active",
            _ => return false,
        };
        let goal = json!({ "threadId": THREAD, "objective": "Ship it", "status": status });
        fake.respond(frame, json!({ "goal": goal }));
        true
    })
    .await;
    running(&rig).await;
    rig.driver
        .goals()
        .expect("goals")
        .goal(FENCE, GoalAction::Resume)
        .await
        .expect("the goal goes on");
    let goal = params_of(&rig.fake, "thread/goal/set").await;
    assert_eq!(goal["status"], "active");
    assert_eq!(goal["objective"], Value::Null, "it keeps its own");
    let settings = index_of(&rig.fake, "thread/settings/update");
    assert!(settings < index_of(&rig.fake, "thread/goal/set"));
    assert!(rig.fake.requests("turn/interrupt").is_empty());
}

#[tokio::test(start_paused = true)]
async fn only_a_paused_goal_is_resumed() {
    let has: Arc<Mutex<Value>> = Arc::default();
    let answered = Arc::clone(&has);
    let rig = session(move |fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "thread/goal/get" {
            return false;
        }
        fake.respond(frame, json!({ "goal": answered.lock().unwrap().clone() }));
        true
    })
    .await;
    let goal = |status: &str| {
        json!({ "threadId": THREAD, "objective": "Ship it", "status": status })
    };
    for goal in [Value::Null, goal("active"), goal("complete")] {
        *has.lock().unwrap() = goal;
        let resumed = rig.driver.goals().expect("goals").goal(FENCE, GoalAction::Resume);
        let error = resumed.await.expect_err("there is none to go on with");
        assert!(error.to_string().contains("no paused goal"), "{error}");
    }
    assert!(rig.fake.requests("thread/goal/set").is_empty());
}

/// The goal's cards, in order: the tool name and the turn of each.
fn goal_cards(log: &FakeHostLog) -> Vec<(ItemId, String, Option<TurnId>)> {
    let mut cards: Vec<(ItemId, String, Option<TurnId>)> = Vec::new();
    for event in &log.events {
        let AgentEvent::ItemUpsert { item } = event else {
            continue;
        };
        match &item.body {
            ItemBody::ToolCall(call)
                if call.canonical == ToolCanonical::Goal
                    && !cards.iter().any(|(id, ..)| *id == item.id) =>
            {
                cards.push((item.id.clone(), call.name.clone(), item.turn_id.clone()));
            }
            _ => {}
        }
    }
    cards
}

fn goal_updated(fake: &FakeCodex, turn: Option<&str>, status: &str, tokens: i64) {
    let goal = json!({
        "threadId": THREAD,
        "objective": "ship it",
        "status": status,
        "tokensUsed": tokens,
    });
    fake.notify(
        "thread/goal/updated",
        json!({ "threadId": THREAD, "turnId": turn, "goal": goal }),
    );
}

#[tokio::test(start_paused = true)]
async fn the_threads_goal_is_told_as_history_shows_it() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    goal_updated(&rig.fake, Some(&native), "active", 0);
    goal_updated(&rig.fake, Some(&native), "active", 900);
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    goal_updated(&rig.fake, None, "paused", 900);
    goal_updated(&rig.fake, None, "active", 900);
    rig.fake
        .notify("thread/goal/cleared", json!({ "threadId": THREAD }));
    until(&rig.host, "the goal's end", |log| goal_cards(log).len() == 4).await;
    let cards: Vec<(String, Option<TurnId>)> = goal_cards(&rig.host.log())
        .into_iter()
        .map(|(_, name, turn)| (name, turn))
        .collect();
    let t1 = Some(TurnId::new("t1"));
    assert_eq!(
        cards,
        [
            ("create_goal".to_owned(), t1),
            ("update_goal".to_owned(), None),
            ("create_goal".to_owned(), None),
            ("update_goal".to_owned(), None),
        ]
    );
}

/// Codex says a resumed thread's goal once more: the history on screen has
/// its card, so only the session is told that it runs.
#[tokio::test(start_paused = true)]
async fn a_resumed_threads_goal_runs_without_another_card() {
    let rig = rig(plain).await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    let resume = ResumeSession {
        session_id: THREAD.to_owned(),
        store: None,
        open: open_session(),
    };
    rig.driver
        .resume_session(FENCE, resume)
        .await
        .expect("resumed");
    goal_updated(&rig.fake, None, "active", 900);
    until(&rig.host, "the goal", |log| log.goal_runs == [true]).await;
    assert!(goal_cards(&rig.host.log()).is_empty());

    goal_updated(&rig.fake, None, "paused", 900);
    until(&rig.host, "the pause", |log| log.goal_runs == [true, false]).await;
    let cards = goal_cards(&rig.host.log());
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].1, "update_goal");
}

#[tokio::test(start_paused = true)]
async fn a_background_command_the_user_stops_is_cancelled() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != TERMINATE_BACKGROUND {
            return false;
        }
        fake.respond(frame, json!({ "terminated": true }));
        true
    })
    .await;
    let native = running(&rig).await;
    let server = model_command("call-1", "12", "inProgress", None);
    item(&rig.fake, "item/started", &native, server);
    token_usage(&rig.fake, &native);
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    let tasks = rig.driver.task_control().expect("task control");
    assert!(tasks.stop_task(FENCE, "12").await.expect("stopped"));
    let killed = model_command("call-1", "12", "failed", Some(-1));
    item(&rig.fake, "item/completed", &native, killed);
    let id = item_id(&native, "call-1");
    until(&rig.host, "the stopped command", |log| closes(log, &id).len() == 2).await;
    assert_eq!(
        closes(&rig.host.log(), &id),
        vec![ItemStatus::Completed, ItemStatus::Cancelled]
    );
}

// ---------------------------------------------------------------------------
// Commands in the background.
// ---------------------------------------------------------------------------

/// The background tasks on screen: the process and the state of each.
fn tasks(log: &FakeHostLog) -> Vec<(String, ItemStatus)> {
    let mut shown: Vec<(ItemId, String, ItemStatus)> = Vec::new();
    for event in &log.events {
        match event {
            AgentEvent::ItemUpsert { item } => {
                if let ItemBody::BackgroundTask { task_id, .. } = &item.body {
                    shown.retain(|(id, ..)| *id != item.id);
                    shown.push((item.id.clone(), task_id.clone(), item.status));
                }
            }
            AgentEvent::ItemClose { item_id, status } => {
                if *status == ItemStatus::Retracted {
                    shown.retain(|(id, ..)| id != item_id);
                }
                for (id, _, state) in &mut shown {
                    if id == item_id {
                        *state = *status;
                    }
                }
            }
            _ => {}
        }
    }
    shown
        .into_iter()
        .map(|(_, task_id, status)| (task_id, status))
        .collect()
}

fn task(process: &str, status: ItemStatus) -> Vec<(String, ItemStatus)> {
    vec![(process.to_owned(), status)]
}

/// A page with the running commands `running`: item and process.
fn terminals(running: &[(&str, &str)]) -> Value {
    let data: Vec<Value> = running
        .iter()
        .map(|(item, process)| {
            json!({ "itemId": item, "processId": process, "command": "cargo test" })
        })
        .collect();
    json!({ "data": data, "nextCursor": null })
}

/// Codex lists `running` as its running commands, whenever asked.
fn listing(
    running: &'static [(&'static str, &'static str)],
) -> impl Fn(&FakeCodex, &Value) -> bool + Send + Sync + 'static {
    move |fake: &FakeCodex, frame: &Value| {
        if frame["method"] != LIST_BACKGROUND {
            return false;
        }
        fake.respond(frame, terminals(running));
        true
    }
}

/// A turn that starts the command `call-1` as process 12 and ends without
/// waiting for it.
async fn leave_running(rig: &Rig) -> String {
    let native = running(rig).await;
    let server = model_command("call-1", "12", "inProgress", None);
    item(&rig.fake, "item/started", &native, server);
    token_usage(&rig.fake, &native);
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    native
}

/// Let everything that is due run.
async fn caught_up() {
    for _ in 0..500 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_returned_command_becomes_a_background_task() {
    let rig = session(listing(&[("call-1", "12"), ("call-0", "11")])).await;
    let native = leave_running(&rig).await;
    sent(&rig.fake, LIST_BACKGROUND, 1).await;
    caught_up().await;
    let log = rig.host.log();
    // Only what this session left running.
    assert_eq!(tasks(&log), task("12", ItemStatus::InProgress));
    let shown = log.events.iter().rev().find_map(|event| match event {
        AgentEvent::ItemUpsert { item } => match &item.body {
            ItemBody::BackgroundTask { .. } => Some(item.body.clone()),
            _ => None,
        },
        _ => None,
    });
    match shown {
        Some(ItemBody::BackgroundTask {
            kind,
            name,
            can_stop,
            tool_call,
            ..
        }) => {
            assert_eq!(kind, BackgroundTaskKind::Shell);
            assert_eq!(name, "cargo test");
            assert!(can_stop);
            assert_eq!(tool_call, Some(item_id(&native, "call-1")));
        }
        other => panic!("no background task: {other:?}"),
    }
}

/// What the output of `call-1` is after the events so far.
fn output_of(log: &FakeHostLog, id: &ItemId) -> String {
    let mut output = String::new();
    for event in &log.events {
        match event {
            AgentEvent::ItemUpsert { item } if item.id == *id => {
                if let ItemBody::ToolCall(call) = &item.body {
                    output = call.output.clone().unwrap_or_default();
                }
            }
            AgentEvent::ItemAppendOutput {
                item_id,
                text,
                replace,
            } if item_id == id => {
                if *replace {
                    output.clear();
                }
                output.push_str(text);
            }
            _ => {}
        }
    }
    output
}

/// Its call goes on showing what it prints: the last of it when that is a
/// lot.
#[tokio::test(start_paused = true)]
async fn a_command_in_the_background_goes_on_printing() {
    let rig = session(listing(&[("call-1", "12")])).await;
    let native = leave_running(&rig).await;
    let id = item_id(&native, "call-1");
    let prints = |text: &str| {
        rig.fake.notify(
            "item/commandExecution/outputDelta",
            json!({ "threadId": THREAD, "turnId": native, "itemId": "call-1", "delta": text }),
        );
    };
    prints("ready\n");
    prints("GET /\n");
    caught_up().await;
    let shown = output_of(&rig.host.log(), &id);
    assert!(shown.ends_with("ready\nGET /\n"), "{shown:?}");
    // The call itself stays closed.
    assert_eq!(closes(&rig.host.log(), &id), [ItemStatus::Completed]);

    for n in 0..40 {
        prints(&format!("{n} {}\n", "é".repeat(2_000)));
    }
    caught_up().await;
    let shown = output_of(&rig.host.log(), &id);
    assert!(shown.len() <= 132 * 1024, "{}", shown.len());
    assert!(shown.starts_with(char::is_numeric), "whole lines: {:?}", &shown[..20]);
    assert!(shown.trim_end().ends_with('é') && shown.contains("\n39 "));
}

#[tokio::test(start_paused = true)]
async fn a_command_gone_from_the_list_does_not() {
    for refused in [false, true] {
        let rig = session(move |fake: &FakeCodex, frame: &Value| {
            if frame["method"] != LIST_BACKGROUND {
                return false;
            }
            if refused {
                fake.respond_error(frame, -32603, "no list today");
            } else {
                fake.respond(frame, terminals(&[]));
            }
            true
        })
        .await;
        leave_running(&rig).await;
        sent(&rig.fake, LIST_BACKGROUND, 1).await;
        caught_up().await;
        let tasks = tasks(&rig.host.log());
        assert!(tasks.is_empty(), "refused: {refused}, {tasks:?}");
    }
}

/// A command that asked for approval starts without its process: its card
/// can't stop it until the list names it.
#[tokio::test(start_paused = true)]
async fn a_background_task_is_named_by_the_listed_process() {
    let rig = session(listing(&[("call-1", "12")])).await;
    let native = running(&rig).await;
    let mut server = model_command("call-1", "12", "inProgress", None);
    server["processId"] = Value::Null;
    item(&rig.fake, "item/started", &native, server);
    complete(&rig.fake, &native, "completed");
    let running = task("12", ItemStatus::InProgress);
    until(&rig.host, "the named task", |log| tasks(log) == running).await;
}

#[tokio::test(start_paused = true)]
async fn a_completion_during_the_lookup_wins() {
    let held = Arc::new(Mutex::new(None::<Value>));
    let rig = session({
        let held = held.clone();
        move |_: &FakeCodex, frame: &Value| {
            if frame["method"] != LIST_BACKGROUND {
                return false;
            }
            *lock(&held) = Some(frame.clone());
            true
        }
    })
    .await;
    let native = leave_running(&rig).await;
    sent(&rig.fake, LIST_BACKGROUND, 1).await;
    let ended = model_command("call-1", "12", "completed", Some(0));
    item(&rig.fake, "item/completed", &native, ended);
    let done = task("12", ItemStatus::Completed);
    until(&rig.host, "the command's end", |log| tasks(log) == done).await;
    // The list was made before it ended.
    let frame = lock(&held).clone().expect("the list request");
    rig.fake.respond(&frame, terminals(&[("call-1", "12")]));
    caught_up().await;
    assert_eq!(tasks(&rig.host.log()), done);
}

#[tokio::test(start_paused = true)]
async fn its_late_completion_closes_the_task() {
    let rig = session(listing(&[("call-1", "12")])).await;
    let native = leave_running(&rig).await;
    sent(&rig.fake, LIST_BACKGROUND, 1).await;
    caught_up().await;
    // Input to it is a command of its own.
    let mut poll = model_command("call-2", "12", "completed", Some(0));
    poll["source"] = json!("unifiedExecInteraction");
    item(&rig.fake, "item/completed", &native, poll);
    caught_up().await;
    assert_eq!(tasks(&rig.host.log()), task("12", ItemStatus::InProgress));
    let ended = model_command("call-1", "12", "failed", Some(1));
    item(&rig.fake, "item/completed", &native, ended);
    let failed = task("12", ItemStatus::Failed);
    until(&rig.host, "the command's end", |log| tasks(log) == failed).await;
}

/// Its end belongs to a turn from before the session was opened: the call
/// shows in history only, and the agent hears of it all the same.
#[tokio::test(start_paused = true)]
async fn reopening_lists_running_commands() {
    let rig = rig(listing(&[("call-1", "12")])).await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    let resume = ResumeSession {
        session_id: THREAD.to_owned(),
        store: None,
        open: open_session(),
    };
    rig.driver
        .resume_session(FENCE, resume)
        .await
        .expect("resumed");
    let running = task("12", ItemStatus::InProgress);
    until(&rig.host, "the running command", |log| tasks(log) == running).await;

    rig.fake.notify(
        "item/commandExecution/outputDelta",
        json!({ "threadId": THREAD, "turnId": "old", "itemId": "call-1", "delta": "ok\n" }),
    );
    let ended = model_command("call-1", "12", "completed", Some(0));
    item(&rig.fake, "item/completed", "old", ended);
    let done = task("12", ItemStatus::Completed);
    until(&rig.host, "the command's end", |log| tasks(log) == done).await;
    told(&rig.fake, "turn/start", 1).await;
    assert_eq!(upserted(&rig.host.log(), &item_id("old", "call-1")), None);
}

#[tokio::test(start_paused = true)]
async fn the_lookup_blocks_the_idle_sweep() {
    // The list never comes.
    let rig = session(|_: &FakeCodex, frame: &Value| frame["method"] == LIST_BACKGROUND).await;
    leave_running(&rig).await;
    let busy = |log: &FakeHostLog| {
        let now = chrono::Utc::now();
        let mut transcript = Transcript::new();
        for event in &log.events {
            transcript.apply_event(0, event, now);
        }
        transcript.has_active_background_work(now)
    };
    assert!(busy(&rig.host.log()), "as soon as the turn ended");
    sent(&rig.fake, LIST_BACKGROUND, 1).await;
    tokio::time::sleep(QUERY_WAIT + Duration::from_secs(1)).await;
    caught_up().await;
    assert!(!busy(&rig.host.log()), "but not for ever");
}

#[tokio::test(start_paused = true)]
async fn a_background_task_is_looked_up_again_before_it_counts_as_quiet() {
    let asked = Arc::new(Mutex::new(0_u32));
    let rig = session({
        let asked = asked.clone();
        move |fake: &FakeCodex, frame: &Value| {
            if frame["method"] != LIST_BACKGROUND {
                return false;
            }
            let mut asked = lock(&asked);
            *asked += 1;
            let running: &[(&str, &str)] = if *asked < 3 { &[("call-1", "12")] } else { &[] };
            fake.respond(frame, terminals(running));
            true
        }
    })
    .await;
    leave_running(&rig).await;
    sent(&rig.fake, LIST_BACKGROUND, 1).await;
    caught_up().await;
    let renewals = |log: &FakeHostLog| {
        let upserts = log.events.iter().filter(|event| {
            matches!(event, AgentEvent::ItemUpsert { item }
                if matches!(item.body, ItemBody::BackgroundTask { .. }))
        });
        upserts.count()
    };
    let before = renewals(&rig.host.log());
    tokio::time::sleep(LOOK_UP_AGAIN + Duration::from_secs(1)).await;
    caught_up().await;
    let log = rig.host.log();
    assert_eq!(*lock(&asked), 2);
    assert_eq!(renewals(&log), before + 1, "still there: it counts from now");
    assert_eq!(tasks(&log), task("12", ItemStatus::InProgress));
    // It ended, and Codeg never heard how: the agent is told that much.
    tokio::time::sleep(LOOK_UP_AGAIN).await;
    caught_up().await;
    assert_eq!(tasks(&rig.host.log()), task("12", ItemStatus::Completed));
    let params = told(&rig.fake, "turn/start", 2).await;
    let text = params["input"][0]["text"].as_str().unwrap_or_default();
    for part in ["cargo test", "\"exitCode\":null"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    tokio::time::sleep(LOOK_UP_AGAIN * 2).await;
    assert_eq!(*lock(&asked), 3, "nothing is left to ask about");
}

#[tokio::test(start_paused = true)]
async fn a_stopped_background_task_is_cancelled_at_once() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] == TERMINATE_BACKGROUND {
            fake.respond(frame, json!({ "terminated": true }));
            return true;
        }
        listing(&[("call-1", "12")])(fake, frame)
    })
    .await;
    leave_running(&rig).await;
    sent(&rig.fake, LIST_BACKGROUND, 1).await;
    caught_up().await;
    let control = rig.driver.task_control().expect("task control");
    assert!(control.stop_task(FENCE, "12").await.expect("stopped"));
    assert_eq!(tasks(&rig.host.log()), task("12", ItemStatus::Cancelled));
}

#[tokio::test(start_paused = true)]
async fn closing_or_losing_the_session_ends_its_background_tasks() {
    for lost in [false, true] {
        let rig = session(listing(&[("call-1", "12")])).await;
        leave_running(&rig).await;
        sent(&rig.fake, LIST_BACKGROUND, 1).await;
        caught_up().await;
        assert_eq!(tasks(&rig.host.log()), task("12", ItemStatus::InProgress));
        if lost {
            rig.fake.exit();
            exited_within(&rig.driver).await.expect("exited resolves");
        } else {
            rig.driver.close(FENCE).await.expect("closed");
        }
        assert_eq!(
            tasks(&rig.host.log()),
            task("12", ItemStatus::Cancelled),
            "lost: {lost}"
        );
    }
}

// ---------------------------------------------------------------------------
// Going on once a background command has ended.
// ---------------------------------------------------------------------------

/// The params of the `count`-th request with `method`, which tells of ended
/// commands.
async fn told(fake: &FakeCodex, method: &str, count: usize) -> Value {
    let params = sent(fake, method, count).await[count - 1]["params"].clone();
    let text = params["input"][0]["text"].as_str().unwrap_or_default();
    assert!(tells_of_ended_commands(text), "{params}");
    params
}

/// A turn ran `call-1` as process 12, left it running, and is over.
async fn left_running() -> (Rig, String) {
    let rig = session(listing(&[("call-1", "12")])).await;
    let native = leave_running(&rig).await;
    sent(&rig.fake, LIST_BACKGROUND, 1).await;
    caught_up().await;
    (rig, native)
}

/// `call-1` ends by itself, as an item of the turn that ran it.
fn ends_by_itself(rig: &Rig, native: &str) {
    let mut ended = model_command("call-1", "12", "failed", Some(3));
    ended["aggregatedOutput"] = json!("1 of 7 failed\n");
    item(&rig.fake, "item/completed", native, ended);
}

#[tokio::test(start_paused = true)]
async fn the_agent_goes_on_once_its_background_command_has_ended() {
    let (rig, native) = left_running().await;
    ends_by_itself(&rig, &native);
    let params = told(&rig.fake, "turn/start", 2).await;
    let text = params["input"][0]["text"].as_str().unwrap_or_default();
    for part in ["cargo test", "\"exitCode\":3", "1 of 7 failed"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    let own = native_of(params["clientUserMessageId"].as_str().expect("an id"));
    complete(&rig.fake, &own, "completed");
    until(&rig.host, "the agent's turn", |log| ends(log).len() == 2).await;
    let log = rig.host.log();
    let by_agent = FakeTurnCall::AgentTurnStarted(ends(&log)[1].turn.clone());
    assert!(log.turns.contains(&by_agent), "{:?}", log.turns);
    caught_up().await;
    assert_eq!(rig.fake.requests("turn/start").len(), 2, "told once");
}

/// What a sub-agent asks doesn't keep it from that.
#[tokio::test(start_paused = true)]
async fn the_agent_goes_on_while_a_sub_agent_waits_for_an_answer() {
    let rig = session(listing(&[("call-1", "12")])).await;
    let native = running(&rig).await;
    asking_child(&rig, &native).await;
    let server = model_command("call-1", "12", "inProgress", None);
    item(&rig.fake, "item/started", &native, server);
    token_usage(&rig.fake, &native);
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    sent(&rig.fake, LIST_BACKGROUND, 1).await;
    caught_up().await;
    ends_by_itself(&rig, &native);
    told(&rig.fake, "turn/start", 2).await;
    assert!(rig.host.log().withdrawn.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_running_turn_hears_of_the_ended_command() {
    let (rig, native) = left_running().await;
    let outcome = rig.driver.prompt(FENCE, dispatch("op-2", "t2")).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    ends_by_itself(&rig, &native);
    let params = told(&rig.fake, "turn/steer", 1).await;
    assert_eq!(params["expectedTurnId"], native_of("op-2"));
    complete(&rig.fake, &native_of("op-2"), "completed");
    until(&rig.host, "the turn's end", |log| ends(log).len() == 2).await;
    caught_up().await;
    assert_eq!(rig.fake.requests("turn/start").len(), 2, "the prompts' only");
}

#[tokio::test(start_paused = true)]
async fn what_the_running_turn_does_not_take_is_told_after_it() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "turn/steer" {
            return listing(&[("call-1", "12")])(fake, frame);
        }
        fake.respond_error(frame, -32600, "cannot steer a review turn");
        true
    })
    .await;
    let native = leave_running(&rig).await;
    sent(&rig.fake, LIST_BACKGROUND, 1).await;
    caught_up().await;
    let outcome = rig.driver.prompt(FENCE, dispatch("op-2", "t2")).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    ends_by_itself(&rig, &native);
    told(&rig.fake, "turn/steer", 1).await;
    caught_up().await;
    assert_eq!(rig.fake.requests("turn/steer").len(), 1, "asked once");
    complete(&rig.fake, &native_of("op-2"), "completed");
    told(&rig.fake, "turn/start", 3).await;
}

/// Whether `frame` starts a turn that tells of ended commands.
fn starts_told(frame: &Value) -> bool {
    let text = frame["params"]["input"][0]["text"].as_str();
    frame["method"] == "turn/start" && text.is_some_and(tells_of_ended_commands)
}

/// Codex starts no turn for it: the next one hears of it.
#[tokio::test(start_paused = true)]
async fn what_starts_no_turn_is_told_in_the_next() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if !starts_told(frame) {
            return listing(&[("call-1", "12")])(fake, frame);
        }
        fake.respond_error(frame, -32600, "not now");
        true
    })
    .await;
    let native = leave_running(&rig).await;
    sent(&rig.fake, LIST_BACKGROUND, 1).await;
    caught_up().await;
    ends_by_itself(&rig, &native);
    told(&rig.fake, "turn/start", 2).await;
    caught_up().await;
    assert_eq!(count(&rig.fake, "turn/start"), 2, "asked once");
    let outcome = rig.driver.prompt(FENCE, dispatch("op-2", "t2")).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    let params = told(&rig.fake, "turn/steer", 1).await;
    assert_eq!(params["expectedTurnId"], native_of("op-2"));
}

/// The user writes before Codex says which turn is the one asked for: theirs
/// is another, whatever comes first of that one.
#[tokio::test(start_paused = true)]
async fn a_message_sent_meanwhile_has_a_turn_of_its_own() {
    for answered_first in [true, false] {
        let held = Arc::new(Mutex::new(Vec::<Value>::new()));
        let rig = session({
            let held = held.clone();
            move |fake: &FakeCodex, frame: &Value| {
                let first = frame["params"]["clientUserMessageId"] == "op-1";
                if frame["method"] != "turn/start" || first {
                    return listing(&[("call-1", "12")])(fake, frame);
                }
                lock(&held).push(frame.clone());
                true
            }
        })
        .await;
        let native = leave_running(&rig).await;
        sent(&rig.fake, LIST_BACKGROUND, 1).await;
        caught_up().await;
        ends_by_itself(&rig, &native);
        let params = told(&rig.fake, "turn/start", 2).await;
        let own_id = params["clientUserMessageId"].as_str().expect("an id");
        let driver = rig.driver.clone();
        let prompt =
            tokio::spawn(async move { driver.prompt(FENCE, dispatch("op-2", "t2")).await });
        sent(&rig.fake, "turn/start", 3).await;

        let frames = lock(&held).clone();
        let own = native_of(own_id);
        let answer = |frame: &Value, native: &str| {
            let answer = json!({ "turn": turn(native, "inProgress") });
            rig.fake.respond(frame, answer);
        };
        if answered_first {
            answer(&frames[0], &own);
            caught_up().await;
        }
        started(&rig.fake, &own, own_id);
        caught_up().await;
        if !answered_first {
            answer(&frames[0], &own);
        }
        complete(&rig.fake, &own, "completed");
        until(&rig.host, "the agent's turn", |log| ends(log).len() == 2).await;
        assert_ne!(ends(&rig.host.log())[1].turn, turn_ref("t2"));

        let theirs = native_of("op-2");
        answer(&frames[1], &theirs);
        started(&rig.fake, &theirs, "op-2");
        assert_eq!(prompt.await.expect("the prompt"), DispatchOutcome::Accepted);
        complete(&rig.fake, &theirs, "completed");
        until(&rig.host, "the prompt's end", |log| ends(log).len() == 3).await;
        assert_eq!(ends(&rig.host.log())[2].turn, turn_ref("t2"));
    }
}

/// The user writes while a turn is about to be asked for: theirs hears of it,
/// and no other starts.
#[tokio::test(start_paused = true)]
async fn a_message_sent_first_hears_of_the_ended_command() {
    let updates = Arc::new(Mutex::new(Vec::<Value>::new()));
    let rig = session({
        let updates = updates.clone();
        move |fake: &FakeCodex, frame: &Value| {
            if frame["method"] != "thread/settings/update" {
                return listing(&[("call-1", "12")])(fake, frame);
            }
            let mut updates = lock(&updates);
            updates.push(frame.clone());
            // The mode picked, not answered yet, goes again ahead of the next
            // turn, which waits for that one.
            if updates.len() > 2 {
                fake.respond(frame, json!({}));
            }
            true
        }
    })
    .await;
    let native = leave_running(&rig).await;
    sent(&rig.fake, LIST_BACKGROUND, 1).await;
    caught_up().await;
    let going_on = async {
        sent(&rig.fake, "thread/settings/update", 1).await;
        ends_by_itself(&rig, &native);
        sent(&rig.fake, "thread/settings/update", 2).await;

        let outcome = rig.driver.prompt(FENCE, dispatch("op-2", "t2")).await;
        assert_eq!(outcome, DispatchOutcome::Accepted);
        let waits = lock(&updates).clone();
        rig.fake.respond(&waits[1], json!({}));
        let params = told(&rig.fake, "turn/steer", 1).await;
        assert_eq!(params["expectedTurnId"], native_of("op-2"));
        assert_eq!(count(&rig.fake, "turn/start"), 2, "the prompts' only");
        rig.fake.respond(&waits[0], json!({}));
    };
    tokio::join!(pick_mode(&rig, "full-access"), going_on);
}

/// Stop means stop: the next message brings it, not a turn of its own.
#[tokio::test(start_paused = true)]
async fn after_a_stop_the_ended_command_waits_for_the_next_message() {
    let (rig, native) = left_running().await;
    let outcome = rig.driver.prompt(FENCE, dispatch("op-2", "t2")).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    rig.driver.cancel(FENCE).await.expect("cancel");
    complete(&rig.fake, &native_of("op-2"), "interrupted");
    until(&rig.host, "the stopped turn's end", |log| ends(log).len() == 2).await;
    ends_by_itself(&rig, &native);
    until(&rig.host, "the command's end", |log| {
        tasks(log) == task("12", ItemStatus::Failed)
    })
    .await;
    caught_up().await;
    assert_eq!(rig.fake.requests("turn/start").len(), 2);
    let outcome = rig.driver.prompt(FENCE, dispatch("op-3", "t3")).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    let params = told(&rig.fake, "turn/steer", 1).await;
    assert_eq!(params["expectedTurnId"], native_of("op-3"));
}

/// Not for a command the user stopped.
#[tokio::test(start_paused = true)]
async fn nothing_goes_on_after_a_command_the_user_stopped() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != TERMINATE_BACKGROUND {
            return listing(&[("call-1", "12")])(fake, frame);
        }
        fake.respond(frame, json!({ "terminated": true }));
        true
    })
    .await;
    let native = leave_running(&rig).await;
    sent(&rig.fake, LIST_BACKGROUND, 1).await;
    caught_up().await;
    let control = rig.driver.task_control().expect("task control");
    assert!(control.stop_task(FENCE, "12").await.expect("stopped"));
    let killed = model_command("call-1", "12", "failed", Some(-1));
    item(&rig.fake, "item/completed", &native, killed);
    caught_up().await;
    assert_eq!(rig.fake.requests("turn/start").len(), 1, "the prompt's only");
}

// ---------------------------------------------------------------------------
// Sleep.
// ---------------------------------------------------------------------------

/// The live row is the one the history parser gives the same call.
#[tokio::test(start_paused = true)]
async fn a_sleep_shows_as_history_has_it() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    item(&rig.fake, "item/started", &native, sleep("call-1", 2_500, None));
    let id = item_id(&native, "call-1");
    shown(&rig.host, &id).await;
    let started = upserted(&rig.host.log(), &id).expect("the sleep");
    assert_eq!(started.status, ItemStatus::InProgress);
    let call = tool_call(&rig.host.log(), &id);
    assert_eq!(call.name, "sleep");
    assert_eq!(call.input, Some(json!({ "duration_ms": 2_500 })));
    assert_eq!(call.output, None);

    item(
        &rig.fake,
        "item/completed",
        &native,
        sleep("call-1", 2_500, Some(2_503)),
    );
    until(&rig.host, "the sleep's end", |log| !closes(log, &id).is_empty()).await;
    let live = upserted(&rig.host.log(), &id).expect("the sleep");

    let record = |kind: &str, payload: Value| {
        json!({ "timestamp": "2026-12-23T00:30:00.000Z", "type": kind, "payload": payload })
            .to_string()
    };
    let rollout = [
        record("session_meta", json!({ "id": THREAD, "cwd": "codex-fixture-ws" })),
        record("event_msg", json!({ "type": "task_started", "turn_id": native })),
        record(
            "event_msg",
            json!({
                "type": "item_completed",
                "thread_id": THREAD,
                "turn_id": native,
                "item": {
                    "type": "UserMessage",
                    "id": "user-1",
                    "content": [{ "type": "text", "text": "Wait a bit.", "text_elements": [] }],
                },
            }),
        ),
        record(
            "response_item",
            json!({
                "type": "function_call",
                "name": "sleep",
                "namespace": "clock",
                "arguments": "{\"duration_ms\": 2500}",
                "call_id": "call-1",
            }),
        ),
        record(
            "response_item",
            json!({
                "type": "function_call_output",
                "call_id": "call-1",
                "output": "Wall time: 2.5030 seconds\nSleep completed.",
            }),
        ),
        record("event_msg", json!({ "type": "task_complete", "turn_id": native })),
    ];
    let sessions = tempfile::tempdir().expect("a temp dir");
    let day = sessions.path().join("2026/12/23");
    std::fs::create_dir_all(&day).expect("the day's dir");
    let file = format!("rollout-2026-12-23T00-30-00-{THREAD}.jsonl");
    std::fs::write(day.join(file), rollout.join("\n") + "\n").expect("the rollout");
    let history = CodexParser::with_base_dir(sessions.path().to_owned())
        .read_events(THREAD, SEGMENT)
        .expect("the rollout reads")
        .into_iter()
        .find_map(|event| match event {
            AgentEvent::ItemUpsert { item } if item.id == id => Some(item),
            _ => None,
        })
        .expect("history has the same id");
    assert_eq!(live.status, history.status);
    let (ItemBody::ToolCall(live), ItemBody::ToolCall(history)) = (live.body, history.body) else {
        panic!("both are tool calls");
    };
    assert_eq!(live.name, history.name);
    assert_eq!(live.canonical, history.canonical);
    assert_eq!(live.input, history.input);
    assert_eq!(live.output, history.output);
}

#[tokio::test(start_paused = true)]
async fn a_sleep_woken_early_says_so_and_a_stopped_one_is_cancelled() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    item(&rig.fake, "item/started", &native, sleep("call-1", 20_000, None));
    item(
        &rig.fake,
        "item/completed",
        &native,
        sleep("call-1", 20_000, Some(2_808)),
    );
    item(&rig.fake, "item/started", &native, sleep("call-2", 20_000, None));
    let stopped = item_id(&native, "call-2");
    shown(&rig.host, &stopped).await;
    let woken = item_id(&native, "call-1");
    let log = rig.host.log();
    assert_eq!(closes(&log, &woken), vec![ItemStatus::Completed]);
    assert_eq!(
        tool_call(&log, &woken).output.as_deref(),
        Some("Wall time: 2.8080 seconds\nSleep interrupted by new input.")
    );

    // Codex sends no end for a sleep the user stops.
    rig.driver.cancel(FENCE).await.expect("cancel");
    complete(&rig.fake, &native, "interrupted");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    let log = rig.host.log();
    assert_eq!(closes(&log, &stopped), vec![ItemStatus::Cancelled]);
    assert_eq!(tool_call(&log, &stopped).output, None);
    assert!(terminated(&rig.fake).is_empty(), "a sleep has no process");
}

// ---------------------------------------------------------------------------
// What history has no item for, or another one.
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_message_that_completes_blank_is_no_item_but_keeps_its_number() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    let reasoning = json!({ "type": "reasoning", "id": "rs-1", "summary": [], "content": [] });
    item(&rig.fake, "item/started", &native, reasoning.clone());
    item(&rig.fake, "item/completed", &native, reasoning);
    item(&rig.fake, "item/started", &native, agent_message("msg-1", ""));
    item(&rig.fake, "item/completed", &native, agent_message("msg-1", "\n"));
    // Never opened here: nothing to take back.
    item(&rig.fake, "item/completed", &native, agent_message("msg-2", " "));
    item(&rig.fake, "item/completed", &native, agent_message("msg-3", "Done."));
    until(&rig.host, "the reply", |log| {
        log.events.iter().any(|event| {
            matches!(event, AgentEvent::ItemUpsert { item }
                if matches!(&item.body, ItemBody::AssistantText { text } if text == "Done."))
        })
    })
    .await;
    let log = rig.host.log();
    let message = |ordinal| history_id(SEGMENT, THREAD, &native, HistoryRef::Message { ordinal });
    assert_eq!(closes(&log, &item_id(&native, "rs-1")), vec![ItemStatus::Retracted]);
    let shown: Vec<(u32, Vec<ItemStatus>)> = (0..5)
        .map(|ordinal| (ordinal, closes(&log, &message(ordinal))))
        .filter(|(_, closes)| closes.contains(&ItemStatus::Retracted))
        .collect();
    assert_eq!(shown.len(), 1, "{shown:?}");
    let blank = shown[0].0;
    // The blank messages counted: the reply's number is two further on.
    assert_eq!(closes(&log, &message(blank + 1)), Vec::new());
    assert_eq!(closes(&log, &message(blank + 2)), vec![ItemStatus::Completed]);
}

#[tokio::test(start_paused = true)]
async fn a_wait_is_the_capsule_history_has_and_a_childs_end_is_no_card() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    let wait = |status: &str| {
        json!({
            "type": "collabAgentToolCall",
            "id": "wait-1",
            "tool": "wait",
            "status": status,
            "senderThreadId": THREAD,
            "receiverThreadIds": [],
            "prompt": null,
            "model": null,
            "reasoningEffort": null,
            "agentsStates": {},
        })
    };
    item(&rig.fake, "item/started", &native, wait("inProgress"));
    let ended = json!({
        "type": "subAgentActivity",
        "id": "subagent-completed-1",
        "kind": "completed",
        "agentThreadId": "child-1",
        "agentPath": "/root/child",
        "model": null,
        "reasoningEffort": null,
    });
    item(&rig.fake, "item/started", &native, ended.clone());
    item(&rig.fake, "item/completed", &native, ended);
    item(&rig.fake, "item/completed", &native, wait("completed"));
    let id = item_id(&native, "wait-1");
    until(&rig.host, "the wait's end", |log| !closes(log, &id).is_empty()).await;
    let log = rig.host.log();
    let call = tool_call(&log, &id);
    assert_eq!(call.name, "collab_agent");
    assert_eq!(
        call.input,
        Some(json!({
            "senderThreadId": "",
            "receiverThreadIds": [],
            "agentsStates": {},
            "status": "completed",
            "__codegCollabOp": "wait",
        }))
    );
    assert_eq!(call.output, None);
    assert!(upserted(&log, &item_id(&native, "subagent-completed-1")).is_none());
}

// ---------------------------------------------------------------------------
// Turn ends.
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_retry_retracts_the_draft_and_shows_progress() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    item(&rig.fake, "item/started", &native, agent_message("msg-1", ""));
    rig.fake.notify(
        "item/agentMessage/delta",
        json!({ "threadId": THREAD, "turnId": native, "itemId": "msg-1", "delta": "Hel" }),
    );
    rig.fake.notify(
        "error",
        json!({
            "error": { "message": "Reconnecting... 1/5", "codexErrorInfo": null },
            "willRetry": true,
            "threadId": THREAD,
            "turnId": native,
        }),
    );
    let draft = history_id(SEGMENT, THREAD, &native, HistoryRef::Message { ordinal: 1 });
    until(&rig.host, "the retraction", |log| {
        closes(log, &draft).contains(&ItemStatus::Retracted)
    })
    .await;
    until(&rig.host, "the retry status", |log| patched(log, retrying)).await;
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    let log = rig.host.log();
    assert!(patched(&log, retry_cleared), "{:#?}", log.events);
    assert_eq!(ends(&log)[0].stop_reason, StopReason::EndTurn);
}

/// Codex neither completes nor writes down what a stop or a failure cuts off:
/// what was shown of it stays. What says nothing yet goes.
#[tokio::test(start_paused = true)]
async fn what_a_stopped_or_failed_turn_was_saying_stays() {
    for (status, kept) in [
        ("interrupted", ItemStatus::Cancelled),
        ("failed", ItemStatus::Failed),
        // Codex has completed all that a turn like this one keeps.
        ("completed", ItemStatus::Retracted),
    ] {
        let rig = session(plain).await;
        let native = running(&rig).await;
        let delta = |method: &str, id: &str, text: &str| {
            rig.fake.notify(
                method,
                json!({
                    "threadId": THREAD,
                    "turnId": native,
                    "itemId": id,
                    "contentIndex": 0,
                    "delta": text,
                }),
            );
        };
        for id in ["rs-1", "rs-2"] {
            let reasoning = json!({ "type": "reasoning", "id": id, "summary": [], "content": [] });
            item(&rig.fake, "item/started", &native, reasoning);
        }
        delta("item/reasoning/textDelta", "rs-1", "The tests");
        item(&rig.fake, "item/started", &native, agent_message("msg-1", ""));
        delta("item/agentMessage/delta", "msg-1", "They pass, and");
        let mut ended = turn(&native, status);
        if status == "failed" {
            ended["error"] = json!({ "message": "Internal server error", "codexErrorInfo": null });
        }
        rig.fake
            .notify("turn/completed", json!({ "threadId": THREAD, "turn": ended }));
        until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
        let log = rig.host.log();
        let reply = history_id(SEGMENT, THREAD, &native, HistoryRef::Message { ordinal: 1 });
        for (id, closed) in [
            (reply, kept),
            (item_id(&native, "rs-1"), kept),
            (item_id(&native, "rs-2"), ItemStatus::Retracted),
        ] {
            assert_eq!(closes(&log, &id), [closed], "{status}: {id}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_system_error_ends_the_turn_without_a_completion() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    item(&rig.fake, "item/started", &native, command("call-1", "inProgress"));
    rig.fake.notify(
        "thread/status/changed",
        json!({ "threadId": THREAD, "status": { "type": "systemError" } }),
    );
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    let log = rig.host.log();
    let ends = ends(&log);
    let end = &ends[0];
    assert_eq!(end.stop_reason, StopReason::Error);
    assert!(end.failure.is_some());
    // The running command closed with it.
    let tool = item_id(&native, "call-1");
    assert!(closes(&log, &tool).contains(&ItemStatus::Failed), "{:#?}", log.events);
}

fn idle(fake: &FakeCodex) {
    fake.notify(
        "thread/status/changed",
        json!({ "threadId": THREAD, "status": { "type": "idle" } }),
    );
}

/// `thread/turns/list` answered with `turns`.
fn turns_listed(turns: Value) -> impl Fn(&FakeCodex, &Value) -> bool + Send + Sync + 'static {
    move |fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "thread/turns/list" {
            return false;
        }
        fake.respond(frame, json!({ "data": turns, "nextCursor": null }));
        true
    }
}

/// The end comes in a form Codeg can't read, and the thread goes idle: what
/// Codex has of the turn ends it.
#[tokio::test(start_paused = true)]
async fn idle_with_an_open_turn_resyncs() {
    let rig = session(turns_listed(json!([turn(&native_of("op-1"), "completed")]))).await;
    let native = running(&rig).await;
    item(&rig.fake, "item/started", &native, command("call-1", "inProgress"));
    rig.fake.notify(
        "turn/completed",
        json!({ "threadId": THREAD, "turn": { "status": "completed" } }),
    );
    idle(&rig.fake);
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    let log = rig.host.log();
    let ends = ends(&log);
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].turn, turn_ref("t1"));
    assert_eq!(ends[0].stop_reason, StopReason::EndTurn);
    // What it left open closed with it.
    assert!(!closes(&log, &item_id(&native, "call-1")).is_empty(), "{:#?}", log.events);
}

#[tokio::test(start_paused = true)]
async fn idle_before_completed_changes_nothing() {
    let rig = session(turns_listed(json!([turn(&native_of("op-1"), "interrupted")]))).await;
    let native = running(&rig).await;
    idle(&rig.fake);
    caught_up().await;
    tokio::time::sleep(IDLE_GRACE / 2).await;
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    tokio::time::sleep(IDLE_GRACE * 2).await;
    caught_up().await;
    let ends = ends(&rig.host.log());
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].stop_reason, StopReason::EndTurn);
    assert!(rig.fake.requests("thread/turns/list").is_empty(), "nothing to ask");
}

/// Neither a read that fails nor one that doesn't name the turn says it is
/// over, nor does Codex saying it runs.
#[tokio::test(start_paused = true)]
async fn a_failed_read_leaves_the_turn_open() {
    let asked = AtomicUsize::new(0);
    let rig = session(move |fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "thread/turns/list" {
            return false;
        }
        match asked.fetch_add(1, Ordering::Relaxed) {
            0 => fake.respond_error(frame, -32_603, "the rollout can't be read"),
            1 => fake.respond(frame, json!({ "data": [], "nextCursor": null })),
            _ => {
                let running = turn(&native_of("op-1"), "inProgress");
                fake.respond(frame, json!({ "data": [running], "nextCursor": null }));
            }
        }
        true
    })
    .await;
    let native = running(&rig).await;
    for count in 1..=3 {
        idle(&rig.fake);
        sent(&rig.fake, "thread/turns/list", count).await;
        caught_up().await;
        assert!(ends(&rig.host.log()).is_empty(), "look-up {count} ended the turn");
    }
    // Its own end still does.
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    assert_eq!(ends(&rig.host.log())[0].stop_reason, StopReason::EndTurn);
}

/// The goal goes on with a turn of its own right after the idle one: only the
/// turn that was open then is looked up, and ended.
#[tokio::test(start_paused = true)]
async fn a_newer_turn_is_never_closed() {
    let listed = json!([turn("goal-1", "completed"), turn(&native_of("op-1"), "completed")]);
    let rig = session(turns_listed(listed)).await;
    running(&rig).await;
    idle(&rig.fake);
    rig.fake.notify(
        "turn/started",
        json!({ "threadId": THREAD, "turn": turn("goal-1", "inProgress") }),
    );
    until(&rig.host, "the first turn's end", |log| !ends(log).is_empty()).await;
    tokio::time::sleep(IDLE_GRACE * 2).await;
    caught_up().await;
    let ended = ends(&rig.host.log());
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0].turn, turn_ref("t1"));
    complete(&rig.fake, "goal-1", "completed");
    until(&rig.host, "the newer turn's end", |log| ends(log).len() == 2).await;
}

/// Codex goes idle right before the end of the turn it ran last: that one ends
/// by itself, and the one before it, whose end got lost, is still found.
#[tokio::test(start_paused = true)]
async fn an_end_lost_before_a_newer_turn_is_looked_up_too() {
    let listed = json!([turn("goal-1", "completed"), turn(&native_of("op-1"), "completed")]);
    let rig = session(turns_listed(listed)).await;
    running(&rig).await;
    rig.fake.notify(
        "turn/started",
        json!({ "threadId": THREAD, "turn": turn("goal-1", "inProgress") }),
    );
    idle(&rig.fake);
    complete(&rig.fake, "goal-1", "completed");
    until(&rig.host, "both ends", |log| ends(log).len() == 2).await;
    tokio::time::sleep(IDLE_GRACE * 2).await;
    caught_up().await;
    let ended = ends(&rig.host.log());
    assert_eq!(ended.len(), 2, "{ended:?}");
    assert_eq!(ended[1].turn, turn_ref("t1"));
}

/// A stop Codex hasn't answered is the host's to judge.
#[tokio::test(start_paused = true)]
async fn a_turn_being_stopped_is_not_looked_up() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        let completed = json!([turn(&native_of("op-1"), "completed")]);
        frame["method"] == "turn/interrupt" || turns_listed(completed)(fake, frame)
    })
    .await;
    running(&rig).await;
    idle(&rig.fake);
    caught_up().await;
    rig.driver.cancel(FENCE).await.expect("cancel");
    sent(&rig.fake, "turn/interrupt", 1).await;
    tokio::time::sleep(IDLE_GRACE * 2).await;
    caught_up().await;
    assert!(ends(&rig.host.log()).is_empty());
    assert!(rig.fake.requests("thread/turns/list").is_empty());
}

/// A reply the output token limit cut off fails the turn: the transcript says why
/// once, under the id history gives it.
#[tokio::test(start_paused = true)]
async fn a_failed_turn_says_why_in_the_transcript() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    item(&rig.fake, "item/started", &native, agent_message("msg-1", ""));
    item(
        &rig.fake,
        "item/completed",
        &native,
        agent_message("msg-1", "The answer so far is"),
    );
    let message = "Incomplete response returned, reason: max_output_tokens";
    let mut failed = turn(&native, "failed");
    failed["error"] = json!({ "message": message, "codexErrorInfo": "other" });
    for _ in 0..2 {
        rig.fake
            .notify("turn/completed", json!({ "threadId": THREAD, "turn": failed }));
    }
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
    let log = rig.host.log();
    let errors: Vec<&Item> = log
        .events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ItemUpsert { item } if matches!(item.body, ItemBody::Error { .. }) => {
                Some(item)
            }
            _ => None,
        })
        .collect();
    assert_eq!(errors.len(), 1, "{:#?}", log.events);
    assert_eq!(errors[0].id, item_id(&native, "turn-error"));
    assert_eq!(errors[0].turn_id, Some(TurnId::new("t1")));
    assert!(
        matches!(&errors[0].body, ItemBody::Error { failure } if failure.message == message),
        "{:?}",
        errors[0]
    );
    let ends = ends(&log);
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].stop_reason, StopReason::Error);
}

/// What Codex tells of the rate limit `bucket`, `model`'s own if there is one.
fn rate_limits(fake: &FakeCodex, bucket: &str, model: Option<&str>, primary: Value) {
    fake.notify(
        "account/rateLimits/updated",
        json!({ "rateLimits": {
            "limitId": bucket,
            "limitName": null,
            "normalModelSlug": model,
            "primary": primary,
            "secondary": null,
            "credits": null,
            "rateLimitReachedType": null,
        } }),
    );
}

/// A window used up until `resets_at` (Unix seconds).
fn used_up(resets_at: i64) -> Value {
    json!({ "usedPercent": 100.0, "windowDurationMins": 300, "resetsAt": resets_at })
}

/// `native` fails on a usage limit: the failure its turn ends with.
async fn limited(host: &FakeHost, fake: &FakeCodex, thread: &str, native: &str) -> Failure {
    let mut failed = turn(native, "failed");
    failed["error"] = json!({
        "message": "You've hit your usage limit. Try again later.",
        "codexErrorInfo": "usageLimitExceeded",
    });
    fake.notify(
        "turn/completed",
        json!({ "threadId": thread, "turn": failed }),
    );
    until(host, "the turn's end", |log| !ends(log).is_empty()).await;
    let failure = ends(&host.log()).remove(0).failure.expect("it failed");
    assert_eq!(failure.class, FailureClass::UsageLimit);
    failure
}

#[tokio::test(start_paused = true)]
async fn a_usage_limit_says_when_it_resets() {
    let now = chrono::Utc::now().timestamp();
    let ahead = now + 3_600;
    let own = LimitScope::Model {
        model_id: MODEL.to_owned(),
    };
    let account = LimitScope::Account;
    for (bucket, model, primary, reset, scope) in [
        ("codex", None, used_up(ahead), Some(ahead), &account),
        ("codex_fixture", Some(MODEL), used_up(ahead), Some(ahead), &own),
        // One that has reset since proves nothing, and with an API key there
        // are no windows.
        ("codex", None, used_up(now - 60), None, &account),
        ("codex", None, Value::Null, None, &account),
    ] {
        let rig = session(plain).await;
        let native = running(&rig).await;
        rate_limits(&rig.fake, bucket, model, primary.clone());
        let failure = limited(&rig.host, &rig.fake, THREAD, &native).await;
        let told = failure.reset_at.map(|at| at.timestamp());
        assert_eq!(told, reset, "{bucket}: {primary}");
        let hit = failure.limit.expect("a limit");
        assert_eq!(&hit.scope, scope, "{bucket}: {primary}");
    }
}

/// A message sent while the agent runs a turn of its own goes into that one,
/// which then ends as the message's: also when it does before the answer.
#[tokio::test(start_paused = true)]
async fn a_message_during_the_agents_own_turn_ends_with_it() {
    for ends_first in [false, true] {
        let held = Arc::new(Mutex::new(None::<Value>));
        let rig = session(holding_turn_start(held.clone())).await;
        rig.fake.notify(
            "turn/started",
            json!({ "threadId": THREAD, "turn": turn("wake-1", "inProgress") }),
        );
        until(&rig.host, "the agent turn", |log| {
            log.turns
                .iter()
                .any(|call| matches!(call, FakeTurnCall::AgentTurnStarted(_)))
        })
        .await;
        let driver = rig.driver.clone();
        let prompt =
            tokio::spawn(async move { driver.prompt(FENCE, dispatch("op-1", "t1")).await });
        sent(&rig.fake, "turn/start", 1).await;
        if ends_first {
            complete(&rig.fake, "wake-1", "completed");
            until(&rig.host, "the agent turn's end", |log| !ends(log).is_empty()).await;
        }
        let frame = lock(&held).clone().expect("turn/start");
        rig.fake
            .respond(&frame, json!({ "turn": turn("wake-1", "inProgress") }));
        assert_eq!(prompt.await.expect("the prompt task"), DispatchOutcome::Admitted);
        if !ends_first {
            complete(&rig.fake, "wake-1", "completed");
        }
        until(&rig.host, "the message's end", |log| {
            ends(log).iter().any(|end| end.turn == turn_ref("t1"))
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_repeated_completion_ends_the_turn_once() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    complete(&rig.fake, &native, "completed");
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
    assert_eq!(ends(&rig.host.log()).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn an_agent_turn_asks_the_controller_for_a_turn() {
    let rig = session(plain).await;
    rig.fake.notify(
        "turn/started",
        json!({ "threadId": THREAD, "turn": turn("wake-1", "inProgress") }),
    );
    item(&rig.fake, "item/completed", "wake-1", agent_message("msg-w", "Woke up."));
    complete(&rig.fake, "wake-1", "completed");
    until(&rig.host, "the agent turn's end", |log| !ends(log).is_empty()).await;
    let log = rig.host.log();
    let started = log
        .turns
        .iter()
        .find_map(|call| match call {
            FakeTurnCall::AgentTurnStarted(turn) => Some(turn.clone()),
            _ => None,
        })
        .expect("agent_turn_started");
    assert_eq!(ends(&log)[0].turn, started);
}

// ---------------------------------------------------------------------------
// Sub-agents, lost events, requests, close.
// ---------------------------------------------------------------------------

/// What sent the sub-agent `child-1` to work, as an item of the root's.
fn sub_agent() -> Value {
    json!({
        "type": "subAgentActivity",
        "id": "sa-1",
        "kind": "started",
        "agentThreadId": "child-1",
        "agentPath": null,
        "model": null,
        "reasoningEffort": null,
    })
}

#[tokio::test(start_paused = true)]
async fn a_child_thread_closing_unloads_it_and_keeps_the_session() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    item(&rig.fake, "item/started", &native, sub_agent());
    let card = item_id(&native, "sa-1");
    until(&rig.host, "the sub-agent card", |log| {
        log.events
            .iter()
            .any(|event| matches!(event, AgentEvent::ItemUpsert { item } if item.id == card))
    })
    .await;
    rig.fake.notify(
        "turn/started",
        json!({ "threadId": "child-1", "turn": turn("child-turn", "inProgress") }),
    );
    item_on(
        &rig.fake,
        "child-1",
        "item/completed",
        "child-turn",
        agent_message("child-msg", "Child reply."),
    );
    rig.fake
        .notify("thread/closed", json!({ "threadId": "child-1" }));
    until(&rig.host, "the child's reply", |log| {
        log.events.iter().any(|event| {
            matches!(event, AgentEvent::ItemUpsert { item }
                if item.parent_id.as_ref() == Some(&card)
                    && item.turn_id == Some(TurnId::new("t1")))
        })
    })
    .await;
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
    assert!(ends(&rig.host.log()).is_empty(), "a child's close ended the turn");
    // A closed thread runs nothing: the end of its turn never came.
    assert_eq!(closes(&rig.host.log(), &card), [ItemStatus::Completed]);
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    assert_eq!(ends(&rig.host.log())[0].stop_reason, StopReason::EndTurn);
    assert!(tasks(&rig.host.log()).is_empty());
}

/// Announce the sub-agent `child-1` in the turn `native` and start its turn
/// `child-turn`; the card its items hang under.
async fn running_child(rig: &Rig, native: &str) -> ItemId {
    item(&rig.fake, "item/started", native, sub_agent());
    let card = item_id(native, "sa-1");
    shown(&rig.host, &card).await;
    rig.fake.notify(
        "turn/started",
        json!({ "threadId": "child-1", "turn": turn("child-turn", "inProgress") }),
    );
    item_on(&rig.fake, "child-1", "item/started", "child-turn", command("cmd-1", "inProgress"));
    shown(&rig.host, &child_item("cmd-1")).await;
    card
}

fn child_item(native_id: &str) -> ItemId {
    history_id(SEGMENT, "child-1", "child-turn", HistoryRef::Other { native_id })
}

/// The turn `native` of `child-1` began.
fn child_starts(fake: &FakeCodex, native: &str) {
    fake.notify(
        "turn/started",
        json!({ "threadId": "child-1", "turn": turn(native, "inProgress") }),
    );
}

/// The turn `native` of `child-1` ended, after `took` ms.
fn child_ends(fake: &FakeCodex, native: &str, status: &str, took: i64) {
    let mut turn = turn(native, status);
    turn["durationMs"] = json!(took);
    fake.notify("turn/completed", json!({ "threadId": "child-1", "turn": turn }));
}

/// The state of the card `id`, and how long its sub-agent took.
fn card_of(log: &FakeHostLog, id: &ItemId) -> (ItemStatus, Option<u64>) {
    let card = upserted(log, id).expect("the card");
    match card.body {
        ItemBody::Subagent { duration_ms, .. } => (card.status, duration_ms),
        other => panic!("no card: {other:?}"),
    }
}

/// The call that sends a sub-agent to work returns at once: its card shows
/// what the sub-agent does.
#[tokio::test(start_paused = true)]
async fn a_sub_agents_card_is_open_while_it_works() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    let card = running_child(&rig, &native).await;
    item(&rig.fake, "item/completed", &native, sub_agent());
    caught_up().await;
    assert_eq!(card_of(&rig.host.log(), &card), (ItemStatus::InProgress, None));

    child_ends(&rig.fake, "child-turn", "completed", 4_207);
    caught_up().await;
    let done = (ItemStatus::Completed, Some(4_207));
    assert_eq!(card_of(&rig.host.log(), &card), done);

    // The root has it do more.
    child_starts(&rig.fake, "child-turn-2");
    caught_up().await;
    assert_eq!(card_of(&rig.host.log(), &card), (ItemStatus::InProgress, None));
    child_ends(&rig.fake, "child-turn-2", "failed", 3_842);
    caught_up().await;
    let failed = (ItemStatus::Failed, Some(4_207 + 3_842));
    assert_eq!(card_of(&rig.host.log(), &card), failed);
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    assert_eq!(card_of(&rig.host.log(), &card), failed);
    assert!(tasks(&rig.host.log()).is_empty());
}

/// Codex never waits for a sub-agent by itself: one still at work when the
/// turn ends is a task until it is done, and can be stopped.
#[tokio::test(start_paused = true)]
async fn a_sub_agent_that_outlives_the_turn_is_a_task() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    let card = running_child(&rig, &native).await;
    assert!(tasks(&rig.host.log()).is_empty(), "the turn shows it");
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    let log = rig.host.log();
    assert_eq!(tasks(&log), task("child-1", ItemStatus::InProgress));
    assert_eq!(card_of(&log, &card), (ItemStatus::InProgress, None));

    child_ends(&rig.fake, "child-turn", "completed", 4_207);
    caught_up().await;
    let log = rig.host.log();
    let mut expected = task("child-1", ItemStatus::Completed);
    assert_eq!(tasks(&log), expected);
    assert_eq!(card_of(&log, &card), (ItemStatus::Completed, Some(4_207)));

    // Another agent has it go on, with the root at rest: a new item, since
    // the closed one is over with its turn.
    child_starts(&rig.fake, "child-turn-2");
    caught_up().await;
    expected.extend(task("child-1", ItemStatus::InProgress));
    assert_eq!(tasks(&rig.host.log()), expected);

    let control = rig.driver.task_control().expect("task control");
    assert!(control.stop_task(FENCE, "child-1").await.expect("stopped"));
    let interrupt = params_of(&rig.fake, "turn/interrupt").await;
    assert_eq!(interrupt["threadId"], "child-1");
    assert_eq!(interrupt["turnId"], "child-turn-2");
    child_ends(&rig.fake, "child-turn-2", "interrupted", 100);
    caught_up().await;
    let log = rig.host.log();
    expected[1].1 = ItemStatus::Cancelled;
    assert_eq!(tasks(&log), expected);
    assert_eq!(card_of(&log, &card).0, ItemStatus::Cancelled);
}

/// The sub-agent `child-1` of the turn `native` works and asks for an
/// approval, as the server request 7.
async fn asking_child(rig: &Rig, native: &str) -> Request {
    running_child(rig, native).await;
    approval_on(&rig.fake, 7, "child-1", "child-turn", "cmd-1");
    until(&rig.host, "the approval", |log| !log.opened.is_empty()).await;
    rig.host.log().opened[0].clone()
}

/// Codex leaves it working when the root's turn ends: it still waits.
#[tokio::test(start_paused = true)]
async fn a_sub_agents_approval_outlives_the_turn() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    let request = asking_child(&rig, &native).await;
    assert!(request.outlives_turn, "the host keeps it as well");
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    caught_up().await;
    assert!(rig.host.log().withdrawn.is_empty());

    let allow = RequestAnswer::Option {
        option_id: "accept".to_owned(),
        feedback: None,
    };
    rig.driver
        .respond(FENCE, &request.request_id, allow)
        .await
        .expect("answered");
    let reply = reply_to(&rig.fake, 7).await;
    assert_eq!(reply["result"], json!({ "decision": "accept" }));
}

#[tokio::test(start_paused = true)]
async fn a_sub_agents_approval_goes_with_its_own_turn() {
    let resolved = json!({ "threadId": "child-1", "requestId": 7 });
    let over = json!({ "threadId": "child-1", "turn": turn("child-turn", "interrupted") });
    let closed = json!({ "threadId": "child-1" });
    for (method, params, cause) in [
        ("serverRequest/resolved", resolved, CancelCause::AgentWithdrew),
        ("turn/completed", over, CancelCause::TurnEnded),
        ("thread/closed", closed, CancelCause::TurnEnded),
    ] {
        let rig = session(plain).await;
        let native = running(&rig).await;
        let request = asking_child(&rig, &native).await;
        complete(&rig.fake, &native, "completed");
        until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
        // Another turn of its own is none of the request's business.
        child_ends(&rig.fake, "child-turn-0", "completed", 10);
        caught_up().await;
        assert!(rig.host.log().withdrawn.is_empty(), "{method}");

        rig.fake.notify(method, params);
        until(&rig.host, "the withdrawal", |log| !log.withdrawn.is_empty()).await;
        caught_up().await;
        assert_eq!(rig.host.log().withdrawn, [(request.request_id, cause)], "{method}");
    }
}

/// Codex refuses to say how `child-1` does.
fn refuses_to_read(fake: &FakeCodex, frame: &Value) -> bool {
    let refused = frame["method"] == "thread/read" && frame["params"]["threadId"] == "child-1";
    if refused {
        fake.respond_error(frame, -32_603, "not now");
    }
    refused
}

/// Frames of `child-1` get lost: one over the line limit.
async fn lose_frames(rig: &Rig) {
    let text = "x".repeat(8_000);
    rig.fake.send_line(format!(
        r#"{{"method":"item/plan/delta","params":{{"threadId":"child-1","delta":"{text}"}}}}"#
    ));
    sent(&rig.fake, "thread/turns/list", 1).await;
    caught_up().await;
}

/// Frames of a waiting sub-agent get lost, and Codex doesn't say that it
/// rests: it may wait still.
#[tokio::test(start_paused = true)]
async fn a_sub_agents_approval_stays_unless_codex_says_it_rests() {
    let config = TransportConfig {
        max_line_bytes: 4_096,
        ..TransportConfig::default()
    };
    let works = json!([turn("child-turn", "inProgress")]);
    for (turns, unread) in [(works, true), (json!([]), true), (json!([]), false)] {
        let listed = turns_listed(turns);
        let script: Arc<Script> = Arc::new(move |fake: &FakeCodex, frame: &Value| {
            unread && refuses_to_read(fake, frame) || listed(fake, frame)
        });
        let rig = opened(rig_with(config.clone(), launch(), script).await).await;
        let native = running(&rig).await;
        let request = asking_child(&rig, &native).await;
        let card = item_id(&native, "sa-1");
        lose_frames(&rig).await;
        let log = rig.host.log();
        if !unread {
            // At rest: its turn is over.
            assert_eq!(log.withdrawn, [(request.request_id, CancelCause::TurnEnded)]);
            assert_eq!(card_of(&log, &card).0, ItemStatus::Completed);
            continue;
        }
        assert!(log.withdrawn.is_empty(), "{:?}", log.withdrawn);
        assert_eq!(card_of(&log, &card).0, ItemStatus::InProgress);
        child_ends(&rig.fake, "child-turn", "completed", 10);
        caught_up().await;
        let withdrawn = [(request.request_id, CancelCause::TurnEnded)];
        assert_eq!(rig.host.log().withdrawn, withdrawn);
    }
}

/// Codeg missed that its turn began.
#[tokio::test(start_paused = true)]
async fn an_unloaded_sub_agent_asks_nothing() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    item(&rig.fake, "item/started", &native, sub_agent());
    shown(&rig.host, &item_id(&native, "sa-1")).await;
    approval_on(&rig.fake, 7, "child-1", "child-turn", "cmd-1");
    until(&rig.host, "the approval", |log| !log.opened.is_empty()).await;
    let request_id = rig.host.log().opened[0].request_id.clone();
    close_child(&rig);
    caught_up().await;
    let withdrawn = [(request_id, CancelCause::TurnEnded)];
    assert_eq!(rig.host.log().withdrawn, withdrawn);
}

/// Its end came in a form Codeg can't read: Codex is asked once it rests, or
/// failed.
#[tokio::test(start_paused = true)]
async fn a_sub_agent_whose_end_got_lost_is_looked_up() {
    for (thread, ended, status) in [
        ("idle", "completed", ItemStatus::Completed),
        ("systemError", "failed", ItemStatus::Failed),
    ] {
        let mut over = turn("child-turn", ended);
        over["durationMs"] = json!(4_207);
        let rig = session(turns_listed(json!([over]))).await;
        let native = running(&rig).await;
        let card = running_child(&rig, &native).await;
        complete(&rig.fake, &native, "completed");
        until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
        assert_eq!(tasks(&rig.host.log()), task("child-1", ItemStatus::InProgress));

        rig.fake.notify(
            "thread/status/changed",
            json!({ "threadId": "child-1", "status": { "type": thread } }),
        );
        tokio::time::sleep(IDLE_GRACE * 2).await;
        caught_up().await;
        let log = rig.host.log();
        assert_eq!(tasks(&log), task("child-1", status), "{thread}");
        assert_eq!(card_of(&log, &card), (status, Some(4_207)), "{thread}");
        assert_eq!(rig.fake.requests("thread/turns/list").len(), 1, "{thread}");
    }
}

/// Codex refuses to stop what `child-1` runs: it has just ended.
fn refuses_to_stop(fake: &FakeCodex, frame: &Value) -> bool {
    let refused = frame["method"] == "turn/interrupt" && frame["params"]["threadId"] == "child-1";
    if refused {
        fake.respond_error(frame, -32_600, "no active turn to interrupt");
    }
    refused
}

/// Nothing was stopped, and it is shown as it ended: Codex is asked how.
#[tokio::test(start_paused = true)]
async fn a_refused_stop_of_a_sub_agent_says_so() {
    let mut over = turn("child-turn", "completed");
    over["durationMs"] = json!(4_207);
    let listed = turns_listed(json!([over]));
    let rig = session(move |fake: &FakeCodex, frame: &Value| {
        refuses_to_stop(fake, frame) || listed(fake, frame)
    })
    .await;
    let native = running(&rig).await;
    let card = running_child(&rig, &native).await;
    let look = json!({
        "type": "mcpToolCall",
        "id": "mcp-1",
        "server": "maps",
        "tool": "look",
        "status": "inProgress",
        "arguments": {},
    });
    item_on(&rig.fake, "child-1", "item/started", "child-turn", look);
    let look = child_item("mcp-1");
    shown(&rig.host, &look).await;
    let control = rig.driver.task_control().expect("task control");
    assert!(!control.stop_task(FENCE, "child-1").await.expect("answered"));
    let log = rig.host.log();
    assert_eq!(card_of(&log, &card), (ItemStatus::Completed, Some(4_207)));
    assert_eq!(closes(&log, &look), [ItemStatus::Completed]);
}

/// Codex can't tell how it ended, and unloads it: nobody stopped it.
#[tokio::test(start_paused = true)]
async fn a_sub_agent_whose_stop_was_refused_was_not_cancelled() {
    for everything in [false, true] {
        let rig = session(refuses_to_stop).await;
        let native = running(&rig).await;
        let card = running_child(&rig, &native).await;
        if everything {
            rig.driver.cancel(FENCE).await.expect("cancel");
        } else {
            let control = rig.driver.task_control().expect("task control");
            assert!(!control.stop_task(FENCE, "child-1").await.expect("answered"));
        }
        sent(&rig.fake, "thread/turns/list", 1).await;
        caught_up().await;
        assert_eq!(card_of(&rig.host.log(), &card).0, ItemStatus::InProgress);
        rig.fake
            .notify("thread/closed", json!({ "threadId": "child-1" }));
        caught_up().await;
        assert_eq!(card_of(&rig.host.log(), &card).0, ItemStatus::Completed);
    }
}

/// Codex says nothing to a stop of what `child-1` runs until the test does.
fn holds_interrupts(_: &FakeCodex, frame: &Value) -> bool {
    frame["method"] == "turn/interrupt" && frame["params"]["threadId"] == "child-1"
}

/// The interrupts of what `child-1` runs, once there are `count`.
async fn child_interrupts(rig: &Rig, count: usize) -> Vec<Value> {
    let of_child = || {
        let mut frames = rig.fake.requests("turn/interrupt");
        frames.retain(|frame| frame["params"]["threadId"] == "child-1");
        frames
    };
    until(&rig.host, "the interrupts", |_| of_child().len() >= count).await;
    caught_up().await;
    of_child()
}

/// Codex did what `interrupt` asks, or refuses to.
fn answer_interrupt(rig: &Rig, interrupt: &Value, did: bool) {
    if did {
        rig.fake.respond(interrupt, json!({}));
    } else {
        rig.fake
            .respond_error(interrupt, -32_600, "no active turn to interrupt");
    }
}

fn close_child(rig: &Rig) {
    rig.fake
        .notify("thread/closed", json!({ "threadId": "child-1" }));
}

/// The thread is unloaded before Codex says whether it stopped the turn: that
/// says how it ended.
#[tokio::test(start_paused = true)]
async fn an_unloaded_sub_agent_ended_as_the_answer_to_its_stop_says() {
    let failed = json!([turn("child-turn", "failed")]);
    for (did, turns, status) in [
        (true, json!([]), ItemStatus::Cancelled),
        (false, json!([]), ItemStatus::Completed),
        (false, failed, ItemStatus::Failed),
    ] {
        let listed = turns_listed(turns);
        let rig = session(move |fake: &FakeCodex, frame: &Value| {
            holds_interrupts(fake, frame) || listed(fake, frame)
        })
        .await;
        let native = running(&rig).await;
        let card = running_child(&rig, &native).await;
        rig.driver.cancel(FENCE).await.expect("cancel");
        let interrupts = child_interrupts(&rig, 1).await;
        close_child(&rig);
        caught_up().await;
        assert_eq!(card_of(&rig.host.log(), &card).0, ItemStatus::InProgress);

        answer_interrupt(&rig, &interrupts[0], did);
        caught_up().await;
        assert_eq!(card_of(&rig.host.log(), &card).0, status);
    }
}

/// The turn was done before the stop got to it: nothing of it was cancelled.
#[tokio::test(start_paused = true)]
async fn a_sub_agent_that_was_done_before_its_stop_was_not_cancelled() {
    let rig = session(holds_interrupts).await;
    let native = running(&rig).await;
    let card = running_child(&rig, &native).await;
    rig.driver.cancel(FENCE).await.expect("cancel");
    let interrupts = child_interrupts(&rig, 1).await;
    child_ends(&rig.fake, "child-turn", "completed", 4_207);
    caught_up().await;
    answer_interrupt(&rig, &interrupts[0], false);
    close_child(&rig);
    caught_up().await;
    let log = rig.host.log();
    assert_eq!(card_of(&log, &card), (ItemStatus::Completed, Some(4_207)));
    assert_eq!(closes(&log, &child_item("cmd-1")), [ItemStatus::Completed]);
}

/// "Stop everything" stops the turn and the task: that is one interrupt, whose
/// answer both get.
#[tokio::test(start_paused = true)]
async fn the_stops_of_a_sub_agents_turn_share_one_interrupt() {
    for did in [true, false] {
        let rig = session(holds_interrupts).await;
        let native = running(&rig).await;
        let card = running_child(&rig, &native).await;
        rig.driver.cancel(FENCE).await.expect("cancel");
        let control = rig.driver.task_control().expect("task control");
        let answering = async {
            let interrupts = child_interrupts(&rig, 1).await;
            assert_eq!(interrupts.len(), 1, "{interrupts:?}");
            answer_interrupt(&rig, &interrupts[0], did);
        };
        let (stopped, ()) = tokio::join!(control.stop_task(FENCE, "child-1"), answering);
        assert_eq!(stopped.expect("answered"), did);

        // Asked again: only what was refused is tried again.
        let answering = async {
            if !did {
                let interrupts = child_interrupts(&rig, 2).await;
                answer_interrupt(&rig, &interrupts[1], false);
            }
        };
        let (stopped, ()) = tokio::join!(control.stop_task(FENCE, "child-1"), answering);
        assert_eq!(stopped.expect("answered"), did);
        let sent = child_interrupts(&rig, 1).await.len();
        assert_eq!(sent, if did { 1 } else { 2 });

        close_child(&rig);
        caught_up().await;
        let status = if did {
            ItemStatus::Cancelled
        } else {
            ItemStatus::Completed
        };
        assert_eq!(card_of(&rig.host.log(), &card).0, status);
    }
}

/// Stopped, and unloaded before its end came.
#[tokio::test(start_paused = true)]
async fn a_stopped_sub_agent_that_is_unloaded_was_cancelled() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    let card = running_child(&rig, &native).await;
    let control = rig.driver.task_control().expect("task control");
    assert!(control.stop_task(FENCE, "child-1").await.expect("stopped"));
    rig.fake
        .notify("thread/closed", json!({ "threadId": "child-1" }));
    caught_up().await;
    assert_eq!(card_of(&rig.host.log(), &card).0, ItemStatus::Cancelled);
}

#[tokio::test(start_paused = true)]
async fn a_sub_agent_at_work_ends_with_the_session() {
    for (lost, status) in [(false, ItemStatus::Cancelled), (true, ItemStatus::Failed)] {
        let rig = session(plain).await;
        let native = running(&rig).await;
        let card = running_child(&rig, &native).await;
        complete(&rig.fake, &native, "completed");
        until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
        if lost {
            rig.fake.exit();
            exited_within(&rig.driver).await.expect("exited resolves");
        } else {
            rig.driver.close(FENCE).await.expect("closed");
        }
        let log = rig.host.log();
        assert_eq!(tasks(&log), task("child-1", status), "lost: {lost}");
        assert_eq!(card_of(&log, &card).0, status, "lost: {lost}");
    }
}

/// Codex 0.180.0 leaves the sub-agents of an interrupted turn working.
#[tokio::test(start_paused = true)]
async fn cancel_stops_the_sub_agents_and_their_commands() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    running_child(&rig, &native).await;
    // A dev server the sub-agent went on from, and what it waits for now.
    let server = model_command("cmd-0", "20", "inProgress", None);
    item_on(&rig.fake, "child-1", "item/started", "child-turn", server);
    token_usage_on(&rig.fake, "child-1", "child-turn");
    let shell = model_command("cmd-2", "21", "inProgress", None);
    item_on(&rig.fake, "child-1", "item/started", "child-turn", shell);
    shown(&rig.host, &child_item("cmd-2")).await;

    rig.driver.cancel(FENCE).await.expect("cancel");
    let mut stopped: Vec<(String, String)> = sent(&rig.fake, "turn/interrupt", 2)
        .await
        .iter()
        .map(|frame| {
            let field = |key: &str| frame["params"][key].as_str().unwrap_or_default().to_owned();
            (field("threadId"), field("turnId"))
        })
        .collect();
    stopped.sort();
    let mut expected = [
        (THREAD.to_owned(), native.clone()),
        ("child-1".to_owned(), "child-turn".to_owned()),
    ];
    expected.sort();
    assert_eq!(stopped, expected);
    sent(&rig.fake, TERMINATE_BACKGROUND, 1).await;

    complete_on(&rig.fake, "child-1", "child-turn", "interrupted");
    until(&rig.host, "the child's command", |log| {
        !closes(log, &child_item("cmd-2")).is_empty()
    })
    .await;
    let log = rig.host.log();
    assert_eq!(closes(&log, &child_item("cmd-2")), [ItemStatus::Cancelled]);
    assert_eq!(closes(&log, &child_item("cmd-0")), [ItemStatus::Completed]);
    assert!(error_items(&log).is_empty(), "a stop is no failure");
    assert!(
        !patched(&log, |patch| patch.context_usage.is_some()),
        "a sub-agent's tokens are not the session's"
    );
    let ended = rig.fake.requests(TERMINATE_BACKGROUND);
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0]["params"], json!({ "threadId": "child-1", "processId": "21" }));
}

#[tokio::test(start_paused = true)]
async fn a_sub_agent_that_starts_for_a_stopped_turn_is_stopped() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    running_child(&rig, &native).await;
    complete_on(&rig.fake, "child-1", "child-turn", "completed");
    until(&rig.host, "the child's end", |log| {
        !closes(log, &child_item("cmd-1")).is_empty()
    })
    .await;

    // It rests: only the root's turn is interrupted.
    rig.driver.cancel(FENCE).await.expect("cancel");
    let interrupts = sent(&rig.fake, "turn/interrupt", 1).await;
    assert_eq!(interrupts[0]["params"]["threadId"], THREAD);

    let started = |id: &str, root: &str| {
        let mut turn = turn(id, "inProgress");
        turn["rootTurnId"] = json!(root);
        json!({ "threadId": "child-1", "turn": turn })
    };
    // Another turn's work is left alone.
    rig.fake.notify("turn/started", started("child-turn-2", "another-turn"));
    rig.fake.notify("turn/started", started("child-turn-3", &native));
    let interrupts = sent(&rig.fake, "turn/interrupt", 2).await;
    assert_eq!(interrupts.len(), 2, "{interrupts:?}");
    assert_eq!(interrupts[1]["params"]["threadId"], "child-1");
    assert_eq!(interrupts[1]["params"]["turnId"], "child-turn-3");
}

/// The error items told, each time they were.
fn error_items(log: &FakeHostLog) -> Vec<Item> {
    log.events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ItemUpsert { item } if matches!(item.body, ItemBody::Error { .. }) => {
                Some(item.clone())
            }
            _ => None,
        })
        .collect()
}

/// `log` says once, under `card`, that the sub-agent's turn failed with
/// `message`, by the id history gives it, and the turn's command is closed.
fn assert_child_failed(log: &FakeHostLog, card: &ItemId, message: &str) {
    let errors = error_items(log);
    assert_eq!(errors.len(), 1, "{:#?}", log.events);
    assert_eq!(errors[0].id, child_item("turn-error"));
    assert_eq!(errors[0].parent_id.as_ref(), Some(card));
    assert_eq!(errors[0].turn_id, Some(TurnId::new("t1")));
    assert!(
        matches!(&errors[0].body, ItemBody::Error { failure } if failure.message == message),
        "{:?}",
        errors[0]
    );
    assert_eq!(closes(log, &child_item("cmd-1")), [ItemStatus::Failed]);
    assert!(ends(log).is_empty(), "a child's failure ended the turn");
}

#[tokio::test(start_paused = true)]
async fn a_childs_failed_turn_says_why_under_its_card() {
    let message = "Incomplete response returned, reason: max_output_tokens";
    let error = json!({ "message": message, "codexErrorInfo": "other" });
    for (error, said) in [(error, message), (Value::Null, "the turn failed")] {
        let rig = session(plain).await;
        let native = running(&rig).await;
        let card = running_child(&rig, &native).await;
        let mut failed = turn("child-turn", "failed");
        failed["error"] = error;
        for _ in 0..2 {
            rig.fake.notify(
                "turn/completed",
                json!({ "threadId": "child-1", "turn": failed }),
            );
        }
        shown(&rig.host, &child_item("turn-error")).await;
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
        assert_child_failed(&rig.host.log(), &card, said);
    }
}

/// The end that comes first may have no reason: the one that has it takes its
/// place, and stays.
#[tokio::test(start_paused = true)]
async fn a_childs_failure_gets_its_reason_later() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    running_child(&rig, &native).await;
    let reason = json!({ "message": "stream disconnected", "codexErrorInfo": "other" });
    for error in [Value::Null, reason, Value::Null] {
        let mut failed = turn("child-turn", "failed");
        failed["error"] = error;
        rig.fake.notify(
            "turn/completed",
            json!({ "threadId": "child-1", "turn": failed }),
        );
    }
    shown(&rig.host, &child_item("turn-error")).await;
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
    let log = rig.host.log();
    let said: Vec<_> = error_items(&log)
        .iter()
        .map(|item| match &item.body {
            ItemBody::Error { failure } => (item.id.clone(), failure.message.clone()),
            other => panic!("{other:?}"),
        })
        .collect();
    let id = child_item("turn-error");
    assert_eq!(
        said,
        [
            (id.clone(), "the turn failed".to_owned()),
            (id, "stream disconnected".to_owned()),
        ]
    );
}

/// The child's `turn/completed` was lost: the thread's list has its error.
#[tokio::test(start_paused = true)]
async fn a_childs_lost_failure_is_read_from_its_thread() {
    let config = TransportConfig {
        max_line_bytes: 4_096,
        ..TransportConfig::default()
    };
    let script: Arc<Script> = Arc::new(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "thread/turns/list" || frame["params"]["threadId"] != "child-1" {
            return false;
        }
        let mut failed = turn("child-turn", "failed");
        failed["error"] = json!({ "message": "stream disconnected", "codexErrorInfo": "other" });
        fake.respond(frame, json!({ "data": [failed], "nextCursor": null }));
        true
    });
    let rig = rig_with(config, launch(), script).await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    rig.driver
        .new_session(FENCE, open_session())
        .await
        .expect("new_session");
    let native = running(&rig).await;
    let card = running_child(&rig, &native).await;
    // Twice: a second loss reads the same end again.
    for reads in 1..=2 {
        let text = "x".repeat(8_000);
        rig.fake.send_line(format!(
            r#"{{"method":"turn/completed","params":{{"threadId":"child-1","text":"{text}"}}}}"#
        ));
        sent(&rig.fake, "thread/turns/list", reads).await;
        shown(&rig.host, &child_item("turn-error")).await;
    }
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
    assert_child_failed(&rig.host.log(), &card, "stream disconnected");
}

#[tokio::test(start_paused = true)]
async fn lost_events_resync_from_the_thread() {
    let config = TransportConfig {
        max_line_bytes: 4_096,
        ..TransportConfig::default()
    };
    let script: Arc<Script> = Arc::new(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] == "thread/goal/get" {
            fake.respond(frame, json!({ "goal": null }));
            return true;
        }
        if frame["method"] != "thread/turns/list" {
            return false;
        }
        let native = native_of("op-1");
        fake.respond(
            frame,
            json!({
                "data": [{
                    "id": native,
                    "status": "completed",
                    "items": [
                        user_message(&format!("user-{native}"), Some("op-1")),
                        agent_message("msg-1", "All green."),
                    ],
                }],
                "nextCursor": null,
            }),
        );
        true
    });
    let rig = rig_with(config, launch(), script).await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    rig.driver
        .new_session(FENCE, open_session())
        .await
        .expect("new_session");
    let native = running(&rig).await;
    goal_updated(&rig.fake, Some(&native), "active", 0);
    // Over the line limit, thread id first: the transport can tell whose.
    let delta = "x".repeat(8_000);
    let line = [
        r#"{"method":"item/agentMessage/delta","params":{"#.to_owned(),
        format!(r#""threadId":"{THREAD}","turnId":"{native}","itemId":"msg-1","#),
        format!(r#""delta":"{delta}"}}}}"#),
    ]
    .concat();
    rig.fake.send_line(line);
    sent(&rig.fake, "thread/read", 1).await;
    until(&rig.host, "the resynced end", |log| !ends(log).is_empty()).await;
    let log = rig.host.log();
    assert_eq!(ends(&log)[0].stop_reason, StopReason::EndTurn);
    assert!(says(&log, "All green."), "{:#?}", log.events);
    // So was the goal's end.
    let goal = goal_cards(&log).pop().expect("the goal's cards");
    assert_eq!(goal.1, "update_goal");
}

#[tokio::test(start_paused = true)]
async fn a_resolved_request_is_withdrawn_as_the_agents() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    approval(&rig.fake, 7, &native, "call-1");
    until(&rig.host, "the approval", |log| !log.opened.is_empty()).await;
    let request_id = rig.host.log().opened[0].request_id.clone();
    assert_eq!(rig.host.log().opened[0].turn_id, Some(TurnId::new("t1")));
    rig.fake.notify(
        "serverRequest/resolved",
        json!({ "threadId": THREAD, "requestId": 7 }),
    );
    until(&rig.host, "the withdrawal", |log| {
        log.withdrawn
            .contains(&(request_id.clone(), CancelCause::AgentWithdrew))
    })
    .await;
    match rig
        .driver
        .respond(FENCE, &request_id, RequestAnswer::Decline { feedback: None })
        .await
    {
        Err(DriverError::UnknownRequest(_)) => {}
        other => panic!("a withdrawn request took an answer: {other:?}"),
    }
}

/// Nobody answered in time: `cancel` would end the turn, though it is the only
/// refusal the request lists.
#[tokio::test(start_paused = true)]
async fn a_command_refused_once_is_declined_and_the_turn_goes_on() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    rig.fake.request(
        7,
        "item/commandExecution/requestApproval",
        json!({
            "threadId": THREAD,
            "turnId": native,
            "itemId": "call-1",
            "command": "cargo test",
            "availableDecisions": ["accept", "cancel"],
        }),
    );
    until(&rig.host, "the approval", |log| !log.opened.is_empty()).await;
    let request_id = rig.host.log().opened[0].request_id.clone();
    let refused = rig.driver.refuse_once(FENCE, &request_id, "Nobody was there.");
    refused.await.expect("refused");
    let reply = reply_to(&rig.fake, 7).await;
    assert_eq!(reply["result"], json!({ "decision": "decline" }));
    assert!(ends(&rig.host.log()).is_empty());
    let again = rig.driver.refuse_once(FENCE, &request_id, "Nobody was there.");
    assert!(matches!(again.await, Err(DriverError::UnknownRequest(_))));
}

/// It holds nothing up, and Codex is told nothing.
#[tokio::test(start_paused = true)]
async fn an_async_question_refused_once_only_goes() {
    let rig = session(plain).await;
    let request_id = ask_async_question(&rig).await.request_id;
    let refused = rig.driver.refuse_once(FENCE, &request_id, "Nobody was there.");
    refused.await.expect("its card goes");
    caught_up().await;
    assert!(rig.fake.requests("turn/steer").is_empty());
    assert_eq!(rig.fake.requests("turn/start").len(), 1);
    let late = RequestAnswer::Decline { feedback: None };
    let late = rig.driver.respond(FENCE, &request_id, late).await;
    assert!(matches!(late, Err(DriverError::UnknownRequest(_))));
}

#[tokio::test(start_paused = true)]
async fn a_request_codeg_does_not_show_is_declined_at_once() {
    let rig = session(plain).await;
    rig.fake.request(9, "item/unknownThing/request", json!({ "threadId": THREAD }));
    let reply = reply_to(&rig.fake, 9).await;
    assert!(reply.get("error").is_some(), "{reply}");
    assert!(rig.host.log().opened.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_declined_request_leaves_a_notice() {
    let rig = session(plain).await;
    running(&rig).await;
    for id in [9, 10] {
        rig.fake.request(id, "item/unknownThing/request", json!({ "threadId": THREAD }));
        reply_to(&rig.fake, id).await;
    }
    caught_up().await;
    let log = rig.host.log();
    let told: Vec<&Item> = log
        .events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ItemUpsert { item } if matches!(item.body, ItemBody::Notice { .. }) => {
                Some(item)
            }
            _ => None,
        })
        .collect();
    assert_eq!(told.len(), 1, "{told:#?}");
    assert_eq!(told[0].turn_id, Some(TurnId::new("t1")));
    let ItemBody::Notice { code, params, .. } = &told[0].body else {
        unreachable!("filtered");
    };
    assert_eq!(*code, Some(NoticeCode::RequestDeclined));
    assert_eq!(params["instance"], "codex");
    assert_eq!(params["name"], "item/unknownThing/request");
}

/// What a newer Codex sends is named once in the log; what Codeg knows and
/// has nothing to show for isn't.
#[tokio::test(start_paused = true)]
async fn an_unknown_frame_is_logged_once() {
    let heard = Heard::start();
    let rig = session(plain).await;
    let native = running(&rig).await;
    for _ in 0..2 {
        rig.fake
            .notify("thread/brandNew", json!({ "threadId": THREAD, "text": "private" }));
        // Of no thread: the app-server's own.
        rig.fake.notify("server/brandNew", json!({}));
        let hologram = json!({ "type": "hologram", "id": "h1" });
        item(&rig.fake, "item/started", &native, hologram);
        rig.fake
            .notify("thread/readState/changed", json!({ "threadId": THREAD }));
        rig.fake.notify("remoteControl/status/changed", json!({}));
    }
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    let mut names = heard.names();
    names.sort();
    assert_eq!(names, ["item hologram", "server/brandNew", "thread/brandNew"]);
}

/// A script that unsubscribes as Codex does: `unsubscribed`, then
/// `thread/closed`.
fn unsubscribes(fake: &FakeCodex, frame: &Value) -> bool {
    if frame["method"] != "thread/unsubscribe" {
        return false;
    }
    fake.respond(frame, json!({ "status": "unsubscribed" }));
    fake.notify("thread/closed", json!({ "threadId": THREAD }));
    true
}

#[tokio::test(start_paused = true)]
async fn close_declines_what_is_open_and_unsubscribes() {
    let rig = session(unsubscribes).await;
    let native = running(&rig).await;
    approval(&rig.fake, 7, &native, "call-1");
    until(&rig.host, "the approval", |log| !log.opened.is_empty()).await;
    let request_id = rig.host.log().opened[0].request_id.clone();

    rig.driver.close(FENCE).await.expect("closed");
    let declined = reply_to(&rig.fake, 7).await;
    assert!(declined.get("result").is_some(), "{declined}");
    assert_eq!(sent(&rig.fake, "thread/unsubscribe", 1).await.len(), 1);
    // The broker withdraws; the driver doesn't.
    assert!(rig.host.log().withdrawn.is_empty());
    let events = rig.host.log().events.len();
    complete(&rig.fake, &native, "completed");
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
    assert_eq!(rig.host.log().events.len(), events, "events after close");
    match rig
        .driver
        .respond(FENCE, &request_id, RequestAnswer::Decline { feedback: None })
        .await
    {
        Err(DriverError::Closed) => {}
        other => panic!("a closed session took an answer: {other:?}"),
    }
}

/// Codex works on in a thread nobody is subscribed to.
#[tokio::test(start_paused = true)]
async fn close_stops_what_still_runs_before_it_unsubscribes() {
    // An interrupt is answered once the turn is over.
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "turn/interrupt" {
            return listing(&[("call-1", "12")])(fake, frame) || unsubscribes(fake, frame);
        }
        let field = |key: &str| frame["params"][key].as_str().unwrap_or_default().to_owned();
        fake.respond(frame, json!({}));
        complete_on(fake, &field("threadId"), &field("turnId"), "interrupted");
        true
    })
    .await;
    let over = leave_running(&rig).await;
    sent(&rig.fake, LIST_BACKGROUND, 1).await;
    caught_up().await;
    let outcome = rig.driver.prompt(FENCE, dispatch("op-2", "t2")).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    let second = native_of("op-2");
    running_child(&rig, &second).await;
    let shell = model_command("call-2", "13", "inProgress", None);
    item(&rig.fake, "item/started", &second, shell);
    shown(&rig.host, &item_id(&second, "call-2")).await;

    let asked = Instant::now();
    rig.driver.close(FENCE).await.expect("closed");
    assert!(asked.elapsed() < Duration::from_secs(1), "it waited for the ends only");
    let mut stopped: Vec<Value> = rig
        .fake
        .requests("turn/interrupt")
        .into_iter()
        .map(|frame| frame["params"]["turnId"].clone())
        .collect();
    stopped.sort_by_key(|turn| turn.to_string());
    assert_eq!(stopped, [json!("child-turn"), json!(second)], "not {over}");
    // The command the turn waited for, and the one left in the background.
    let mut ended = terminated(&rig.fake);
    ended.sort_by_key(|process| process.to_string());
    assert_eq!(ended, [json!("12"), json!("13")]);
    let unsubscribed = index_of(&rig.fake, "thread/unsubscribe");
    let last = rig
        .fake
        .seen()
        .iter()
        .rposition(|frame| {
            let method = frame["method"].as_str().unwrap_or_default();
            matches!(method, "turn/interrupt" | TERMINATE_BACKGROUND)
        })
        .expect("it was stopped");
    assert!(last < unsubscribed);
    assert_eq!(tasks(&rig.host.log()), task("12", ItemStatus::Cancelled));
}

#[tokio::test(start_paused = true)]
async fn close_waits_only_so_long_for_a_turn_that_goes_on() {
    let rig = session(unsubscribes).await;
    running(&rig).await;
    let asked = Instant::now();
    rig.driver.close(FENCE).await.expect("closed");
    let waited = asked.elapsed();
    assert!(waited >= STOP_WAIT && waited < STOP_WAIT * 2, "{waited:?}");
    assert_eq!(count(&rig.fake, "thread/unsubscribe"), 1);
}

#[tokio::test(start_paused = true)]
async fn closing_a_resting_session_stops_nothing() {
    let rig = session(unsubscribes).await;
    let native = running(&rig).await;
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    rig.driver.close(FENCE).await.expect("closed");
    assert_eq!(count(&rig.fake, "turn/interrupt"), 0);
    assert!(terminated(&rig.fake).is_empty());
}

/// Codex lets nobody write a thread that is open somewhere, in another
/// process either.
#[tokio::test(start_paused = true)]
async fn close_returns_once_the_thread_is_free() {
    let close = |thread_closes: bool| async move {
        let rig = session(move |fake, frame| {
            if thread_closes {
                return unsubscribes(fake, frame);
            }
            let unsubscribe = frame["method"] == "thread/unsubscribe";
            if unsubscribe {
                fake.respond(frame, json!({ "status": "unsubscribed" }));
            }
            unsubscribe
        })
        .await;
        rig.fake.linger(Duration::from_secs(5));
        let asked = Instant::now();
        rig.driver.close(FENCE).await.expect("closed");
        asked.elapsed()
    };
    assert!(close(true).await < Duration::from_secs(1));
    // Never told that the thread closed: it does with its process.
    assert!(close(false).await >= Duration::from_secs(5));
}

// ---------------------------------------------------------------------------
// The process going away by itself (`exited`).
// ---------------------------------------------------------------------------

/// What `exited` resolved with within a minute (of the paused clock).
async fn exited_within(driver: &Arc<dyn AgentDriver>) -> Option<Failure> {
    tokio::time::timeout(Duration::from_secs(60), driver.exited(FENCE))
        .await
        .ok()
}

#[tokio::test(start_paused = true)]
async fn an_idle_session_hears_its_process_exit() {
    let rig = session(plain).await;
    rig.fake.exit();
    let failure = exited_within(&rig.driver).await.expect("exited resolves");
    assert_eq!(failure.class, FailureClass::Transport);
    assert!(failure.message.contains("exited"), "{failure:?}");
    // Asked again, it answers at once.
    let again = tokio::time::timeout(Duration::ZERO, rig.driver.exited(FENCE)).await;
    assert_eq!(again.ok(), Some(failure));
    // A stale fence never hears it.
    let stale = tokio::time::timeout(Duration::from_secs(60), rig.driver.exited(Fence(99)));
    assert!(stale.await.is_err());
}

#[tokio::test(start_paused = true)]
async fn an_exit_settles_the_running_turn_before_it_is_reported() {
    let rig = session(plain).await;
    let _native = running(&rig).await;
    rig.fake.exit();
    exited_within(&rig.driver).await.expect("exited resolves");
    // Delivered by the time `exited` resolved.
    let log = rig.host.log();
    let ends = ends(&log);
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0].turn, turn_ref("t1"));
    assert_eq!(ends[0].stop_reason, StopReason::Error);
    assert!(ends[0].failure.as_ref().is_some_and(Failure::is_process_exit));
}

#[tokio::test(start_paused = true)]
async fn a_late_thread_closed_after_a_resume_leaves_the_session_live() {
    // The unsubscribe before a resume with instructions is answered, and its
    // `thread/closed` comes only after the resume returned.
    let rig = rig(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "thread/unsubscribe" {
            return false;
        }
        fake.respond(frame, json!({ "status": "unsubscribed" }));
        true
    })
    .await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    let mut open = open_session();
    open.instructions = Some("Answer in French.".to_owned());
    let resume = ResumeSession {
        session_id: THREAD.to_owned(),
        store: None,
        open,
    };
    rig.driver
        .resume_session(FENCE, resume)
        .await
        .expect("resumed");
    assert_eq!(sent(&rig.fake, "thread/unsubscribe", 1).await.len(), 1);
    rig.fake
        .notify("thread/closed", json!({ "threadId": THREAD }));
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
    assert_eq!(exited_within(&rig.driver).await, None);
    // Still usable: a prompt runs and its turn ends as usual.
    let native = running(&rig).await;
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    assert_eq!(ends(&rig.host.log())[0].stop_reason, StopReason::EndTurn);
}

/// App-servers that answer like [`default_answer`], with a thread of its own
/// for each `thread/start`: several sessions share one.
struct Servers {
    spawner: Arc<ScriptedSpawner>,
    factory: CodexFactory,
    /// This many of them, the oldest, say nothing any more.
    silent: Arc<AtomicUsize>,
}

impl Servers {
    fn new(script: impl Fn(&FakeCodex, &Value) -> bool + Send + Sync + 'static) -> Self {
        let script = Arc::new(script);
        let threads = Arc::new(AtomicUsize::new(0));
        let started = AtomicUsize::new(0);
        let silent = Arc::new(AtomicUsize::new(0));
        let quiet = silent.clone();
        let spawner = ScriptedSpawner::new(move |fake: FakeCodex| {
            let server = started.fetch_add(1, Ordering::Relaxed);
            let mut frames = fake.frames();
            let (script, threads, quiet) = (script.clone(), threads.clone(), quiet.clone());
            tokio::spawn(async move {
                while let Some(frame) = frames.recv().await {
                    let silent = server < quiet.load(Ordering::Relaxed);
                    if silent || fake.handshake(&frame) || script(&fake, &frame) {
                        continue;
                    }
                    if frame["method"] != "thread/start" {
                        default_answer(&fake, &frame);
                        continue;
                    }
                    let thread = threads.fetch_add(1, Ordering::Relaxed) + 1;
                    let id = format!("thread-{thread}");
                    fake.respond(&frame, json!({ "thread": { "id": id }, "model": MODEL }));
                }
            });
        });
        let pool = CodexPool::with_spawner(PoolConfig::default(), spawner.clone());
        Self {
            spawner,
            factory: CodexFactory::new(pool),
            silent,
        }
    }

    /// Open a session; the first one's thread is [`THREAD`].
    async fn session(&self) -> (Arc<FakeHost>, Arc<dyn AgentDriver>) {
        let host = FakeHost::new(FENCE);
        let driver = create_driver(&self.factory, FENCE, launch(), host.context())
            .await
            .expect("the driver is created");
        driver.initialize(FENCE).await.expect("initialize");
        driver
            .new_session(FENCE, open_session())
            .await
            .expect("new_session");
        (host, driver)
    }
}

#[tokio::test(start_paused = true)]
async fn every_session_on_an_exited_pooled_process_hears_it() {
    let servers = Servers::new(plain);
    let sessions = [servers.session().await, servers.session().await];
    let spawned = servers.spawner.spawned();
    assert_eq!(spawned.len(), 1, "one shared app-server");
    spawned[0].exit();
    for (_, driver) in &sessions {
        let failure = exited_within(driver).await.expect("exited resolves");
        assert_eq!(failure.class, FailureClass::Transport);
    }
}

/// The one app-server of their account writes it.
#[tokio::test(start_paused = true)]
async fn the_conversations_of_one_account_read_the_same_error_output() {
    let servers = Servers::new(plain);
    let sessions = [servers.session().await, servers.session().await];
    assert_eq!(servers.spawner.spawned().len(), 1, "one shared app-server");
    let output = sessions
        .each_ref()
        .map(|(host, _)| error_output::of(&host.context().events).expect("it is shared"));
    output[0].push("stuck");
    assert_eq!(output[1].tail_since(0, 20, 1024).lines, ["stuck"]);
}

/// An update names no thread.
#[tokio::test(start_paused = true)]
async fn every_session_on_a_server_learns_of_a_rate_limit() {
    let servers = Servers::new(plain);
    let sessions = [servers.session().await, servers.session().await];
    let spawned = servers.spawner.spawned();
    assert_eq!(spawned.len(), 1, "one shared app-server");
    let ahead = chrono::Utc::now().timestamp() + 3_600;
    rate_limits(&spawned[0], "codex", None, used_up(ahead));
    let turns = [("op-1", "thread-1"), ("op-2", "thread-2")];
    for ((host, driver), (op_id, thread)) in sessions.iter().zip(turns) {
        let outcome = driver.prompt(FENCE, dispatch(op_id, "t1")).await;
        assert_eq!(outcome, DispatchOutcome::Accepted);
        let failure = limited(host, &spawned[0], thread, &native_of(op_id)).await;
        let told = failure.reset_at.map(|at| at.timestamp());
        assert_eq!(told, Some(ahead), "{thread}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_silent_server_is_retired_and_its_sessions_told() {
    let servers = Servers::new(plain);
    let (host, stopping) = servers.session().await;
    let (_, other) = servers.session().await;
    let outcome = stopping.prompt(FENCE, dispatch("op-1", "t1")).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    servers.silent.store(1, Ordering::Relaxed);
    let stopped = Instant::now();
    stopping.cancel(FENCE).await.expect("cancel");
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(stopping.stop_verdict(FENCE), StopVerdict::Wait, "shared");
    for driver in [&stopping, &other] {
        let failure = exited_within(driver).await.expect("exited resolves");
        assert_eq!(
            failure.message,
            "Codex stopped responding, so Codeg restarted it."
        );
        assert_eq!(failure.class, FailureClass::Transport);
        assert!(failure.retryable);
    }
    assert!(stopped.elapsed() < Duration::from_secs(17));
    assert_eq!(ends(&host.log())[0].stop_reason, StopReason::Error);
    // Whoever comes back gets a new server.
    stopping.close(FENCE).await.expect("closed");
    let (_, again) = servers.session().await;
    assert_eq!(servers.spawner.spawned().len(), 2);
    let outcome = again.prompt(FENCE, dispatch("op-2", "t2")).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
}

#[tokio::test(start_paused = true)]
async fn a_shared_healthy_server_keeps_the_turn_open() {
    // Codex answers an interrupt once the turn has ended: this one goes on.
    let servers = Servers::new(|_, frame| frame["method"] == "turn/interrupt");
    let (host, stopping) = servers.session().await;
    let (_, other) = servers.session().await;
    let outcome = stopping.prompt(FENCE, dispatch("op-1", "t1")).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    stopping.cancel(FENCE).await.expect("cancel");
    for _ in 0..12 {
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert_eq!(stopping.stop_verdict(FENCE), StopVerdict::Wait);
    }
    assert!(ends(&host.log()).is_empty());
    assert_eq!(exited_within(&other).await, None);

    // Alone on it, the session gets a new one.
    other.close(FENCE).await.expect("closed");
    assert_eq!(stopping.stop_verdict(FENCE), StopVerdict::Restart);
    let next = servers.session();
    tokio::pin!(next);
    let early = tokio::time::timeout(Duration::from_secs(1), &mut next).await;
    assert!(early.is_err(), "it waits until the old server is gone");
    stopping.close(FENCE).await.expect("the old server is gone");
    next.await;
    assert_eq!(servers.spawner.spawned().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_late_turn_start_answer_stays_with_its_own_turn() {
    let servers = Servers::new(|_, frame| frame["method"] == "turn/start");
    let (host, driver) = servers.session().await;
    let _other = servers.session().await;
    let fake = servers.spawner.spawned().remove(0);
    let prompt = |op_id: &'static str, turn_id: &'static str| {
        let driver = driver.clone();
        tokio::spawn(async move { driver.prompt(FENCE, dispatch(op_id, turn_id)).await })
    };
    let first = prompt("op-1", "t1");
    sent(&fake, "turn/start", 1).await;
    driver.cancel(FENCE).await.expect("cancel");
    assert_eq!(driver.stop_verdict(FENCE), StopVerdict::Wait);
    // The host gave the first one up and sends the next.
    let second = prompt("op-2", "t2");
    let starts = sent(&fake, "turn/start", 2).await;
    fake.respond(&starts[0], json!({ "turn": turn("n1", "inProgress") }));
    started(&fake, "n1", "op-1");
    let interrupts = sent(&fake, "turn/interrupt", 1).await;
    assert_eq!(interrupts[0]["params"]["turnId"], "n1");
    complete(&fake, "n1", "interrupted");
    fake.respond(&starts[1], json!({ "turn": turn("n2", "inProgress") }));
    started(&fake, "n2", "op-2");
    for prompted in [first, second] {
        let outcome = prompted.await.expect("prompted");
        assert_eq!(outcome, DispatchOutcome::Accepted);
    }
    // Every start and interrupt is answered.
    assert_eq!(driver.stop_verdict(FENCE), StopVerdict::Settle);
    complete(&fake, "n2", "completed");
    until(&host, "both ends", |log| ends(log).len() == 2).await;
    let ended: Vec<(TurnRef, StopReason)> = ends(&host.log())
        .into_iter()
        .map(|end| (end.turn, end.stop_reason))
        .collect();
    assert_eq!(
        ended,
        [
            (turn_ref("t1"), StopReason::Cancelled),
            (turn_ref("t2"), StopReason::EndTurn),
        ]
    );
    assert_eq!(fake.requests("turn/interrupt").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn close_never_resolves_exited() {
    let rig = session(unsubscribes).await;
    let waiting = {
        let driver = rig.driver.clone();
        tokio::spawn(async move { driver.exited(FENCE).await })
    };
    rig.driver.close(FENCE).await.expect("closed");
    // The thread closed, and the process ends after it.
    rig.fake.exit();
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert!(!waiting.is_finished());
    assert_eq!(exited_within(&rig.driver).await, None);
    waiting.abort();
}

#[tokio::test(start_paused = true)]
async fn token_usage_reports_the_context_window() {
    let rig = session(plain).await;
    let native = running(&rig).await;
    token_usage(&rig.fake, &native);
    let usage = ContextUsage {
        used: 4_000,
        size: 200_000,
    };
    until(&rig.host, "the context usage", |log| {
        patched(log, |patch| patch.context_usage == Some(usage))
    })
    .await;
}

/// The context window of the only model choice in the last options sent.
fn shown_window(log: &FakeHostLog) -> Option<u64> {
    let options = log.events.iter().rev().find_map(|event| match event {
        AgentEvent::SessionPatch { patch } => patch.options.clone(),
        _ => None,
    })?;
    let model = options.into_iter().find(|option| option.id == "model")?;
    match model.kind {
        OptionKind::Select { choices, .. } => choices.first()?.context_window,
        _ => None,
    }
}

#[tokio::test(start_paused = true)]
async fn token_usage_gives_the_turns_model_its_window() {
    let rig = session(|fake: &FakeCodex, frame: &Value| {
        if frame["method"] != "model/list" {
            return false;
        }
        let model = json!({
            "id": MODEL, "model": MODEL, "displayName": "Fixture", "description": "",
            "hidden": false, "supportedReasoningEfforts": [], "defaultReasoningEffort": null,
            "inputModalities": ["text"], "isDefault": true,
        });
        fake.respond(frame, json!({ "data": [model], "nextCursor": null }));
        true
    })
    .await;
    // The usage of a turn that ran before (a resume repeats it) is no
    // evidence of what this model has.
    token_usage(&rig.fake, "native-before");
    until(&rig.host, "the context usage", |log| {
        patched(log, |patch| patch.context_usage.is_some())
    })
    .await;
    assert_eq!(shown_window(&rig.host.log()), None);

    let native = running(&rig).await;
    token_usage(&rig.fake, &native);
    until(&rig.host, "the model's window", |log| {
        shown_window(log) == Some(200_000)
    })
    .await;
}

// ---------------------------------------------------------------------------
// The 0.179.0 recordings.
// ---------------------------------------------------------------------------

fn recording_dir(case: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/recordings/codex/0.179.0")
        .join(case)
}

/// What releases a segment: Codeg's request with this method, or its answer
/// to the server request with this id.
#[derive(Debug, Clone, PartialEq)]
enum Trigger {
    Request(String),
    Response(Value),
}

/// The server's lines that followed one client line of the recording.
#[derive(Debug, Clone)]
struct Segment {
    trigger: Trigger,
    /// The recorded request's id (its response is rewritten to Codeg's).
    recorded_id: Option<Value>,
    /// The recorded client line.
    recorded: Value,
    lines: Vec<Value>,
    used: bool,
}

fn segments(case: &str, file: &str) -> Vec<Segment> {
    let path = recording_dir(case).join(file);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let mut segments: Vec<Segment> = Vec::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let record: Value = serde_json::from_str(line).expect("a recorded line");
        let frame = record["line"].clone();
        if record["dir"] == "c2a" {
            let trigger = match (frame["method"].as_str(), frame.get("id")) {
                (Some(method), Some(_)) => Trigger::Request(method.to_owned()),
                (None, Some(id)) => Trigger::Response(id.clone()),
                // A client notification (`initialized`) releases nothing.
                _ => continue,
            };
            segments.push(Segment {
                trigger,
                recorded_id: frame.get("id").cloned(),
                recorded: frame,
                lines: Vec::new(),
                used: false,
            });
        } else if let Some(segment) = segments.last_mut() {
            segment.lines.push(frame);
        }
    }
    segments
}

/// An app-server that plays `segments` back: each Codeg request releases
/// the next unused segment recorded after a request of its method (the
/// response's id rewritten to Codeg's), each answer to a server request the
/// segment recorded after that answer. Anything else gets
/// [`default_answer`].
fn replay(segments: Vec<Segment>) -> Arc<ScriptedSpawner> {
    replay_fitting(segments, |_, _| true)
}

/// [`replay`], where a request releases only a segment whose recorded
/// request `fits` it (`fits(recorded, sent)`).
fn replay_fitting(segments: Vec<Segment>, fits: Fits) -> Arc<ScriptedSpawner> {
    let segments = Arc::new(Mutex::new(segments));
    ScriptedSpawner::new(move |fake: FakeCodex| {
        let mut frames = fake.frames();
        let segments = segments.clone();
        tokio::spawn(async move {
            while let Some(frame) = frames.recv().await {
                play(&fake, &segments, &frame, fits);
            }
        });
    })
}

type Fits = fn(&Value, &Value) -> bool;

fn play(fake: &FakeCodex, segments: &Mutex<Vec<Segment>>, frame: &Value, fits: Fits) {
    let trigger = match (frame["method"].as_str(), frame.get("id")) {
        (Some(method), Some(_)) => Trigger::Request(method.to_owned()),
        (None, Some(id)) => Trigger::Response(id.clone()),
        _ => return,
    };
    let found = {
        let mut segments = lock(segments);
        let at = segments.iter().position(|segment| {
            !segment.used && segment.trigger == trigger && fits(&segment.recorded, frame)
        });
        at.map(|at| {
            segments[at].used = true;
            segments[at].clone()
        })
    };
    let Some(segment) = found else {
        default_answer(fake, frame);
        return;
    };
    for mut line in segment.lines {
        let response = line.get("method").is_none() && line.get("id").is_some();
        let answers = matches!(trigger, Trigger::Request(_))
            && line.get("id") == segment.recorded_id.as_ref();
        if response && answers {
            line["id"] = frame["id"].clone();
        }
        fake.send(&line);
    }
}

async fn replayed(case: &str, file: &str) -> Rig {
    start_rig(replay(segments(case, file)), launch()).await
}

#[tokio::test(start_paused = true)]
async fn the_failure_recording_retries_then_fails_the_turn() {
    let rig = replayed("failure", "wire.ndjson").await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    rig.driver
        .new_session(FENCE, open_session())
        .await
        .expect("new_session");
    let outcome = rig.driver.prompt(FENCE, dispatch("op-1", "t1")).await;
    assert!(
        matches!(outcome, DispatchOutcome::Accepted | DispatchOutcome::Admitted),
        "{outcome:?}"
    );
    until(&rig.host, "the failed turn", |log| !ends(log).is_empty()).await;
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
    let log = rig.host.log();
    let ends = ends(&log);
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0].turn, turn_ref("t1"));
    assert_eq!(ends[0].stop_reason, StopReason::Error);
    let failure = ends[0].failure.as_ref().expect("a failure");
    assert!(failure.message.contains("404"), "{failure:?}");
    // Five reconnects showed as progress, cleared at the end.
    assert!(patched(&log, retrying), "{:#?}", log.events);
    assert!(patched(&log, retry_cleared), "{:#?}", log.events);
}

#[tokio::test(start_paused = true)]
async fn the_interrupted_stream_recording_cancels_the_turn() {
    let rig = replayed("interrupted-stream", "wire.ndjson").await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    rig.driver
        .new_session(FENCE, open_session())
        .await
        .expect("new_session");
    rig.driver.prompt(FENCE, dispatch("op-1", "t1")).await;
    until(&rig.host, "five deltas", |log| {
        log.events
            .iter()
            .filter(|event| matches!(event, AgentEvent::ItemAppendText { .. }))
            .count()
            >= 5
    })
    .await;
    rig.driver.cancel(FENCE).await.expect("cancel");
    sent(&rig.fake, "turn/interrupt", 1).await;
    until(&rig.host, "the cancelled turn", |log| !ends(log).is_empty()).await;
    let log = rig.host.log();
    assert_eq!(ends(&log).len(), 1);
    assert_eq!(ends(&log)[0].stop_reason, StopReason::Cancelled);
    // The reply so far stays.
    let replies: HashSet<&ItemId> = log
        .events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ItemUpsert { item }
                if matches!(item.body, ItemBody::AssistantText { .. }) =>
            {
                Some(&item.id)
            }
            _ => None,
        })
        .collect();
    let closed: Vec<ItemStatus> = replies.iter().flat_map(|id| closes(&log, id)).collect();
    assert_eq!(closed, [ItemStatus::Cancelled]);
}

/// Whether a recorded request and Codeg's define the same providers.
fn same_providers(recorded: &Value, sent: &Value) -> bool {
    let providers = |frame: &Value| {
        frame["params"]["config"]["model_providers"]
            .as_object()
            .map(|providers| providers.keys().cloned().collect::<Vec<_>>())
    };
    providers(recorded) == providers(sent)
}

#[tokio::test(start_paused = true)]
async fn the_provider_fallback_resume_defines_the_provider_and_never_names_one() {
    // The recording refused the resume that left the definition out
    // (`modelProviderNotConfigured`) and took the one that sent it; the
    // replay answers whichever of the two Codeg's request matches.
    let recorded = segments("provider-fallback-resume", "wire.ndjson");
    let spawner = replay_fitting(recorded, same_providers);
    let rig = start_rig(spawner, provider_launch()).await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    let resume = ResumeSession {
        session_id: "01a29868-a59c-7560-9a7c-2510d1b9bc6a".to_owned(),
        store: None,
        open: open_session(),
    };
    let resumed = rig.driver.resume_session(FENCE, resume).await;
    assert!(resumed.is_ok(), "{resumed:?}");
    let resumes = rig.fake.requests("thread/resume");
    assert_eq!(resumes.len(), 1, "{resumes:#?}");
    let params = &resumes[0]["params"];
    assert!(params.get("modelProvider").is_none(), "{params}");
    assert!(params["config"].get("model_provider").is_none(), "{params}");
    let codeg = &params["config"]["model_providers"]["codeg"];
    assert_eq!(codeg["base_url"], "https://gateway.example.com/v1");
    assert_eq!(codeg["wire_api"], "responses");
    // The process keeps its definitions too.
    assert!(rig
        .fake
        .spec()
        .args
        .iter()
        .any(|arg| arg.starts_with("model_providers.codeg.wire_api=")));
}

#[tokio::test(start_paused = true)]
async fn start_and_fork_define_the_launchs_providers() {
    let rig = rig_with(TransportConfig::default(), provider_launch(), Arc::new(plain)).await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    rig.driver
        .new_session(FENCE, open_session())
        .await
        .expect("new_session");
    let forking = rig.driver.forking().expect("forking");
    forking.fork(FENCE, None).await.expect("forked");
    for method in ["thread/start", "thread/fork"] {
        let params = params_of(&rig.fake, method).await;
        assert!(params.get("modelProvider").is_none(), "{method}: {params}");
        assert_eq!(
            params["config"]["model_providers"]["codeg"]["name"], "codeg",
            "{method}: {params}"
        );
    }
}

/// The recorded resume of conversation A, then its second turn.
async fn resumed_conversation() -> (Rig, String) {
    let rig = replayed("resume", "wire-convA-p2.ndjson").await;
    rig.driver.initialize(FENCE).await.expect("initialize");
    let thread = "01a2986b-90ec-7442-8804-b57fa3eb8846".to_owned();
    let resume = ResumeSession {
        session_id: thread.clone(),
        store: None,
        open: open_session(),
    };
    rig.driver
        .load_session(FENCE, resume)
        .await
        .expect("loaded");
    (rig, thread)
}

#[tokio::test(start_paused = true)]
async fn the_resume_recording_loads_and_runs_the_next_turn() {
    let (rig, _) = resumed_conversation().await;
    let resume = params_of(&rig.fake, "thread/resume").await;
    assert_eq!(resume["excludeTurns"], true);
    assert!(resume.get("modelProvider").is_none(), "{resume}");
    assert!(!rig.fake.requests("thread/turns/list").is_empty());
    let outcome = rig.driver.prompt(FENCE, dispatch("op-2", "t2")).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    until(&rig.host, "the second turn's end", |log| !ends(log).is_empty()).await;
    let log = rig.host.log();
    assert_eq!(ends(&log)[0].stop_reason, StopReason::EndTurn);
    assert!(says(&log, "KIWI-A"), "{:#?}", log.events);
}

/// A29: the live ids of the resumed conversation's second turn are the ids
/// the history parser gives the same items (passes once A29's
/// `CodexParser::read_events` is merged).
#[tokio::test(start_paused = true)]
async fn live_item_ids_are_the_history_ids() {
    let (rig, thread) = resumed_conversation().await;
    let from = rig.host.log().events.len();
    rig.driver.prompt(FENCE, dispatch("op-2", "t2")).await;
    until(&rig.host, "the second turn's end", |log| !ends(log).is_empty()).await;
    let live: HashSet<ItemId> = rig.host.log().events[from..]
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ItemUpsert { item }
                if matches!(
                    item.body,
                    ItemBody::UserMessage { .. }
                        | ItemBody::AssistantText { .. }
                        | ItemBody::ToolCall(_)
                ) && item.status != ItemStatus::Retracted =>
            {
                Some(item.id.clone())
            }
            _ => None,
        })
        .collect();
    assert!(!live.is_empty());
    let parser = CodexParser::with_base_dir(recording_dir("resume").join("transcript/sessions"));
    let history: HashSet<ItemId> = parser
        .read_events(&thread, SEGMENT)
        .expect("the recorded rollout reads")
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::ItemUpsert { item } => Some(item.id),
            _ => None,
        })
        .collect();
    let missing: Vec<&ItemId> = live.iter().filter(|id| !history.contains(id)).collect();
    assert!(missing.is_empty(), "live ids history doesn't give: {missing:?}\nhistory: {history:?}");
}

/// What is known of a usage limit is over with the first turn that goes
/// through.
#[tokio::test(start_paused = true)]
async fn a_turn_that_goes_through_ends_the_limit() {
    let binding = CredentialBinding::new("codex:limit-over");
    let launch = ResolvedLaunch {
        credential_binding: binding.clone(),
        ..launch()
    };
    let rig = opened(rig_with(TransportConfig::default(), launch, Arc::new(plain)).await).await;
    let hit = codex_limit_hit(&binding, OPENAI, &json!("usageLimitExceeded")).expect("a limit");
    usage_limits::record_hit(&binding, OPENAI, hit, None, None, &EventEmitter::Noop);
    let exhausted = || usage_limits::is_exhausted(&binding, OPENAI, None).is_exhausted();

    let native = running(&rig).await;
    assert!(exhausted());
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| !ends(log).is_empty()).await;
    assert!(!exhausted());
}

// ---------------------------------------------------------------------------
// The next prompt.
// ---------------------------------------------------------------------------

const SAMPLE: &str = "thread/sample";

/// A session somebody types into.
async fn typed_into(script: impl Fn(&FakeCodex, &Value) -> bool + Send + Sync + 'static) -> Rig {
    let open = OpenSession {
        suggest_prompts: true,
        ..open_session()
    };
    opened_with(rig(script).await, open).await
}

/// Answers every question about the next prompt with `text`.
fn predicts(text: &'static str) -> impl Fn(&FakeCodex, &Value) -> bool + Send + Sync + 'static {
    move |fake, frame| {
        let asked = frame["method"] == SAMPLE;
        if asked {
            fake.respond(frame, json!({ "responseId": "r1", "text": text }));
        }
        asked
    }
}

/// What the composer was offered (`None`: it was taken back), in order.
fn suggested(log: &FakeHostLog) -> Vec<Option<String>> {
    log.events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::SessionPatch { patch } => patch.prompt_suggestion.clone(),
            _ => None,
        })
        .collect()
}

/// Let everything that was started run to where it waits.
async fn quiet() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn the_next_prompt_is_offered_after_the_users_turn() {
    let rig = typed_into(predicts("Commit this")).await;
    let native = running(&rig).await;
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the suggestion", |log| !suggested(log).is_empty()).await;
    let offer = Some("Commit this".to_owned());
    assert_eq!(suggested(&rig.host.log()), std::slice::from_ref(&offer));
    assert_eq!(ends(&rig.host.log()).len(), 1, "after the turn's end");
    let asked = params_of(&rig.fake, SAMPLE).await;
    assert_eq!(asked["threadId"], THREAD);
    assert_eq!(asked["expectedTurnId"], native.as_str());

    // Codex says a second time that the turn is over: not asked again.
    complete(&rig.fake, &native, "completed");
    quiet().await;
    assert_eq!(count(&rig.fake, SAMPLE), 1);

    // The user says something: what was offered is taken back, also from a
    // composer it reached while their message was on its way.
    let outcome = rig.driver.prompt(FENCE, dispatch("op-2", "t2")).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    assert_eq!(suggested(&rig.host.log()), [offer, None]);
}

#[tokio::test(start_paused = true)]
async fn no_next_prompt_is_asked_for_where_nobody_types_or_a_turn_went_wrong() {
    let rig = session(predicts("Commit this")).await;
    let native = running(&rig).await;
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| ends(log).len() == 1).await;
    quiet().await;
    assert_eq!(count(&rig.fake, SAMPLE), 0, "nobody types into it");

    let rig = typed_into(predicts("Commit this")).await;
    let native = running(&rig).await;
    complete(&rig.fake, &native, "interrupted");
    until(&rig.host, "the stop", |log| ends(log).len() == 1).await;
    // One Codex began by itself.
    fake_turn(&rig.fake, "own");
    until(&rig.host, "its own turn's end", |log| ends(log).len() == 2).await;
    quiet().await;
    assert_eq!(count(&rig.fake, SAMPLE), 0);
}

#[tokio::test(start_paused = true)]
async fn no_next_prompt_is_asked_for_once_the_user_turned_that_off() {
    let launch = ResolvedLaunch {
        env_set: BTreeMap::from([(SUGGESTIONS_VAR.to_owned(), "false".to_owned())]),
        ..launch()
    };
    let script = Arc::new(predicts("Commit this"));
    let rig = rig_with(TransportConfig::default(), launch, script).await;
    let open = OpenSession {
        suggest_prompts: true,
        ..open_session()
    };
    let rig = opened_with(rig, open).await;
    let native = running(&rig).await;
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| ends(log).len() == 1).await;
    quiet().await;
    assert_eq!(count(&rig.fake, SAMPLE), 0);
}

/// The user's turn ended while a sub-agent waits for them: the next prompt is
/// asked for once the agent took its work in.
#[tokio::test(start_paused = true)]
async fn the_next_prompt_waits_for_a_sub_agent_that_asks() {
    let rig = typed_into(predicts("Commit this")).await;
    let native = running(&rig).await;
    asking_child(&rig, &native).await;
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the turn's end", |log| ends(log).len() == 1).await;
    quiet().await;
    assert_eq!(count(&rig.fake, SAMPLE), 0);
    child_ends(&rig.fake, "child-turn", "completed", 10);
    fake_turn(&rig.fake, "own");
    until(&rig.host, "the suggestion", |log| !suggested(log).is_empty()).await;
}

/// A turn nobody sent, from its start to its end.
fn fake_turn(fake: &FakeCodex, native: &str) {
    fake.notify(
        "turn/started",
        json!({ "threadId": THREAD, "turn": turn(native, "inProgress") }),
    );
    item(fake, "item/completed", native, agent_message("m-own", "Going on."));
    complete(fake, native, "completed");
}

#[tokio::test(start_paused = true)]
async fn a_late_or_useless_next_prompt_is_not_offered() {
    let rig = typed_into(|_, frame| frame["method"] == SAMPLE).await;
    let native = running(&rig).await;
    complete(&rig.fake, &native, "completed");
    let first = sent(&rig.fake, SAMPLE, 1).await.remove(0);
    // The user was faster.
    let outcome = rig.driver.prompt(FENCE, dispatch("op-2", "t2")).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    rig.fake.respond(&first, json!({ "text": "Commit this" }));
    quiet().await;
    complete(&rig.fake, &native_of("op-2"), "completed");
    let second = sent(&rig.fake, SAMPLE, 2).await.remove(1);
    rig.fake.respond(&second, json!({ "text": "NONE" }));
    quiet().await;
    let offered = suggested(&rig.host.log());
    assert!(offered.is_empty(), "{offered:?}");
}

#[tokio::test(start_paused = true)]
async fn a_fork_leaves_the_next_prompt_behind() {
    let rig = typed_into(predicts("Commit this")).await;
    let native = running(&rig).await;
    complete(&rig.fake, &native, "completed");
    until(&rig.host, "the suggestion", |log| !suggested(log).is_empty()).await;
    let forking = rig.driver.forking().expect("forking");
    forking.fork(FENCE, None).await.expect("forked");
    assert_eq!(suggested(&rig.host.log()), [Some("Commit this".to_owned()), None]);
}
