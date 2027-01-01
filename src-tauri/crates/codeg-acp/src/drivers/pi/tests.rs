//! The driver over recorded Pi processes (`tests/recordings/pi/…`): each
//! spawn is a [`testing::FakePi`] replaying a recording in lock-step with
//! the commands the driver writes ([`testing::replay`]), its session file a
//! copy of the recorded transcript in a temp dir. The timings recordings
//! can't show (a slow preflight, a stop during a compaction, a fork Pi
//! never wrote) run over a scripted Pi ([`scripted`]).

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{
    AgentEvent, AgentInstanceId, ApprovalSubject, CancelCause, CredentialBinding,
    DispatchOutcome, FailureClass, InitialOption, InitialOptionOutcome, ItemBody, ItemId,
    ItemStatus, McpDelivery, NoticeSeverity, OptionValue, QuestionReply, Request, RequestId,
    RequestPayload, ResolvedLaunch, StopReason, ToolApproval, TurnId,
};
use codeg_protocol::models::agent::AgentType;
use futures::FutureExt;
use serde_json::{json, Value};

use super::testing::{self, FakePi, Rewrite, ScriptedSpawner};
use super::*;
use crate::acp::provider_binding::OnlyProvider;
use crate::driver::{
    BrokerHandle, DispatchUpdate, EventSink, McpServer, OneShot, TrustDecision, TurnEnd,
    TurnHandle, TurnHold, TurnRef,
};
use crate::drivers::unknown::testing::Heard;
use crate::models::model_provider::ProviderProtocol;

const FENCE: Fence = Fence(7);
/// The transcript segment the tests open sessions in: not the default, so
/// every live ID shows it carries `OpenSession::segment`.
const SEG: &str = "s3";
/// How long a test waits for the driver to get somewhere.
const PATIENCE: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------
// A host recording every handle call.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Entry {
    Event(AgentEvent),
    AgentTurn,
    Update(DispatchUpdate),
    Steered,
    Ended(TurnEnd),
    Opened(Request),
    Withdrawn(RequestId, CancelCause),
}

#[derive(Default)]
struct Host {
    log: Mutex<Vec<Entry>>,
    agent_turns: Mutex<u32>,
}

impl Host {
    fn context(self: &Arc<Self>) -> DriverContext {
        DriverContext {
            events: self.clone(),
            turns: self.clone(),
            requests: self.clone(),
        }
    }

    fn log(&self) -> Vec<Entry> {
        lock(&self.log).clone()
    }

    fn push(&self, fence: Fence, entry: Entry) -> bool {
        assert_eq!(fence, FENCE, "a call without the driver's fence: {entry:?}");
        lock(&self.log).push(entry);
        true
    }

    fn events(&self) -> Vec<AgentEvent> {
        self.log()
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Event(event) => Some(event),
                _ => None,
            })
            .collect()
    }

    fn ends(&self) -> Vec<TurnEnd> {
        self.log()
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Ended(end) => Some(end),
                _ => None,
            })
            .collect()
    }

    fn end_of(&self, turn: &TurnRef) -> Option<TurnEnd> {
        self.ends().into_iter().find(|end| end.turn == *turn)
    }

    fn opened(&self) -> Vec<Request> {
        self.log()
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Opened(request) => Some(request),
                _ => None,
            })
            .collect()
    }

    fn withdrawn(&self) -> Vec<(RequestId, CancelCause)> {
        self.log()
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Withdrawn(request_id, cause) => Some((request_id, cause)),
                _ => None,
            })
            .collect()
    }

    /// The request opened as Pi's dialog `id`, once it is.
    async fn until_opened(&self, id: &str) -> Request {
        self.until(&format!("the request for dialog {id}"), |host| {
            host.opened()
                .iter()
                .any(|request| request.request_id.as_str() == id)
        })
        .await;
        self.opened()
            .into_iter()
            .find(|request| request.request_id.as_str() == id)
            .expect("checked")
    }

    async fn until(&self, what: &str, done: impl Fn(&Host) -> bool) {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        while !done(self) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "{what} never happened; log:\n{:#?}",
                self.log()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn until_ended(&self, turn: &TurnRef) -> TurnEnd {
        self.until(&format!("the end of {turn:?}"), |host| host.end_of(turn).is_some())
            .await;
        self.end_of(turn).expect("checked")
    }
}

impl EventSink for Host {
    fn emit(&self, fence: Fence, event: AgentEvent) -> bool {
        self.push(fence, Entry::Event(event))
    }
}

impl TurnHandle for Host {
    fn agent_turn_started(&self, fence: Fence) -> Option<TurnRef> {
        let mut count = lock(&self.agent_turns);
        *count += 1;
        let turn = TurnRef {
            turn_id: TurnId::new(format!("agent-turn-{count}")),
            attempt: 1,
        };
        drop(count);
        self.push(fence, Entry::AgentTurn);
        Some(turn)
    }

    fn dispatch_update(&self, fence: Fence, update: DispatchUpdate) {
        self.push(fence, Entry::Update(update));
    }

    fn steer_consumed(&self, fence: Fence, _op_id: &str) {
        self.push(fence, Entry::Steered);
    }

    fn turn_ended(&self, fence: Fence, end: TurnEnd) {
        self.push(fence, Entry::Ended(end));
    }

    fn set_hold(&self, _fence: Fence, _turn: &TurnRef, _hold: Option<TurnHold>) {}
}

impl BrokerHandle for Host {
    fn open(&self, fence: Fence, request: Request) -> bool {
        self.push(fence, Entry::Opened(request))
    }

    fn withdraw(&self, fence: Fence, request_id: &RequestId, cause: CancelCause) {
        self.push(fence, Entry::Withdrawn(request_id.clone(), cause));
    }
}

/// Item id → status after `events`, rebinds followed; no event may follow
/// a retraction.
fn reduce(events: &[AgentEvent]) -> BTreeMap<ItemId, ItemStatus> {
    let mut items = BTreeMap::new();
    let mut retracted = HashSet::new();
    for event in events {
        match event {
            AgentEvent::ItemUpsert { item } => {
                assert!(!retracted.contains(&item.id), "{} after its retraction", item.id);
                items.insert(item.id.clone(), item.status);
            }
            AgentEvent::ItemClose { item_id, status } => {
                assert!(!retracted.contains(item_id), "{item_id} after its retraction");
                if *status == ItemStatus::Retracted {
                    retracted.insert(item_id.clone());
                    items.remove(item_id);
                } else {
                    items.insert(item_id.clone(), *status);
                }
            }
            AgentEvent::ItemRebind { from, to } => {
                if let Some(status) = items.remove(from) {
                    items.insert(to.clone(), status);
                }
            }
            _ => {}
        }
    }
    items
}

fn is_compaction(body: &ItemBody) -> bool {
    matches!(body, ItemBody::Unmodelled { frame, .. } if frame == items::COMPACTION_FRAME)
}

/// The bodies last upserted, by (rebound) id; retracted items are gone.
fn bodies(events: &[AgentEvent]) -> BTreeMap<ItemId, ItemBody> {
    let mut bodies = BTreeMap::new();
    for event in events {
        match event {
            AgentEvent::ItemUpsert { item } => {
                bodies.insert(item.id.clone(), item.body.clone());
            }
            AgentEvent::ItemClose {
                item_id,
                status: ItemStatus::Retracted,
            } => {
                bodies.remove(item_id);
            }
            AgentEvent::ItemRebind { from, to } => {
                if let Some(body) = bodies.remove(from) {
                    bodies.insert(to.clone(), body);
                }
            }
            _ => {}
        }
    }
    bodies
}

/// The IDs upserted, in order, each once.
fn upserted(events: Vec<AgentEvent>) -> Vec<ItemId> {
    let mut seen = HashSet::new();
    events
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::ItemUpsert { item } => Some(item.id),
            _ => None,
        })
        .filter(|id| seen.insert(id.clone()))
        .collect()
}

fn notices(events: &[AgentEvent]) -> Vec<(NoticeSeverity, String)> {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ItemUpsert { item } => match &item.body {
                ItemBody::Notice { severity, text, .. } => Some((*severity, text.clone())),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Recordings.
// ---------------------------------------------------------------------------

fn recording(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/recordings/pi")
        .join(rel)
}

fn json_lines(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// The case's session file named `*_<session>.jsonl`.
fn transcript(case: &str, session: &str) -> PathBuf {
    let dir = recording(case).join("transcript");
    let suffix = format!("_{session}.jsonl");
    fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("{}: {error}", dir.display()))
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(&suffix))
        })
        .unwrap_or_else(|| panic!("no *{suffix} in {}", dir.display()))
}

fn launch(sessions: &Path) -> ResolvedLaunch {
    ResolvedLaunch {
        instance: AgentInstanceId::default_for(AgentType::Pi),
        program: PathBuf::from("pi"),
        args: vec![
            "--mode".into(),
            "rpc".into(),
            "--session-dir".into(),
            sessions.to_string_lossy().into_owned(),
        ],
        env_set: BTreeMap::new(),
        env_remove: Vec::new(),
        home: BTreeMap::new(),
        credential_binding: CredentialBinding::new("pi:fixture"),
        provider_binding: None,
    }
}

fn open_session(cwd: &Path) -> OpenSession {
    OpenSession {
        cwd: cwd.to_path_buf(),
        segment: SEG.to_owned(),
        mcp_servers: Vec::new(),
        initial_options: Vec::new(),
        instructions: None,
        trust: TrustDecision::NotAsked,
        one_shot: None,
        suggest_prompts: false,
    }
}

fn turn(id: &str) -> TurnRef {
    TurnRef {
        turn_id: TurnId::new(id),
        attempt: 1,
    }
}

fn dispatch(op_id: &str, turn: &TurnRef, text: &str) -> Dispatch {
    Dispatch {
        op_id: op_id.to_owned(),
        turn: turn.clone(),
        input: vec![PromptInputBlock::Text { text: text.into() }],
    }
}

/// What a recorded process is replayed as.
struct Case {
    case: &'static str,
    wire: &'static str,
    /// The recorded session whose file the process reads and writes.
    session: Option<&'static str>,
    /// For a resume: `get_state.sessionId` stays the recorded one.
    keep_id: bool,
    exit_at_end: bool,
}

impl Case {
    fn new(case: &'static str, session: &'static str) -> Self {
        Self {
            case,
            wire: "wire.ndjson",
            session: Some(session),
            keep_id: false,
            exit_at_end: false,
        }
    }
}

struct Rig {
    host: Arc<Host>,
    driver: Arc<dyn AgentDriver>,
    spawner: Arc<ScriptedSpawner>,
    dir: tempfile::TempDir,
}

impl Rig {
    async fn new(case: Case) -> Self {
        let dir = tempfile::tempdir().expect("a temp dir");
        let sessions = dir.path().join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let records = json_lines(&recording(case.case).join(case.wire));
        let source = case.session.map(|session| transcript(case.case, session));
        let keep = case.keep_id.then(|| case.session.unwrap_or_default().to_owned());
        let exit_at_end = case.exit_at_end;
        let target = sessions.clone();
        let spawner = ScriptedSpawner::new(move |pi: FakePi| {
            let minted = pi.arg("--session-id");
            let session_file = source.as_ref().map(|source| {
                let resumed = pi.arg("--session").map(PathBuf::from);
                match resumed.filter(|file| file.exists()) {
                    Some(file) => file,
                    None => testing::copy_session(source, &target, minted.as_deref()),
                }
            });
            testing::replay(
                pi,
                records.clone(),
                Rewrite {
                    session_file,
                    session_id: keep.clone(),
                    exit_at_end,
                },
            );
        });
        Self::with(dir, spawner).await
    }

    /// A rig over a scripted Pi; `script` may write session files into the
    /// rig's dir (its `sessions/` exists) first.
    async fn scripted(script: impl FnOnce(&Path) -> Script) -> Self {
        let dir = tempfile::tempdir().expect("a temp dir");
        fs::create_dir_all(dir.path().join("sessions")).unwrap();
        let spawner = scripted(script(dir.path()));
        Self::with(dir, spawner).await
    }

    async fn with(dir: tempfile::TempDir, spawner: Arc<ScriptedSpawner>) -> Self {
        let launch = launch(&dir.path().join("sessions"));
        Self::launched(dir, spawner, launch).await
    }

    async fn launched(
        dir: tempfile::TempDir,
        spawner: Arc<ScriptedSpawner>,
        launch: ResolvedLaunch,
    ) -> Self {
        let host = Arc::new(Host::default());
        let factory = PiFactory::with_spawner(spawner.clone(), dir.path().join("pi-extension"));
        let driver = crate::driver::create_driver(&factory, FENCE, launch, host.context())
            .await
            .expect("the driver keeps its declared capabilities");
        Self {
            host,
            driver,
            spawner,
            dir,
        }
    }

    fn cwd(&self) -> PathBuf {
        self.dir.path().to_path_buf()
    }

    fn sessions(&self) -> PathBuf {
        self.dir.path().join("sessions")
    }

    async fn new_session(&self) -> SessionOpened {
        self.driver
            .new_session(FENCE, open_session(&self.cwd()))
            .await
            .expect("new_session")
    }

    fn pi(&self, at: usize) -> FakePi {
        self.spawner.spawned()[at].clone()
    }

    fn commands(&self, at: usize) -> Vec<Value> {
        self.pi(at).seen()
    }

    fn kinds(&self, at: usize) -> Vec<String> {
        self.commands(at)
            .iter()
            .filter_map(|command| command["type"].as_str().map(str::to_owned))
            .collect()
    }

    async fn close(&self) {
        tokio::time::timeout(Duration::from_secs(30), self.driver.close(FENCE))
            .await
            .expect("close returns")
            .expect("close succeeds");
    }
}

// ---------------------------------------------------------------------------
// Dispatch and turn ends.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn repeated_prompts_are_accepted_and_each_turn_ends_once() {
    let rig = Rig::new(Case::new(
        "1.10.0/repeated-prompt",
        "6f4e0ae6-c52d-495e-9f28-39be4f3b4ec8",
    ))
    .await;
    let opened = rig.new_session().await;
    let minted = rig.pi(0).arg("--session-id").expect("a new session id");
    assert_eq!(opened.session_id, minted);
    assert!(opened.options.iter().any(|option| option.id == MODEL_OPTION));

    for (op, id) in [("op-1", "t1"), ("op-2", "t2")] {
        let turn = turn(id);
        let outcome = rig
            .driver
            .prompt(FENCE, dispatch(op, &turn, "Reply with exactly: ok"))
            .await;
        assert_eq!(outcome, DispatchOutcome::Accepted, "{op}");
        let end = rig.host.until_ended(&turn).await;
        assert_eq!(end.stop_reason, StopReason::EndTurn);
        assert!(end.failure.is_none());
    }
    rig.close().await;

    // One end per turn, no agent turn: both runs were Codeg's.
    assert_eq!(rig.host.ends().len(), 2);
    assert!(!rig
        .host
        .log()
        .iter()
        .any(|entry| matches!(entry, Entry::AgentTurn)));
    // Every prompt carried a streaming behavior.
    for command in rig.commands(0) {
        if command["type"] == "prompt" {
            assert_eq!(command["streamingBehavior"], "followUp", "{command}");
        }
    }
    // Every item ended bound to its entry, with the IDs history gives it.
    let live = reduce(&rig.host.events());
    let file = rig.sessions().read_dir().unwrap().next().unwrap().unwrap().path();
    let (session, history) = pi_session_events(&file, SEG);
    assert_eq!(session, minted);
    assert_eq!(live, reduce(&history));
}

#[tokio::test]
async fn a_failed_run_ends_its_turn_with_the_classified_failure() {
    let rig = Rig::new(Case::new(
        "1.10.0/failure",
        "5040f53b-9ceb-4a60-bde4-08d8e677179f",
    ))
    .await;
    rig.new_session().await;
    let t1 = turn("t1");
    let outcome = rig
        .driver
        .prompt(FENCE, dispatch("op-1", &t1, "Reply with exactly: x"))
        .await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    let end = rig.host.until_ended(&t1).await;
    assert_eq!(end.stop_reason, StopReason::Error);
    let failure = end.failure.expect("a failure");
    assert_eq!(failure.class, FailureClass::Auth);
    assert_eq!(failure.native_code.as_deref(), Some("401"));
    let errors: Vec<ItemId> = bodies(&rig.host.events())
        .into_iter()
        .filter(|(_, body)| matches!(body, ItemBody::Error { .. }))
        .map(|(id, _)| id)
        .collect();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].as_str().ends_with(":error"));
    rig.close().await;
}

#[tokio::test]
async fn cancel_clears_the_queue_then_aborts() {
    let rig = Rig::new(Case::new(
        "1.10.0/stop-during-tool",
        "4d27f94b-8c44-46b1-a350-2cb8d9c731ef",
    ))
    .await;
    rig.new_session().await;
    let t1 = turn("t1");
    let text = "Use the bash tool to run exactly this command: sleep 8; echo done. \
                Then reply with its output.";
    let outcome = rig.driver.prompt(FENCE, dispatch("op-1", &t1, text)).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    rig.host
        .until("the tool call", |host| {
            bodies(&host.events())
                .values()
                .any(|body| matches!(body, ItemBody::ToolCall(_)))
        })
        .await;
    rig.driver.cancel(FENCE).await.unwrap();
    let end = rig.host.until_ended(&t1).await;
    assert_eq!(end.stop_reason, StopReason::Cancelled);
    assert!(end.failure.is_none(), "a stop is never a failure");
    let kinds = rig.kinds(0);
    let clear = kinds.iter().position(|kind| kind == "clear_queue").unwrap();
    let abort = kinds.iter().position(|kind| kind == "abort").unwrap();
    assert!(clear < abort, "{kinds:?}");
    // The aborted tool failed ("Command aborted"); nothing is left open.
    let live = reduce(&rig.host.events());
    let calls: Vec<ItemStatus> = bodies(&rig.host.events())
        .into_iter()
        .filter(|(_, body)| matches!(body, ItemBody::ToolCall(_)))
        .filter_map(|(id, _)| live.get(&id).copied())
        .collect();
    assert_eq!(calls, [ItemStatus::Failed]);
    rig.close().await;
}

#[tokio::test]
async fn a_busy_refusal_is_rejected_and_a_cleared_queue_cancels_its_turns() {
    let rig = Rig::new(Case::new(
        "1.10.0/streaming-behavior",
        "e01c4a83-043e-448d-a927-dc94f59350f6",
    ))
    .await;
    rig.new_session().await;
    let (t1, t2, t3, t4) = (turn("t1"), turn("t2"), turn("t3"), turn("t4"));
    let idle = rig.driver.prompt(FENCE, dispatch("op-1", &t1, "Reply with exactly: idle")).await;
    assert_eq!(idle, DispatchOutcome::Accepted);
    rig.host.until_ended(&t1).await;
    let count = "Count from 1 to 300, one number per line, and nothing else.";
    let running = rig.driver.prompt(FENCE, dispatch("op-2", &t2, count)).await;
    assert_eq!(running, DispatchOutcome::Accepted);
    // The recorded refusal of a prompt without `streamingBehavior`.
    let refused = rig.driver.prompt(FENCE, dispatch("op-3", &t3, "Reply with exactly: late")).await;
    match refused {
        DispatchOutcome::Rejected { failure } => assert_eq!(failure.class, FailureClass::Request),
        other => panic!("expected a rejection, got {other:?}"),
    }
    let queued = rig
        .driver
        .prompt(FENCE, dispatch("op-4", &t4, "Reply with exactly: queued"))
        .await;
    assert_eq!(queued, DispatchOutcome::Admitted);
    let steering = rig.driver.steering().expect("steering: inject");
    let steered = steering
        .steer(FENCE, dispatch("op-5", &t2, "Reply with exactly: steered"))
        .await
        .unwrap();
    assert_eq!(steered, SteerOutcome::Injected);
    rig.driver.cancel(FENCE).await.unwrap();
    assert_eq!(rig.host.until_ended(&t4).await.stop_reason, StopReason::Cancelled);
    assert_eq!(rig.host.until_ended(&t2).await.stop_reason, StopReason::Cancelled);
    assert!(rig.host.end_of(&t3).is_none(), "a rejected prompt has no turn to end");
    let behaviors: Vec<String> = rig
        .commands(0)
        .iter()
        .filter(|command| command["type"] == "prompt")
        .map(|command| command["streamingBehavior"].as_str().unwrap_or("none").to_owned())
        .collect();
    assert_eq!(
        behaviors,
        ["followUp", "followUp", "followUp", "followUp", "steer"]
    );
    rig.close().await;
}

/// A `!cmd` is text like any other: RPC `prompt`, never RPC `bash` (Pi's
/// shell escape is its TUI's). The recorded run delivers another text: the
/// first user message of the run a prompt started is that prompt's.
#[tokio::test]
async fn a_bang_prompt_is_sent_as_a_prompt() {
    let rig = Rig::new(Case::new(
        "1.10.0/repeated-prompt",
        "6f4e0ae6-c52d-495e-9f28-39be4f3b4ec8",
    ))
    .await;
    rig.new_session().await;
    let t1 = turn("t1");
    let outcome = rig
        .driver
        .prompt(FENCE, dispatch("op-1", &t1, "!echo codeg-bash-ok"))
        .await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    assert_eq!(rig.host.until_ended(&t1).await.stop_reason, StopReason::EndTurn);
    rig.close().await;
    let kinds = rig.kinds(0);
    assert!(!kinds.iter().any(|kind| kind == "bash"), "{kinds:?}");
    let prompts: Vec<Value> = rig
        .commands(0)
        .into_iter()
        .filter(|command| command["type"] == "prompt")
        .collect();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0]["message"], "!echo codeg-bash-ok");
}

#[tokio::test]
async fn nothing_to_compact_is_a_notice_not_a_failure() {
    let rig = Rig::new(Case::new(
        "1.10.0/compact-nothing-to-compact",
        "9bac0a3e-790d-4eaf-9f8b-f64056896a55",
    ))
    .await;
    rig.new_session().await;
    let t1 = turn("t1");
    rig.driver.prompt(FENCE, dispatch("op-1", &t1, "Reply with exactly: one")).await;
    rig.host.until_ended(&t1).await;
    rig.driver.compacting().expect("compact").compact(FENCE).await.unwrap();
    rig.host
        .until("the nothing-to-compact notice", |host| {
            notices(&host.events()).iter().any(|(severity, text)| {
                *severity == NoticeSeverity::Info && text.contains("Nothing to compact")
            })
        })
        .await;
    // No compaction item stays behind.
    rig.host
        .until("the compaction item's retraction", |host| {
            !bodies(&host.events()).values().any(|body| {
                is_compaction(body)
            })
        })
        .await;
    rig.close().await;
}

// ---------------------------------------------------------------------------
// Shutdown.
// ---------------------------------------------------------------------------

/// A Pi that answers nothing, and takes its time to go once its stdin closed.
#[cfg(unix)]
struct SlowToGo {
    started: Arc<Notify>,
    /// Written as it goes.
    gone: PathBuf,
}

#[cfg(unix)]
impl PiSpawner for SlowToGo {
    fn spawn(
        &self,
        _spec: &LaunchSpec,
    ) -> std::io::Result<(Transport, mpsc::UnboundedReceiver<Inbound>)> {
        self.started.notify_one();
        Transport::spawn(&LaunchSpec {
            args: vec![
                "-c".to_owned(),
                "cat > /dev/null; sleep 0.2; : > \"$0\"".to_owned(),
                self.gone.to_string_lossy().into_owned(),
            ],
            ..LaunchSpec::new("/bin/sh")
        })
    }
}

/// A disconnect drops the open it comes during.
#[cfg(unix)]
#[tokio::test]
async fn close_waits_for_the_process_of_an_open_that_was_dropped() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let gone = dir.path().join("gone");
    let started = Arc::new(Notify::new());
    let spawner = Arc::new(SlowToGo {
        started: Arc::clone(&started),
        gone: gone.clone(),
    });
    let factory = PiFactory::with_spawner(spawner, dir.path().join("pi-extension"));
    let launch = launch(&dir.path().join("sessions"));
    let context = Arc::new(Host::default()).context();
    let driver = crate::driver::create_driver(&factory, FENCE, launch, context)
        .await
        .expect("the driver keeps its declared capabilities");
    tokio::select! {
        opened = driver.new_session(FENCE, open_session(dir.path())) => {
            panic!("nothing answered: {opened:?}")
        }
        () = started.notified() => {}
    }
    driver.close(FENCE).await.expect("close succeeds");
    assert!(gone.exists(), "its process has gone");
}

#[tokio::test]
async fn close_mid_stream_closes_stdin_once_and_goes_quiet() {
    let rig = Rig::new(Case::new(
        "1.10.0/shutdown-mid-stream",
        "c48ec8b1-c1c3-4fbe-a2f4-a398f33ff075",
    ))
    .await;
    rig.new_session().await;
    let t1 = turn("t1");
    let count = "Count from 1 to 300, one number per line, and nothing else.";
    let outcome = rig.driver.prompt(FENCE, dispatch("op-1", &t1, count)).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    rig.close().await;
    // The stop ended the turn before close returned, as a stop.
    let end = rig.host.end_of(&t1).expect("the turn ended within close");
    assert_eq!(end.stop_reason, StopReason::Cancelled);
    assert!(end.failure.is_none());
    // Nothing was sent to close it: stdin's end was the one trigger.
    let kinds = rig.kinds(0);
    assert!(!kinds.iter().any(|kind| kind == "abort"), "{kinds:?}");
    assert!(transport::SHUTDOWN_POLICY.terminate_grace.is_none());
    // Every item settled, none left open; and the driver is quiet now.
    let live = reduce(&rig.host.events());
    assert!(
        live.values()
            .all(|status| !matches!(status, ItemStatus::Pending | ItemStatus::InProgress)),
        "{live:?}"
    );
    let settled = rig.host.log().len();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(rig.host.log().len(), settled);
    match rig.driver.prompt(FENCE, dispatch("op-2", &turn("t2"), "again")).await {
        DispatchOutcome::Rejected { failure } => assert_eq!(failure.class, FailureClass::Transport),
        other => panic!("a closed driver took a prompt: {other:?}"),
    }
}

#[tokio::test]
async fn a_stale_fence_is_rejected_without_a_write() {
    let rig = Rig::new(Case::new(
        "1.10.0/repeated-prompt",
        "6f4e0ae6-c52d-495e-9f28-39be4f3b4ec8",
    ))
    .await;
    rig.new_session().await;
    let outcome = rig
        .driver
        .prompt(Fence(6), dispatch("op-1", &turn("t1"), "Reply with exactly: ok"))
        .await;
    match outcome {
        DispatchOutcome::Rejected { failure } => assert_eq!(failure.class, FailureClass::Transport),
        other => panic!("expected a rejection, got {other:?}"),
    }
    assert!(!rig.kinds(0).iter().any(|kind| kind == "prompt"));
    assert!(matches!(
        rig.driver.cancel(Fence(6)).await,
        Err(DriverError::StaleFence { .. })
    ));
    rig.close().await;
}

// ---------------------------------------------------------------------------
// Opening: launches, resumes, stderr.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_new_session_launches_with_its_own_id_and_no_trust_flag() {
    let rig = Rig::new(Case::new(
        "1.10.0/repeated-prompt",
        "6f4e0ae6-c52d-495e-9f28-39be4f3b4ec8",
    ))
    .await;
    rig.new_session().await;
    let pi = rig.pi(0);
    let args = &pi.spec().args;
    assert_eq!(&args[..2], ["--mode", "rpc"]);
    assert!(args.iter().any(|arg| arg == "--session-dir"));
    assert!(pi.arg("--session-id").is_some());
    for absent in ["--session", "--fork", "--approve", "--no-approve", "--no-mcp"] {
        assert!(!args.iter().any(|arg| arg == absent), "{absent} in {args:?}");
    }
    assert_eq!(pi.spec().current_dir.as_deref(), Some(rig.cwd().as_path()));
    // The benign new-session warning is no notice.
    rig.close().await;
    assert!(notices(&rig.host.events()).is_empty());
}

/// Pi of npm's is a `.cmd` on Windows, which takes no argument with a line
/// break: the instructions are in a file, there as long as the process.
#[tokio::test]
async fn instructions_of_several_lines_reach_pi_in_a_file() {
    let rig = Rig::scripted(|_| Script::new()).await;
    let instructions = "Use the issue tracker.\n\nWrite \"why\", not 100% of what.";
    let open = OpenSession {
        instructions: Some(instructions.to_owned()),
        ..open_session(&rig.cwd())
    };
    rig.driver.new_session(FENCE, open).await.expect("new_session");
    let pi = rig.pi(0);
    assert!(!pi.spec().args.iter().any(|arg| arg.contains('\n')));
    let file = PathBuf::from(pi.arg(session::INSTRUCTIONS_FLAG).expect("the flag"));
    assert_eq!(fs::read_to_string(&file).unwrap(), instructions);
    rig.close().await;
    assert!(!file.exists());
}

#[tokio::test]
async fn a_resume_opens_the_file_by_path_and_appends_to_it() {
    let session = "b99595c4-def2-447b-916a-9b5c81ffba13";
    let rig = Rig::new(Case {
        keep_id: true,
        ..Case::new("1.10.0/resume", session)
    })
    .await;
    let file = testing::copy_session(
        &transcript("1.10.0/resume", session),
        &rig.sessions(),
        None,
    );
    let opened = rig
        .driver
        .resume_session(
            FENCE,
            ResumeSession {
                session_id: session.to_owned(),
                store: Some(file.clone()),
                open: open_session(&rig.cwd()),
            },
        )
        .await
        .expect("resume");
    assert_eq!(opened.session_id, session);
    let pi = rig.pi(0);
    assert_eq!(pi.arg("--session").map(PathBuf::from), Some(file));
    assert!(pi.arg("--session-id").is_none());
    // The model was the plan's: nothing to switch.
    assert!(!rig.kinds(0).iter().any(|kind| kind == "set_model"));
    let t1 = turn("t1");
    let outcome = rig
        .driver
        .prompt(FENCE, dispatch("op-1", &t1, "Reply with exactly: two"))
        .await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    assert_eq!(rig.host.until_ended(&t1).await.stop_reason, StopReason::EndTurn);
    rig.close().await;
    // The new run's items are keyed by the same session, in the segment
    // the session was opened in.
    let upserted = upserted(rig.host.events());
    assert!(!upserted.is_empty());
    for id in upserted {
        assert!(id.as_str().starts_with(&format!("{SEG}:pi:{session}:")), "{id}");
    }
}

/// Pi says which session it opened: for a copy, only the one in the file will do.
#[tokio::test]
async fn a_copied_session_is_opened_as_the_one_it_was_or_not_at_all() {
    let session = "b99595c4-def2-447b-916a-9b5c81ffba13";
    for (in_file, opens) in [(session, true), ("another", false)] {
        let rig = Rig::new(Case {
            keep_id: true,
            ..Case::new("1.10.0/resume-model-fallback", session)
        })
        .await;
        let file = testing::copy_session(
            &transcript("1.10.0/resume-model-fallback", session),
            &rig.sessions(),
            None,
        );
        let text = fs::read_to_string(&file).unwrap();
        fs::write(&file, text.replacen(session, in_file, 1)).unwrap();
        let open = open_session(&rig.cwd());
        let learned = rig.driver.learn_sessions(FENCE, &[], &open).await;
        learned.expect("noted");
        let resume = ResumeSession {
            session_id: session.to_owned(),
            store: Some(file),
            open,
        };
        let opened = rig.driver.resume_session(FENCE, resume).await;
        match opened {
            Ok(opened) => assert!(opens && opened.session_id == session, "{opened:?}"),
            Err(error) => assert!(!opens, "{error:?}"),
        }
        rig.close().await;
    }
}

#[tokio::test]
async fn a_model_fallback_on_resume_is_switched_back_and_reported() {
    let session = "b99595c4-def2-447b-916a-9b5c81ffba13";
    let rig = Rig::new(Case {
        keep_id: true,
        ..Case::new("1.10.0/resume-model-fallback", session)
    })
    .await;
    let file = testing::copy_session(
        &transcript("1.10.0/resume-model-fallback", session),
        &rig.sessions(),
        None,
    );
    let mut open = open_session(&rig.cwd());
    open.initial_options.push(InitialOption {
        id: MODEL_OPTION.to_owned(),
        value: OptionValue::String("gs/gpt-5.6-sol".to_owned()),
    });
    let opened = rig
        .driver
        .resume_session(
            FENCE,
            ResumeSession {
                session_id: session.to_owned(),
                store: Some(file),
                open,
            },
        )
        .await
        .expect("resume");
    let set_model: Vec<Value> = rig
        .commands(0)
        .into_iter()
        .filter(|command| command["type"] == "set_model")
        .collect();
    assert_eq!(set_model.len(), 1);
    assert_eq!(set_model[0]["provider"], "gs");
    assert_eq!(set_model[0]["modelId"], "gpt-5.6-sol");
    assert_eq!(
        opened.initial_options[0].outcome,
        InitialOptionOutcome::Confirmed
    );
    rig.host
        .until("the fallback warning", |host| {
            notices(&host.events()).iter().any(|(severity, text)| {
                *severity == NoticeSeverity::Warning && text.contains("Could not restore model")
            })
        })
        .await;
    rig.close().await;
}

#[tokio::test]
async fn a_launch_that_dies_reports_its_stderr() {
    let rig = Rig::new(Case {
        case: "1.10.0/stderr-diagnostics",
        wire: "wire.missing-extension.ndjson",
        session: None,
        keep_id: false,
        exit_at_end: true,
    })
    .await;
    let error = rig
        .driver
        .new_session(FENCE, open_session(&rig.cwd()))
        .await
        .expect_err("pi exited before it answered");
    let DriverError::Failed(failure) = error else {
        panic!("expected a failure, got {error}");
    };
    assert_eq!(failure.class, FailureClass::Transport);
    assert!(
        failure.message.contains("Failed to load extension"),
        "{}",
        failure.message
    );
    rig.close().await;
}

/// Pi writes no file for a chat never prompted, so it can't be resumed.
#[tokio::test]
async fn a_session_pi_never_wrote_is_typed_and_leaves_room_for_a_new_one() {
    let rig = Rig::scripted(|_| Script::new()).await;
    let resume = ResumeSession {
        session_id: "never-prompted".to_owned(),
        store: None,
        open: open_session(&rig.cwd()),
    };
    let error = rig
        .driver
        .resume_session(FENCE, resume)
        .await
        .expect_err("pi has no such session");
    let DriverError::Failed(failure) = error else {
        panic!("expected a failure, got {error}");
    };
    assert_eq!(failure.class, FailureClass::Request);
    assert_eq!(
        failure.native_code.as_deref(),
        Some(SessionTarget::NOT_FOUND)
    );
    assert!(
        failure.message.contains("never-prompted"),
        "{}",
        failure.message
    );

    // What the host does for a chat never prompted.
    rig.new_session().await;
    rig.close().await;
}

#[test]
fn the_declared_capabilities_deliver_mcp_through_the_extension() {
    let caps = declared_caps();
    assert_eq!(caps.mcp_delivery, McpDelivery::Extension);
    let catalog = catalog::static_caps(AgentType::Pi);
    assert_eq!(caps.fork, catalog.fork);
    assert_eq!(caps.rewind, catalog.rewind);
    assert_eq!(caps.steering, catalog.steering);
    assert!(caps.compact);
}

#[test]
fn item_ids_name_their_entry() {
    let session = "38d6cb4c-73e3-4717-8ad2-5f472d76c789";
    let durable = ItemId::new(format!("s0:pi:{session}:a1b2c3d4"));
    assert_eq!(entry_of(&durable, session).as_deref(), Some("a1b2c3d4"));
    let part = ItemId::new(format!("s0:pi:{session}:a1b2c3d4:1"));
    assert_eq!(entry_of(&part, session).as_deref(), Some("a1b2c3d4"));
    let live = ItemId::new(format!("s0:pi:{session}:~user@1797852922539"));
    assert_eq!(entry_of(&live, session), None);
    assert_eq!(entry_of(&durable, "another-session"), None);
}

#[test]
fn context_usage_reads_the_message_usage() {
    let message = json!({"usage": {"input": 10, "output": 5, "totalTokens": 120}});
    assert_eq!(
        context_usage(&message, Some(1000)),
        Some(ContextUsage {
            used: 120,
            size: 1000
        })
    );
    assert_eq!(context_usage(&message, None), None);
    assert_eq!(context_usage(&json!({}), Some(1000)), None);
}

// ---------------------------------------------------------------------------
// A scripted Pi: the tests play the frames recordings can't time.
// ---------------------------------------------------------------------------

const LEVELS: [&str; 4] = ["off", "low", "medium", "high"];

/// What a scripted process answers on its own.
#[derive(Clone)]
struct Script {
    /// `get_state.model`.
    model: Value,
    /// What `get_available_models` lists; else `model` alone.
    lists: Option<Vec<Value>>,
    /// A resumed process's session file and its header id.
    file: Option<(PathBuf, String)>,
    /// The thinking level Pi applies when asked for one.
    clamp: fn(&str) -> &str,
    /// `set_model` switches the model; else Pi answers success and keeps
    /// its own.
    applies_models: bool,
    /// The session id and file RPC `fork` reports; else a session it never
    /// writes (`fork-never-written`).
    fork_onto: Option<(String, PathBuf)>,
    /// A session file (by name) a `--session` process fails `get_state` on.
    refuses: Option<&'static str>,
    /// What `get_commands` lists.
    commands: Vec<Value>,
    /// `get_entries` is answered; else what it answers can't be read.
    tells_entries: bool,
}

impl Script {
    fn new() -> Self {
        Self {
            model: model_of("m1"),
            lists: None,
            file: None,
            clamp: as_asked,
            applies_models: true,
            fork_onto: None,
            refuses: None,
            commands: Vec::new(),
            tells_entries: true,
        }
    }
}

fn model_of(id: &str) -> Value {
    json!({"provider": "gs", "id": id, "name": id, "contextWindow": 1000, "reasoning": true})
}

fn as_asked(level: &str) -> &str {
    level
}

/// Pi's clamp of a level the model doesn't take.
fn at_most_high(level: &str) -> &str {
    if level == "xhigh" {
        "high"
    } else {
        level
    }
}

/// A Pi answering the opening queries, `get_entries`, `set_model` and
/// `set_thinking_level` from a state it keeps. A `--fork` process makes its
/// copy (`fork-copy.jsonl`, headed by its `--session-id`) and answers RPC
/// `fork` with [`Script::fork_onto`], else a session it never writes. A
/// `--session <id>` process finds no such session and exits. Every other
/// command is the test's to answer ([`command_of`]).
fn scripted(script: Script) -> Arc<ScriptedSpawner> {
    ScriptedSpawner::new(move |pi: FakePi| {
        if let Some(id) = pi.arg("--session").filter(|arg| !arg.ends_with(".jsonl")) {
            pi.stderr(&format!("No session found matching '{id}'"));
            pi.exit();
            return;
        }
        let clamp = script.clamp;
        let applies_models = script.applies_models;
        let fork_onto = script.fork_onto.clone();
        let lists = script.lists.clone();
        let listed = script.commands.clone();
        let tells_entries = script.tells_entries;
        let mut commands = pi.commands();
        let mut state = json!({
            "sessionId": pi.arg("--session-id"),
            "model": script.model.clone(),
            "thinkingLevel": "medium",
            "isStreaming": false,
            "isCompacting": false,
        });
        // A `--session` process runs that file's session: its header id.
        let resumed = pi.arg("--session").map(PathBuf::from);
        if let Some(file) = &resumed {
            let id = header_id_of(file).or_else(|| script.file.as_ref().map(|(_, id)| id.clone()));
            if let Some(id) = id {
                state["sessionId"] = json!(id);
                state["sessionFile"] = json!(file.to_string_lossy());
            }
        }
        let refused = resumed
            .as_ref()
            .and_then(|file| file.file_name())
            .zip(script.refuses)
            .is_some_and(|(name, refused)| name == refused);
        let forking = pi.arg("--fork").map(PathBuf::from);
        if let Some(from) = &forking {
            let copy = from.with_file_name("fork-copy.jsonl");
            copy_as(from, &copy, &pi.arg("--session-id").expect("the fork's id"));
            state["sessionFile"] = json!(copy.to_string_lossy());
        }
        tokio::spawn(async move {
            while let Some(command) = commands.recv().await {
                match command["type"].as_str().unwrap_or_default() {
                    "get_state" if refused => {
                        pi.respond(&command, false, json!("fixture: no such session"))
                    }
                    "get_state" => pi.respond(&command, true, state.clone()),
                    "get_available_models" => {
                        let models = lists
                            .clone()
                            .unwrap_or_else(|| vec![state["model"].clone()]);
                        pi.respond(&command, true, json!({ "models": models }));
                    }
                    "get_available_thinking_levels" => {
                        pi.respond(&command, true, json!({ "levels": LEVELS }))
                    }
                    "get_entries" if !tells_entries => {}
                    "get_entries" => pi.respond(&command, true, json!({ "entries": [] })),
                    "get_commands" => pi.respond(&command, true, json!({ "commands": listed })),
                    "set_model" => {
                        if applies_models {
                            let id = command["modelId"].as_str().unwrap_or_default();
                            state["model"] = model_of(id);
                            state["model"]["provider"] = command["provider"].clone();
                        }
                        pi.respond(&command, true, Value::Null);
                    }
                    "set_thinking_level" => {
                        let asked = command["level"].as_str().unwrap_or_default();
                        state["thinkingLevel"] = json!(clamp(asked));
                        pi.respond(&command, true, Value::Null);
                    }
                    "fork" => {
                        let Some(from) = &forking else {
                            continue;
                        };
                        let (id, file) = fork_onto.clone().unwrap_or_else(|| {
                            let unwritten = from.with_file_name("fork-never-written.jsonl");
                            ("fork-never-written".to_owned(), unwritten)
                        });
                        state["sessionId"] = json!(id);
                        state["sessionFile"] = json!(file.to_string_lossy());
                        pi.respond(&command, true, json!({ "cancelled": false }));
                    }
                    _ => {}
                }
            }
        });
    })
}

/// The header id of the session file `file`.
fn header_id_of(file: &Path) -> Option<String> {
    let text = fs::read_to_string(file).ok()?;
    let header: Value = serde_json::from_str(text.lines().next()?).ok()?;
    header["id"].as_str().map(str::to_owned)
}

/// Pi's `--fork`: `from` copied to `to` under the session id `id`.
fn copy_as(from: &Path, to: &Path, id: &str) {
    let text = fs::read_to_string(from).expect("the forked session");
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let mut header: Value = serde_json::from_str(&lines[0]).expect("a session header");
    header["id"] = json!(id);
    lines[0] = header.to_string();
    fs::write(to, lines.join("\n") + "\n").expect("the fork copy");
}

/// The `nth` command of type `kind` the process got.
async fn command_of(pi: &FakePi, kind: &str, nth: usize) -> Value {
    let deadline = tokio::time::Instant::now() + PATIENCE;
    loop {
        let found = pi
            .seen()
            .into_iter()
            .filter(|command| command["type"] == kind)
            .nth(nth);
        if let Some(command) = found {
            return command;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no {kind} #{nth}: {:#?}",
            pi.seen()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The models offered are the ones Pi's `enabledModels` keeps to, and the
/// one in effect.
#[tokio::test]
async fn the_model_option_keeps_to_the_enabled_models() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let agent_dir = dir.path().join("agent");
    fs::create_dir_all(&agent_dir).unwrap();
    fs::create_dir_all(dir.path().join("sessions")).unwrap();
    let settings = json!({ "enabledModels": ["gs/m2:high"] });
    fs::write(agent_dir.join("settings.json"), settings.to_string()).unwrap();
    let spawner = scripted(Script {
        lists: Some(["m1", "m2", "m3"].map(model_of).to_vec()),
        ..Script::new()
    });
    let mut launch = launch(&dir.path().join("sessions"));
    launch
        .home
        .insert(session::AGENT_DIR_VAR.to_owned(), agent_dir);
    let rig = Rig::launched(dir, spawner, launch).await;
    let opened = rig.new_session().await;
    let model = opened
        .options
        .iter()
        .find(|option| option.id == MODEL_OPTION)
        .expect("the model option");
    let OptionKind::Select { value, choices } = &model.kind else {
        panic!("not a select: {model:?}");
    };
    assert_eq!(value.as_deref(), Some("gs/m1"));
    let offered: Vec<&str> = choices.iter().map(|choice| choice.value.as_str()).collect();
    assert_eq!(offered, ["gs/m1", "gs/m2"]);
    rig.close().await;
}

/// A provider's id may hold a `/`: its models are picked by the provider and
/// id Pi lists, as the session opens and later.
#[tokio::test]
async fn a_model_of_a_provider_with_a_slash_can_be_picked() {
    let custom = |id: &str| json!({"provider": "local/custom", "id": id, "name": id});
    let rig = Rig::scripted(move |_| Script {
        lists: Some(vec![model_of("m1"), custom("c1"), custom("c2")]),
        ..Script::new()
    })
    .await;
    let picked = |id: &str| OptionValue::String(format!("local/custom/{id}"));
    let mut open = open_session(&rig.cwd());
    open.initial_options.push(InitialOption {
        id: MODEL_OPTION.to_owned(),
        value: picked("c1"),
    });
    let opened = rig.driver.new_session(FENCE, open).await.expect("new_session");
    assert_eq!(
        opened.initial_options[0].outcome,
        InitialOptionOutcome::Confirmed
    );
    let set = rig
        .driver
        .set_option(FENCE, MODEL_OPTION, picked("c2"))
        .await
        .unwrap();
    assert_eq!(
        set,
        SetterOutcome::Confirmed {
            current: picked("c2")
        }
    );
    let pi = rig.pi(0);
    for (nth, id) in ["c1", "c2"].into_iter().enumerate() {
        let command = command_of(&pi, "set_model", nth).await;
        assert_eq!(command["provider"], "local/custom");
        assert_eq!(command["modelId"], id);
    }
    rig.close().await;
}

fn user_message(text: &str, timestamp: i64) -> Value {
    json!({"role": "user", "content": [{"type": "text", "text": text}], "timestamp": timestamp})
}

fn assistant_message(model: &str, text: &str, timestamp: i64) -> Value {
    json!({
        "role": "assistant",
        "content": [{"type": "text", "text": text}],
        "provider": "gs",
        "model": model,
        "stopReason": "stop",
        "timestamp": timestamp,
        "usage": {"totalTokens": 10},
    })
}

fn message_entry(id: &str, parent: Option<&str>, message: Value) -> Value {
    json!({
        "type": "message",
        "id": id,
        "parentId": parent,
        "timestamp": "2026-12-22T00:00:00.000Z",
        "message": message,
    })
}

/// A session file `<id>.jsonl` in `sessions`: a header (`id`, `cwd`), then
/// `entries`.
fn write_session(sessions: &Path, id: &str, cwd: &Path, entries: &[Value]) -> PathBuf {
    let header = json!({
        "type": "session",
        "version": 3,
        "id": id,
        "timestamp": "2026-12-22T00:00:00.000Z",
        "cwd": cwd.to_string_lossy(),
    });
    let mut lines = vec![header.to_string()];
    lines.extend(entries.iter().map(Value::to_string));
    let file = sessions.join(format!("{id}.jsonl"));
    fs::write(&file, lines.join("\n") + "\n").unwrap();
    file
}

/// The branch fixture of `parsers::pi`: an answer, an abandoned question
/// and its reply, then another question from the same point.
fn branch_entries() -> Vec<Value> {
    vec![
        message_entry("u1", None, user_message("first question", 1)),
        message_entry("a1", Some("u1"), assistant_message("kept", "first answer", 2)),
        message_entry("u2a", Some("a1"), user_message("abandoned question", 3)),
        message_entry("a2a", Some("u2a"), assistant_message("abandoned", "dropped", 4)),
        message_entry("u2b", Some("a1"), user_message("kept question", 5)),
        message_entry("a2b", Some("u2b"), assistant_message("kept", "kept answer", 6)),
    ]
}

/// Pi answers `prompt` after its preflight (input hooks, a compaction),
/// which can outlast the wait: the prompt is `Admitted` and stays open, and
/// the delivery that follows upgrades it before its run ends its turn.
#[tokio::test(start_paused = true)]
async fn a_slow_preflight_admits_the_prompt_and_its_delivery_upgrades_it() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    let t1 = turn("t1");
    let driver = rig.driver.clone();
    let sent = dispatch("op-1", &t1, "hello");
    let prompt = tokio::spawn(async move { driver.prompt(FENCE, sent).await });
    let pi = rig.pi(0);
    let command = command_of(&pi, "prompt", 0).await;
    assert_eq!(prompt.await.unwrap(), DispatchOutcome::Admitted);
    assert!(rig.host.end_of(&t1).is_none(), "an admitted prompt's turn stays open");

    let message = user_message("hello", 1);
    pi.respond(&command, true, json!({"disposition": "started"}));
    pi.send(&json!({"type": "agent_start"}));
    pi.send(&json!({"type": "message_start", "message": message}));
    pi.send(&json!({"type": "message_end", "message": message}));
    pi.send(&json!({"type": "agent_settled", "aborted": false}));
    let end = rig.host.until_ended(&t1).await;
    assert_eq!(end.stop_reason, StopReason::EndTurn);
    let log = rig.host.log();
    let upgraded = log
        .iter()
        .position(|entry| {
            matches!(entry, Entry::Update(update)
                if update.op_id == "op-1" && update.outcome == DispatchOutcome::Accepted)
        })
        .expect("the upgrade");
    let ended = log
        .iter()
        .position(|entry| matches!(entry, Entry::Ended(end) if end.turn == t1))
        .expect("checked");
    assert!(upgraded < ended, "{log:#?}");
    assert!(!log.iter().any(|entry| matches!(entry, Entry::AgentTurn)));
    rig.close().await;
}

/// A prompt queued behind a run is the one Pi takes off its queue, though
/// the user message Pi delivers isn't its text (Pi adds a note on a resized
/// image): the item carries its op, its delivery upgrades it, and its turn
/// ends with the run that took it.
#[tokio::test]
async fn a_queued_image_prompt_is_delivered_with_pi_s_resize_note_as_its_own() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    let pi = rig.pi(0);
    let (t1, t2) = (turn("t1"), turn("t2"));
    let driver = rig.driver.clone();
    let sent = dispatch("op-1", &t1, "first");
    let first = tokio::spawn(async move { driver.prompt(FENCE, sent).await });
    let command = command_of(&pi, "prompt", 0).await;
    pi.respond(&command, true, json!({"disposition": "started"}));
    pi.send(&json!({"type": "agent_start"}));
    let message = user_message("first", 1);
    pi.send(&json!({"type": "message_start", "message": message}));
    pi.send(&json!({"type": "message_end", "message": message}));
    assert_eq!(first.await.unwrap(), DispatchOutcome::Accepted);

    let mut look = dispatch("op-2", &t2, "look");
    look.input.push(PromptInputBlock::Image {
        data: "aGVsbG8=".to_owned(),
        mime_type: "image/png".to_owned(),
        uri: None,
    });
    let driver = rig.driver.clone();
    let queued = tokio::spawn(async move { driver.prompt(FENCE, look).await });
    let command = command_of(&pi, "prompt", 1).await;
    assert_eq!(command["images"].as_array().map(Vec::len), Some(1));
    pi.send(&json!({"type": "queue_update", "steering": [], "followUp": ["look"]}));
    pi.respond(&command, true, json!({"disposition": "queued"}));
    assert_eq!(queued.await.unwrap(), DispatchOutcome::Admitted);
    assert!(rig.host.end_of(&t2).is_none());

    pi.send(&json!({"type": "queue_update", "steering": [], "followUp": []}));
    let delivered = json!({
        "role": "user",
        "content": [
            {"type": "text", "text": "look"},
            {"type": "text", "text": "[Image 1: resized from 4000x3000 to 2000x1500]"},
            {"type": "image", "data": "aGVsbG8=", "mimeType": "image/png"},
        ],
        "timestamp": 2,
    });
    pi.send(&json!({"type": "message_start", "message": delivered}));
    pi.send(&json!({"type": "message_end", "message": delivered}));
    rig.host
        .until("op-2's user item", |host| {
            bodies(&host.events()).values().any(|body| {
                matches!(body, ItemBody::UserMessage { op_id: Some(id), .. } if id == "op-2")
            })
        })
        .await;
    rig.host
        .until("op-2's upgrade", |host| {
            host.log().iter().any(|entry| {
                matches!(entry, Entry::Update(update)
                    if update.op_id == "op-2" && update.outcome == DispatchOutcome::Accepted)
            })
        })
        .await;
    assert!(rig.host.end_of(&t2).is_none(), "a delivery doesn't end its turn");

    pi.send(&json!({"type": "agent_settled", "aborted": false}));
    assert_eq!(rig.host.until_ended(&t1).await.stop_reason, StopReason::EndTurn);
    assert_eq!(rig.host.until_ended(&t2).await.stop_reason, StopReason::EndTurn);
    rig.close().await;
}

/// A prompt held for a running compaction is withdrawn by a stop before it
/// is ever written.
#[tokio::test]
async fn a_stop_during_a_compaction_withdraws_the_held_prompt() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    let pi = rig.pi(0);
    pi.send(&json!({"type": "compaction_start", "reason": "threshold"}));
    rig.host
        .until("the compaction item", |host| {
            bodies(&host.events()).values().any(|body| {
                is_compaction(body)
            })
        })
        .await;
    let t1 = turn("t1");
    let driver = rig.driver.clone();
    let sent = dispatch("op-1", &t1, "after the compaction");
    let prompt = tokio::spawn(async move { driver.prompt(FENCE, sent).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!prompt.is_finished(), "the prompt waits for the compaction");
    rig.driver.cancel(FENCE).await.unwrap();
    match prompt.await.unwrap() {
        DispatchOutcome::Rejected { failure } => assert_eq!(failure.class, FailureClass::Request),
        other => panic!("expected a rejection, got {other:?}"),
    }
    pi.send(&json!({"type": "compaction_end", "reason": "threshold", "aborted": false}));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let kinds = rig.kinds(0);
    assert!(!kinds.iter().any(|kind| kind == "prompt"), "{kinds:?}");
    assert!(rig.host.end_of(&t1).is_none());
    rig.close().await;
}

/// Pi compacting in the middle of a run goes on with the run afterwards: a
/// stop then has to end both.
#[tokio::test]
async fn a_stop_during_a_compaction_in_a_run_ends_the_run() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    let t1 = turn("t1");
    let pi = start_run(&rig, &t1, "work until the context is full").await;
    pi.send(&json!({"type": "compaction_start", "reason": "threshold"}));
    rig.host
        .until("the compaction item", |host| {
            bodies(&host.events()).values().any(is_compaction)
        })
        .await;
    let cancel = tokio::spawn({
        let driver = rig.driver.clone();
        async move { driver.cancel(FENCE).await }
    });
    let clear = command_of(&pi, "clear_queue", 0).await;
    pi.respond(&clear, true, json!({"steering": [], "followUp": []}));
    command_of(&pi, "abort", 0).await;
    cancel.await.unwrap().unwrap();
    pi.send(&json!({"type": "compaction_end", "reason": "threshold", "aborted": true}));
    pi.send(&json!({"type": "agent_settled", "aborted": true}));
    let end = rig.host.until_ended(&t1).await;
    assert_eq!(end.stop_reason, StopReason::Cancelled);
    assert!(end.failure.is_none());
    rig.close().await;
}

/// Pi clamps a thinking level the model doesn't take and still answers
/// success: the options report what it applied, read back.
#[tokio::test]
async fn a_clamped_thinking_level_reports_what_pi_applied() {
    let rig = Rig::scripted(|_| Script {
        clamp: at_most_high,
        ..Script::new()
    })
    .await;
    let mut open = open_session(&rig.cwd());
    open.initial_options.push(InitialOption {
        id: THOUGHT_OPTION.to_owned(),
        value: OptionValue::String("xhigh".to_owned()),
    });
    let opened = rig.driver.new_session(FENCE, open).await.expect("new_session");
    assert_eq!(
        opened.initial_options[0].outcome,
        InitialOptionOutcome::NotExecuted
    );
    let level = |value: &str| OptionValue::String(value.to_owned());
    let clamped = rig
        .driver
        .set_option(FENCE, THOUGHT_OPTION, level("xhigh"))
        .await
        .unwrap();
    assert_eq!(
        clamped,
        SetterOutcome::Confirmed {
            current: level("high")
        }
    );
    let taken = rig
        .driver
        .set_option(FENCE, THOUGHT_OPTION, level("low"))
        .await
        .unwrap();
    assert_eq!(
        taken,
        SetterOutcome::Confirmed {
            current: level("low")
        }
    );
    rig.close().await;
}

/// An ordinary open runs on the model Pi applied, even when it isn't the
/// one asked for (an alias, a provider-prefixed id): the initial option is
/// `NotExecuted` and the options show the model Pi runs.
#[tokio::test]
async fn an_open_on_another_model_than_asked_reports_the_one_pi_runs() {
    let rig = Rig::scripted(|_| Script {
        applies_models: false,
        ..Script::new()
    })
    .await;
    let mut open = open_session(&rig.cwd());
    open.initial_options.push(InitialOption {
        id: MODEL_OPTION.to_owned(),
        value: OptionValue::String("gs/m2".to_owned()),
    });
    let opened = rig.driver.new_session(FENCE, open).await.expect("new_session");
    assert!(rig.kinds(0).iter().any(|kind| kind == "set_model"));
    assert_eq!(
        opened.initial_options[0].outcome,
        InitialOptionOutcome::NotExecuted
    );
    let model = opened
        .options
        .iter()
        .find(|option| option.id == MODEL_OPTION)
        .expect("the model option");
    match &model.kind {
        OptionKind::Select { value, .. } => assert_eq!(value.as_deref(), Some("gs/m1")),
        other => panic!("expected a select, got {other:?}"),
    }
    rig.close().await;
}

/// A rewind publishes nothing until its replacement is checked: a fork Pi
/// reported but never wrote keeps the original session open, and the
/// copies Codeg made are removed.
#[tokio::test]
async fn a_rewind_to_a_fork_pi_never_wrote_keeps_the_session() {
    let rig = Rig::scripted(|dir| {
        let entries = [
            message_entry("u1", None, user_message("one", 1)),
            message_entry("a1", Some("u1"), assistant_message("m1", "first", 2)),
            message_entry("u2", Some("a1"), user_message("two", 3)),
            message_entry("a2", Some("u2"), assistant_message("m1", "second", 4)),
        ];
        let file = write_session(&dir.join("sessions"), "rw-0001", dir, &entries);
        Script {
            file: Some((file, "rw-0001".to_owned())),
            ..Script::new()
        }
    })
    .await;
    let file = rig.sessions().join("rw-0001.jsonl");
    rig.driver
        .resume_session(
            FENCE,
            ResumeSession {
                session_id: "rw-0001".to_owned(),
                store: Some(file.clone()),
                open: open_session(&rig.cwd()),
            },
        )
        .await
        .expect("resume");
    let before = ItemId::new(format!("{SEG}:pi:rw-0001:u2"));
    let error = rig
        .driver
        .rewinding()
        .expect("rewind")
        .rewind(FENCE, before, false)
        .await
        .expect_err("the fork was never written");
    let DriverError::Failed(failure) = error else {
        panic!("expected a failure, got {error}");
    };
    assert_eq!(failure.class, FailureClass::Request);
    assert!(failure.message.contains("did not write"), "{}", failure.message);
    // Nothing was published; no replacement process was opened.
    let published = rig.host.events().into_iter().any(|event| match event {
        AgentEvent::ThreadTruncate { .. } | AgentEvent::ItemRebind { .. } => true,
        AgentEvent::SessionPatch { patch } => patch.session_id.is_some(),
        _ => false,
    });
    assert!(!published);
    assert_eq!(rig.spawner.spawned().len(), 2);
    assert!(file.exists());
    assert!(!rig.sessions().join("fork-copy.jsonl").exists());
    // The session goes on in its own process.
    let driver = rig.driver.clone();
    let sent = dispatch("op-1", &turn("t1"), "still here");
    let prompt = tokio::spawn(async move { driver.prompt(FENCE, sent).await });
    let pi = rig.pi(0);
    let command = command_of(&pi, "prompt", 0).await;
    pi.respond(&command, true, json!({"disposition": "handled"}));
    assert_eq!(prompt.await.unwrap(), DispatchOutcome::Handled);
    rig.close().await;
}

/// A fork Pi reports onto a file Codeg didn't make (another session's)
/// fails its check, and that file is left as it is: only the `--fork` copy
/// this rewind made goes.
#[tokio::test]
async fn a_fork_reported_onto_another_session_s_file_leaves_that_file() {
    let rig = Rig::scripted(|dir| {
        let sessions = dir.join("sessions");
        let entries = [
            message_entry("u1", None, user_message("one", 1)),
            message_entry("a1", Some("u1"), assistant_message("m1", "first", 2)),
            message_entry("u2", Some("a1"), user_message("two", 3)),
            message_entry("a2", Some("u2"), assistant_message("m1", "second", 4)),
        ];
        let file = write_session(&sessions, "rw-0001", dir, &entries);
        let other = write_session(&sessions, "other-0002", dir, &entries[..2]);
        Script {
            file: Some((file, "rw-0001".to_owned())),
            fork_onto: Some(("fork-0003".to_owned(), other)),
            ..Script::new()
        }
    })
    .await;
    let file = rig.sessions().join("rw-0001.jsonl");
    rig.driver
        .resume_session(
            FENCE,
            ResumeSession {
                session_id: "rw-0001".to_owned(),
                store: Some(file.clone()),
                open: open_session(&rig.cwd()),
            },
        )
        .await
        .expect("resume");
    let before = ItemId::new(format!("{SEG}:pi:rw-0001:u2"));
    let error = rig
        .driver
        .rewinding()
        .expect("rewind")
        .rewind(FENCE, before, false)
        .await
        .expect_err("the fork is another session's file");
    let DriverError::Failed(failure) = error else {
        panic!("expected a failure, got {error}");
    };
    assert!(failure.message.contains("holds session other-0002"), "{}", failure.message);
    let other = rig.sessions().join("other-0002.jsonl");
    assert!(other.exists(), "a file codeg didn't make is never removed");
    let records = json_lines(&other);
    assert_eq!(records[0]["id"], "other-0002");
    assert_eq!(records.len(), 3);
    assert!(file.exists());
    assert!(!rig.sessions().join("fork-copy.jsonl").exists());
    rig.close().await;
}

/// The four messages of `rw-0001`, the session the fork tests open.
fn rw_entries() -> [Value; 4] {
    [
        message_entry("u1", None, user_message("one", 1)),
        message_entry("a1", Some("u1"), assistant_message("m1", "first", 2)),
        message_entry("u2", Some("a1"), user_message("two", 3)),
        message_entry("a2", Some("u2"), assistant_message("m1", "second", 4)),
    ]
}

/// A rig over a scripted Pi resumed on `rw-0001` (`script` adjusts the
/// script; its `file` is set): the file and its bytes.
async fn resumed_rw(script: impl FnOnce(&Path) -> Script) -> (Rig, PathBuf, Vec<u8>) {
    let rig = Rig::scripted(|dir| {
        let file = write_session(&dir.join("sessions"), "rw-0001", dir, &rw_entries());
        Script {
            file: Some((file, "rw-0001".to_owned())),
            ..script(dir)
        }
    })
    .await;
    let file = rig.sessions().join("rw-0001.jsonl");
    rig.driver
        .resume_session(
            FENCE,
            ResumeSession {
                session_id: "rw-0001".to_owned(),
                store: Some(file.clone()),
                open: open_session(&rig.cwd()),
            },
        )
        .await
        .expect("resume");
    let bytes = fs::read(&file).unwrap();
    (rig, file, bytes)
}

/// A prompt on the driver goes to process `at`, and only there.
async fn prompt_reaches(rig: &Rig, at: usize, text: &str) {
    let driver = rig.driver.clone();
    let sent = dispatch(&format!("op-{text}"), &turn(text), text);
    let prompt = tokio::spawn(async move { driver.prompt(FENCE, sent).await });
    let pi = rig.pi(at);
    let command = command_of(&pi, "prompt", 0).await;
    assert_eq!(command["message"], text);
    pi.respond(&command, true, json!({"disposition": "handled"}));
    assert_eq!(prompt.await.unwrap(), DispatchOutcome::Handled);
    for (other, process) in rig.spawner.spawned().iter().enumerate() {
        if other != at {
            let kinds: Vec<Value> = process.seen();
            assert!(
                !kinds.iter().any(|command| command["message"] == text),
                "process {other} got the prompt: {kinds:#?}"
            );
        }
    }
}

/// `exited` hasn't fired: no process went by itself.
async fn assert_not_exited(rig: &Rig) {
    let exited = tokio::time::timeout(Duration::from_millis(300), rig.driver.exited(FENCE)).await;
    assert!(exited.is_err(), "exited fired: {exited:?}");
}

/// More than a line may hold is never read: the items are bound from the
/// file, and Pi is asked for what comes after them the next time.
#[tokio::test(start_paused = true)]
async fn entries_that_can_t_be_read_come_from_the_file() {
    let script = Script {
        tells_entries: false,
        ..Script::new()
    };
    let (rig, file, _) = resumed_rw(|_| script).await;
    let entries = [
        message_entry("u3", Some("a2"), user_message("look", 1)),
        message_entry("a3", Some("u3"), assistant_message("m1", "seen", 6)),
    ];
    let mut text = fs::read_to_string(&file).unwrap();
    text.extend(entries.iter().map(|entry| format!("{entry}\n")));
    fs::write(&file, text).unwrap();

    let t1 = turn("t1");
    let pi = start_run(&rig, &t1, "look").await;
    let reply = &entries[1]["message"];
    pi.send(&json!({"type": "message_start", "message": reply}));
    pi.send(&json!({"type": "message_end", "message": reply}));
    assert_eq!(command_of(&pi, "get_entries", 0).await["since"], "a2");
    assert_eq!(command_of(&pi, "get_entries", 1).await["since"], "u3");
    let bound = |host: &Host, entry: &str| {
        host.events().iter().any(|event| {
            matches!(event, AgentEvent::ItemRebind { to, .. }
                if to.as_str().starts_with(&format!("{SEG}:pi:rw-0001:{entry}")))
        })
    };
    assert!(bound(&rig.host, "u3"));
    rig.host.until("the reply's entry", |host| bound(host, "a3")).await;
    rig.close().await;
}

/// A fork at the tip is the session from then on: the `--fork` copy opened
/// by a process of its own, prompts going there; the parent's process is
/// stopped as Codeg's, its file untouched.
#[tokio::test]
async fn a_fork_at_the_tip_becomes_the_live_session() {
    let (rig, file, bytes) = resumed_rw(|_| Script::new()).await;
    let forked = rig
        .driver
        .forking()
        .expect("fork")
        .fork(FENCE, None)
        .await
        .expect("the fork");
    // The parent, the `--fork` process, and the fork's own.
    assert_eq!(rig.spawner.spawned().len(), 3);
    let minted = rig.pi(1).arg("--session-id").expect("the fork's id");
    assert_eq!(forked.session_id, minted);
    let copy = rig.sessions().join("fork-copy.jsonl");
    assert_eq!(rig.pi(2).arg("--session").map(PathBuf::from), Some(copy.clone()));
    assert_eq!(header_id_of(&copy).as_deref(), Some(minted.as_str()));
    // The session now runs the parent's model in the fork's process.
    assert!(rig.host.events().iter().any(|event| matches!(
        event,
        AgentEvent::SessionPatch { patch } if patch.options.is_some()
    )));

    prompt_reaches(&rig, 2, "after the fork").await;
    assert_eq!(fs::read(&file).unwrap(), bytes, "the parent's file is untouched");
    assert_not_exited(&rig).await;
    rig.close().await;
}

/// A fork at an item: Pi's RPC `fork` writes the branch before the next
/// user message, and that session is the live one; the `--fork` copy it
/// branched from goes.
#[tokio::test]
async fn a_fork_at_an_item_becomes_the_live_session() {
    let (rig, file, bytes) = resumed_rw(|dir| {
        let sessions = dir.join("sessions");
        let branch = write_session(&sessions, "fork-0003", dir, &rw_entries()[..2]);
        Script {
            fork_onto: Some(("fork-0003".to_owned(), branch)),
            ..Script::new()
        }
    })
    .await;
    let at = ItemId::new(format!("{SEG}:pi:rw-0001:a1"));
    let forked = rig
        .driver
        .forking()
        .expect("fork")
        .fork(FENCE, Some(at))
        .await
        .expect("the fork");
    assert_eq!(forked.session_id, "fork-0003");
    let fork = command_of(&rig.pi(1), "fork", 0).await;
    assert_eq!(fork["entryId"], "u2");
    let branch = rig.sessions().join("fork-0003.jsonl");
    assert_eq!(rig.pi(2).arg("--session").map(PathBuf::from), Some(branch));
    assert!(!rig.sessions().join("fork-copy.jsonl").exists());

    prompt_reaches(&rig, 2, "on the branch").await;
    assert_eq!(fs::read(&file).unwrap(), bytes, "the parent's file is untouched");
    assert_not_exited(&rig).await;
    rig.close().await;
}

/// A fork that fails leaves the parent the session: one Pi never wrote,
/// and one whose process won't open the copy (which goes).
#[tokio::test]
async fn a_failed_fork_leaves_the_parent_answering() {
    let (rig, file, bytes) = resumed_rw(|_| Script::new()).await;
    let at = ItemId::new(format!("{SEG}:pi:rw-0001:a1"));
    let forking = rig.driver.forking().expect("fork");
    let error = forking
        .fork(FENCE, Some(at))
        .await
        .expect_err("the fork was never written");
    assert!(matches!(error, DriverError::Failed(_)), "{error}");
    assert_eq!(rig.spawner.spawned().len(), 2, "no fork process opened");
    assert!(!rig.sessions().join("fork-copy.jsonl").exists());
    prompt_reaches(&rig, 0, "still the parent").await;
    assert_eq!(fs::read(&file).unwrap(), bytes);
    assert_not_exited(&rig).await;
    rig.close().await;

    let (rig, file, bytes) = resumed_rw(|_| Script {
        refuses: Some("fork-copy.jsonl"),
        ..Script::new()
    })
    .await;
    let error = rig
        .driver
        .forking()
        .expect("fork")
        .fork(FENCE, None)
        .await
        .expect_err("the fork's process didn't open it");
    let DriverError::Failed(failure) = error else {
        panic!("expected a failure, got {error}");
    };
    assert_eq!(failure.native_code.as_deref(), Some("get_state"));
    assert_eq!(rig.spawner.spawned().len(), 3);
    assert!(!rig.sessions().join("fork-copy.jsonl").exists(), "the unused copy goes");
    prompt_reaches(&rig, 0, "still the parent").await;
    assert_eq!(fs::read(&file).unwrap(), bytes);
    assert_not_exited(&rig).await;
    rig.close().await;
}

/// Like a rewind, a fork waits for the running turn.
#[tokio::test]
async fn a_fork_during_a_turn_is_refused() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    start_run(&rig, &turn("t1"), "running").await;
    let error = rig
        .driver
        .forking()
        .expect("fork")
        .fork(FENCE, None)
        .await
        .expect_err("a turn runs");
    let DriverError::Failed(failure) = error else {
        panic!("expected a failure, got {error}");
    };
    assert!(failure.message.contains("stop the running turn"), "{}", failure.message);
    assert_eq!(rig.spawner.spawned().len(), 1);
    rig.close().await;
}

/// A load replays history's items of the active branch, keyed by the
/// file's header id, and plans the model that branch last ran on.
#[tokio::test]
async fn a_load_replays_the_active_branch_with_history_s_ids() {
    let rig = Rig::scripted(|dir| {
        let sessions = dir.join("sessions");
        let file = write_session(&sessions, "branch-0001", dir, &branch_entries());
        Script {
            model: model_of("kept"),
            file: Some((file, "branch-0001".to_owned())),
            ..Script::new()
        }
    })
    .await;
    let file = rig.sessions().join("branch-0001.jsonl");
    rig.driver
        .load_session(
            FENCE,
            ResumeSession {
                session_id: "branch-0001".to_owned(),
                store: Some(file.clone()),
                open: open_session(&rig.cwd()),
            },
        )
        .await
        .expect("load");
    assert!(!rig.kinds(0).iter().any(|kind| kind == "set_model"));
    let replayed = upserted(rig.host.events());
    let history = upserted(pi_session_events(&file, SEG).1);
    assert!(!replayed.is_empty());
    assert_eq!(replayed, history);
    for id in &replayed {
        let id = id.as_str();
        assert!(id.starts_with(&format!("{SEG}:pi:branch-0001:")), "{id}");
        assert!(!id.contains(":u2a") && !id.contains(":a2a"), "{id} is abandoned");
    }
    rig.close().await;
}

#[test]
fn checkpoints_follow_the_active_branch() {
    let mut records = vec![json!({"type": "session", "version": 3, "id": "b", "cwd": "/p"})];
    records.extend(branch_entries());
    let active = session::active_records(&records);
    assert_eq!(first_user_entry(&active), Some("u1"));
    // A fork at the first answer cuts before the kept question.
    assert_eq!(user_entry_after(&active, "a1").as_deref(), Some("u2b"));
    assert!(is_user_entry(&active, "u2b"));
    assert!(!is_user_entry(&active, "u2a"), "an abandoned question is no checkpoint");
    assert_eq!(user_entry_after(&active, "a2a"), None);
}

// ---------------------------------------------------------------------------
// The Codeg extension, extension dialogs, `/compact` (D5).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_one_shot_session_stays_in_memory_and_has_no_tools() {
    let rig = Rig::scripted(|_| Script::new()).await;
    let mut open = open_session(&rig.cwd());
    open.trust = TrustDecision::Unattended;
    open.one_shot = Some(OneShot {
        system_prompt: "You write text.".to_owned(),
        title: "Text".to_owned(),
    });
    open.initial_options.push(InitialOption {
        id: MODEL_OPTION.to_owned(),
        value: OptionValue::String("custom/m2".to_owned()),
    });
    let opened = rig.driver.new_session(FENCE, open).await.expect("new_session");

    let pi = rig.pi(0);
    let args = pi.spec().args.clone();
    for flag in ["--no-session", "--no-tools", "--no-mcp", "--no-approve"] {
        assert_eq!(args.iter().filter(|arg| *arg == flag).count(), 1, "{args:?}");
    }
    assert_eq!(pi.arg("--system-prompt").as_deref(), Some("You write text."));
    assert_eq!(pi.arg("--session-id"), Some(opened.session_id));
    // Codeg's extension isn't loaded; the user's are, for their providers.
    assert_eq!(pi.arg(extension::EXTENSION_FLAG), None);
    assert!(!args.iter().any(|arg| arg == "--no-extensions"));
    assert!(!rig.dir.path().join("pi-extension").exists());
    // The picked model runs it.
    let picked = command_of(&pi, "set_model", 0).await;
    assert_eq!(picked["provider"], "custom");
    assert_eq!(picked["modelId"], "m2");
    rig.close().await;
}

// ---------------------------------------------------------------------------
// A launch limited to one provider (`source`).
// ---------------------------------------------------------------------------

/// Codeg's provider in [`source::tests::binding`].
const GATEWAY: &str = "codeg-0123456789";

fn offered(provider: &str, id: &str) -> Value {
    json!({"provider": provider, "id": id, "name": id, "contextWindow": 1000})
}

/// A rig whose launch is limited to `only`.
async fn limited(
    only: OnlyProvider<'_>,
    default_model: Option<&str>,
    script: impl FnOnce(&Path) -> Script,
) -> Rig {
    let dir = tempfile::tempdir().expect("a temp dir");
    fs::create_dir_all(dir.path().join("sessions")).unwrap();
    let spawner = scripted(script(dir.path()));
    let mut launch = launch(&dir.path().join("sessions"));
    source::limit_env(&mut launch.env_set, only, default_model);
    Rig::launched(dir, spawner, launch).await
}

/// The same limited to Codeg's provider, which offers `m1` and `m2`.
async fn on_gateway(script: impl FnOnce(&Path) -> Script) -> Rig {
    let gateway = source::tests::binding(ProviderProtocol::OpenaiChat, "https://gw/v1");
    limited(OnlyProvider::Model(&gateway), None, |dir| Script {
        model: offered(GATEWAY, "m2"),
        lists: Some(vec![
            offered(GATEWAY, "m1"),
            offered(GATEWAY, "m2"),
            offered("anthropic", "m1"),
        ]),
        ..script(dir)
    })
    .await
}

fn picking(open: &mut OpenSession, model: &str) {
    open.initial_options.push(InitialOption {
        id: MODEL_OPTION.to_owned(),
        value: OptionValue::String(model.to_owned()),
    });
}

/// The model option's value, and its choices by value and name.
fn models_in(options: &[ConfigOption]) -> (Option<String>, Vec<(String, String)>) {
    let model = options
        .iter()
        .find(|option| option.id == MODEL_OPTION)
        .expect("the model option");
    let OptionKind::Select { value, choices } = &model.kind else {
        panic!("not a select: {model:?}");
    };
    let choices = choices
        .iter()
        .map(|choice| (choice.value.clone(), choice.name.clone()))
        .collect();
    (value.clone(), choices)
}

/// Codeg's provider reaches Pi through the extension; Pi starts on its
/// default model, and only its models are offered.
#[tokio::test]
async fn a_limited_launch_runs_on_its_provider_alone() {
    let rig = on_gateway(|_| Script::new()).await;
    let opened = rig.new_session().await;
    let pi = rig.pi(0);
    assert!(pi.arg(extension::EXTENSION_FLAG).is_some());
    assert_eq!(pi.arg(source::MODEL_FLAG), Some(format!("{GATEWAY}/m2")));
    let env: BTreeMap<String, String> = pi.spec().env.iter().cloned().collect();
    assert_eq!(env[source::KEY_VAR], "sk-secret");
    assert!(!pi.spec().args.iter().any(|arg| arg.contains("sk-secret")));
    assert!(!rig.kinds(0).iter().any(|kind| kind == "set_model"));
    assert_eq!(
        models_in(&opened.options),
        (
            Some(format!("{GATEWAY}/m2")),
            vec![
                (format!("{GATEWAY}/m1"), "My gateway / m1".to_owned()),
                (format!("{GATEWAY}/m2"), "My gateway / m2".to_owned()),
            ]
        )
    );
    rig.close().await;
}

/// A conversation from another source goes on with its model at this one's
/// provider, which is the model that was asked for.
#[tokio::test]
async fn a_limited_launch_takes_the_picked_model_from_its_own_provider() {
    let rig = on_gateway(|_| Script::new()).await;
    let mut open = open_session(&rig.cwd());
    picking(&mut open, "anthropic/m1");
    let opened = rig.driver.new_session(FENCE, open).await.expect("new_session");
    let pi = rig.pi(0);
    assert_eq!(pi.arg(source::MODEL_FLAG), Some(format!("{GATEWAY}/m1")));
    // This Pi started on another one all the same.
    let command = command_of(&pi, "set_model", 0).await;
    assert_eq!(command["provider"], GATEWAY);
    assert_eq!(command["modelId"], "m1");
    assert_eq!(
        opened.initial_options[0].outcome,
        InitialOptionOutcome::Confirmed
    );
    rig.close().await;
}

/// One of Pi's own: its default is only known once Pi lists its models.
#[tokio::test]
async fn a_launch_limited_to_one_of_pi_s_providers_leaves_the_others() {
    let rig = limited(OnlyProvider::BuiltIn("openai"), None, |_| Script {
        model: offered("anthropic", "a1"),
        lists: Some(vec![offered("anthropic", "a1"), offered("openai", "o1")]),
        ..Script::new()
    })
    .await;
    let opened = rig.new_session().await;
    let pi = rig.pi(0);
    assert_eq!(pi.arg(source::MODEL_FLAG), None);
    assert!(!pi.spec().env.iter().any(|(name, _)| name == source::KEY_VAR));
    let (current, choices) = models_in(&opened.options);
    assert_eq!(current.as_deref(), Some("openai/o1"));
    assert_eq!(choices, [("openai/o1".to_owned(), "openai / o1".to_owned())]);
    rig.close().await;
}

fn refused(error: DriverError) -> Failure {
    let DriverError::Failed(failure) = error else {
        panic!("expected a failure, got {error}");
    };
    assert_eq!(
        failure.native_code.as_deref(),
        Some(crate::acp::error::SOURCE_NOT_IN_EFFECT)
    );
    *failure
}

/// Never on another provider: Pi offers nothing of this one, or doesn't leave
/// the other one, or doesn't know this one at all.
#[tokio::test]
async fn a_session_that_would_run_on_another_provider_is_refused() {
    let scripts = [
        Script {
            model: offered("anthropic", "a1"),
            lists: Some(vec![offered("anthropic", "a1")]),
            ..Script::new()
        },
        Script {
            model: offered("anthropic", "a1"),
            lists: Some(vec![offered("anthropic", "a1"), offered("openai", "o1")]),
            applies_models: false,
            ..Script::new()
        },
    ];
    for script in scripts {
        let rig = limited(OnlyProvider::BuiltIn("openai"), None, |_| script).await;
        let error = rig
            .driver
            .new_session(FENCE, open_session(&rig.cwd()))
            .await
            .expect_err("it runs on another provider");
        assert!(refused(error).message.contains("openai"));
        rig.close().await;
    }

    let dir = tempfile::tempdir().expect("a temp dir");
    fs::create_dir_all(dir.path().join("sessions")).unwrap();
    let mut launch = launch(&dir.path().join("sessions"));
    source::limit_env(
        &mut launch.env_set,
        OnlyProvider::BuiltIn("gone"),
        Some("m1"),
    );
    let spawner = ScriptedSpawner::new(|pi: FakePi| {
        pi.stderr(
            "Error: Model \"gone/m1\" not found. Use --list-models to see available models.",
        );
        pi.exit();
    });
    let rig = Rig::launched(dir, spawner, launch).await;
    let error = rig
        .driver
        .new_session(FENCE, open_session(&rig.cwd()))
        .await
        .expect_err("pi exited before it answered");
    assert!(refused(error).message.contains("gone"));
    rig.close().await;
}

/// The key is in the environment of every process of the launch, and only the
/// extension takes it out.
#[tokio::test]
async fn every_process_of_a_limited_launch_loads_the_extension() {
    let rig = on_gateway(|_| Script::new()).await;
    let mut open = open_session(&rig.cwd());
    open.one_shot = Some(OneShot {
        system_prompt: "You write text.".to_owned(),
        title: "Text".to_owned(),
    });
    rig.driver.new_session(FENCE, open).await.expect("new_session");
    let pi = rig.pi(0);
    assert!(pi.arg(extension::EXTENSION_FLAG).is_some());
    assert!(pi.spec().args.iter().any(|arg| arg == "--no-mcp"));
    rig.close().await;

    let rig = on_gateway(|dir| {
        let entries = [
            message_entry("u1", None, user_message("one", 1)),
            message_entry("a1", Some("u1"), assistant_message("m1", "first", 2)),
        ];
        let file = write_session(&dir.join("sessions"), "lim-0001", dir, &entries);
        Script {
            file: Some((file, "lim-0001".to_owned())),
            ..Script::new()
        }
    })
    .await;
    rig.driver
        .resume_session(
            FENCE,
            ResumeSession {
                session_id: "lim-0001".to_owned(),
                store: Some(rig.sessions().join("lim-0001.jsonl")),
                open: open_session(&rig.cwd()),
            },
        )
        .await
        .expect("resume");
    // The session's own model goes before the source's default.
    assert_eq!(rig.pi(0).arg(source::MODEL_FLAG), Some(format!("{GATEWAY}/m1")));
    rig.driver
        .forking()
        .expect("fork")
        .fork(FENCE, None)
        .await
        .expect("the fork");
    assert_eq!(rig.spawner.spawned().len(), 3);
    for pi in rig.spawner.spawned() {
        assert!(pi.arg(extension::EXTENSION_FLAG).is_some());
    }
    rig.close().await;
}

#[tokio::test]
async fn a_launch_loads_the_codeg_extension_with_codeg_s_mcp_server() {
    let rig = Rig::scripted(|_| Script::new()).await;
    let mut open = open_session(&rig.cwd());
    open.mcp_servers.push(McpServer::Stdio {
        name: "codeg-mcp".to_owned(),
        command: PathBuf::from("/fixture/bin/codeg-mcp"),
        args: Vec::new(),
        env: BTreeMap::from([("CODEG_MCP_TOKEN".to_owned(), "fixture-token".to_owned())]),
    });
    rig.driver.new_session(FENCE, open).await.expect("new_session");
    let pi = rig.pi(0);
    let file = PathBuf::from(pi.arg(extension::EXTENSION_FLAG).expect("-e"));
    let root = rig.dir.path().join("pi-extension");
    assert_eq!(file, root.join(extension::file_name()));
    assert_eq!(fs::read_to_string(&file).unwrap(), extension::SOURCE);
    assert!(!pi.spec().args.iter().any(|arg| arg == "--no-mcp"));
    let servers = pi
        .spec()
        .env
        .iter()
        .find(|(name, _)| name == extension::MCP_VAR)
        .map(|(_, value)| value.clone())
        .expect("the servers");
    let servers: Value = serde_json::from_str(&servers).unwrap();
    assert_eq!(servers["codeg"]["command"], "/fixture/bin/codeg-mcp");
    assert_eq!(servers["codeg"]["env"]["CODEG_MCP_TOKEN"], "fixture-token");
    rig.close().await;
}

/// A resume loads the extension as a new session does; the session file is
/// left as it was.
#[tokio::test]
async fn a_resume_loads_the_extension_too() {
    let rig = Rig::scripted(|dir| {
        let entries = [
            message_entry("u1", None, user_message("one", 1)),
            message_entry("a1", Some("u1"), assistant_message("m1", "first", 2)),
        ];
        let file = write_session(&dir.join("sessions"), "acp-0001", dir, &entries);
        Script {
            file: Some((file, "acp-0001".to_owned())),
            ..Script::new()
        }
    })
    .await;
    let file = rig.sessions().join("acp-0001.jsonl");
    let before = fs::read_to_string(&file).unwrap();
    rig.driver
        .resume_session(
            FENCE,
            ResumeSession {
                session_id: "acp-0001".to_owned(),
                store: Some(file.clone()),
                open: open_session(&rig.cwd()),
            },
        )
        .await
        .expect("resume");
    let pi = rig.pi(0);
    assert!(pi.arg(extension::EXTENSION_FLAG).is_some());
    assert!(!pi.spec().args.iter().any(|arg| arg == "--no-mcp"));
    rig.close().await;
    assert_eq!(fs::read_to_string(&file).unwrap(), before);
}

/// Answer the request for Pi's dialog `id`.
async fn answer_dialog(rig: &Rig, id: &str, answer: RequestAnswer) -> Result<(), DriverError> {
    rig.driver.respond(FENCE, &RequestId::new(id), answer).await
}

fn reply(label: &str) -> RequestAnswer {
    RequestAnswer::Answers {
        answers: vec![QuestionReply {
            question_id: requests::ANSWER_KEY.to_owned(),
            labels: vec![label.to_owned()],
        }],
    }
}

fn confirm(option_id: &str) -> RequestAnswer {
    RequestAnswer::Option {
        option_id: option_id.to_owned(),
        feedback: None,
    }
}

/// An `extension_ui_request` frame.
fn dialog(id: &str, method: &str, fields: Value) -> Value {
    let mut frame = json!({"type": "extension_ui_request", "id": id, "method": method});
    if let (Some(frame), Value::Object(fields)) = (frame.as_object_mut(), fields) {
        frame.extend(fields);
    }
    frame
}

/// Wait until the process got `frame`.
async fn until_written(pi: &FakePi, frame: &Value) {
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while !pi.seen().contains(frame) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{frame} never written: {:#?}",
            pi.seen()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A run for `turn` on a scripted Pi: the prompt answered and its user
/// message delivered. The test's first prompt.
async fn start_run(rig: &Rig, turn: &TurnRef, text: &str) -> FakePi {
    let pi = rig.pi(0);
    let driver = rig.driver.clone();
    let sent = dispatch("op-run", turn, text);
    let prompt = tokio::spawn(async move { driver.prompt(FENCE, sent).await });
    let command = command_of(&pi, "prompt", 0).await;
    pi.respond(&command, true, json!({"disposition": "started"}));
    pi.send(&json!({"type": "agent_start"}));
    let message = user_message(text, 1);
    pi.send(&json!({"type": "message_start", "message": message}));
    pi.send(&json!({"type": "message_end", "message": message}));
    assert_eq!(prompt.await.unwrap(), DispatchOutcome::Accepted);
    pi
}

#[tokio::test]
async fn each_extension_dialog_is_a_request_answered_in_pi_s_frame() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    let t1 = turn("t1");
    let pi = start_run(&rig, &t1, "ask me things").await;
    let options = json!({"title": "Pick a colour", "options": ["red", "green"]});
    pi.send(&dialog("sel", "select", options));
    pi.send(&dialog("inp", "input", json!({"title": "Name?", "placeholder": "name"})));
    pi.send(&dialog("edt", "editor", json!({"title": "Edit the plan", "prefill": "one"})));
    pi.send(&dialog("cnf", "confirm", json!({"title": "Go on?", "message": "It runs."})));
    let notify = json!({"message": "Indexed 3 files", "notifyType": "info"});
    pi.send(&dialog("ntf", "notify", notify));
    pi.send(&dialog("unk", "pickColour", json!({"title": "Colour?"})));
    pi.send(&dialog("sts", "setStatus", json!({"statusKey": "k", "statusText": "busy"})));

    for id in ["sel", "inp", "edt", "cnf"] {
        let request = rig.host.until_opened(id).await;
        assert_eq!(request.turn_id.as_ref(), Some(&t1.turn_id), "{id}");
        assert!(!request.outlives_turn, "{id}");
    }
    // An unknown method is answered `cancelled` at once; notify is a notice.
    let unknown = json!({"type": "extension_ui_response", "id": "unk", "cancelled": true});
    until_written(&pi, &unknown).await;
    rig.host
        .until("the notify notice", |host| {
            notices(&host.events())
                .iter()
                .any(|(severity, text)| {
                    *severity == NoticeSeverity::Info && text == "Indexed 3 files"
                })
        })
        .await;
    let opened: Vec<String> = rig
        .host
        .opened()
        .iter()
        .map(|request| request.request_id.as_str().to_owned())
        .collect();
    for never in ["ntf", "unk", "sts"] {
        assert!(!opened.iter().any(|id| id == never), "{never}: {opened:?}");
    }

    answer_dialog(&rig, "sel", reply("green")).await.unwrap();
    answer_dialog(&rig, "inp", reply("codeg")).await.unwrap();
    let edited = RequestAnswer::Form {
        values: BTreeMap::from([(requests::ANSWER_KEY.to_owned(), json!("one\ntwo"))]),
    };
    answer_dialog(&rig, "edt", edited).await.unwrap();
    answer_dialog(&rig, "cnf", confirm(requests::CONFIRM_NO)).await.unwrap();
    for frame in [
        json!({"type": "extension_ui_response", "id": "sel", "value": "green"}),
        json!({"type": "extension_ui_response", "id": "inp", "value": "codeg"}),
        json!({"type": "extension_ui_response", "id": "edt", "value": "one\ntwo"}),
        json!({"type": "extension_ui_response", "id": "cnf", "confirmed": false}),
    ] {
        until_written(&pi, &frame).await;
    }
    // One answer per dialog.
    let again = answer_dialog(&rig, "sel", reply("red")).await;
    assert!(matches!(again, Err(DriverError::UnknownRequest(_))), "{again:?}");

    // Nobody answers this one in time.
    pi.send(&dialog("cn2", "confirm", json!({"title": "Go on?"})));
    rig.host.until_opened("cn2").await;
    let id = RequestId::new("cn2");
    let refused = rig.driver.refuse_once(FENCE, &id, "Nobody was there.").await;
    refused.unwrap();
    let refusal = json!({"type": "extension_ui_response", "id": "cn2", "cancelled": true});
    until_written(&pi, &refusal).await;
    rig.close().await;
}

#[tokio::test]
async fn a_declined_request_leaves_a_notice() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    let t1 = turn("t1");
    let pi = start_run(&rig, &t1, "ask me a colour").await;
    for id in ["u1", "u2"] {
        pi.send(&dialog(id, "pickColour", json!({"title": "Colour?"})));
        until_written(&pi, &requests::cancelled(id)).await;
    }
    let told: Vec<Item> = rig
        .host
        .events()
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::ItemUpsert { item } => Some(item),
            _ => None,
        })
        .filter(|item| {
            matches!(&item.body, ItemBody::Notice { code, params, .. }
                if *code == Some(NoticeCode::RequestDeclined) && params["name"] == "pickColour")
        })
        .collect();
    assert_eq!(told.len(), 1, "{:#?}", rig.host.log());
    assert_eq!(told[0].turn_id.as_ref(), Some(&t1.turn_id));
    rig.close().await;
}

/// What a newer Pi sends is named once in the log; what Codeg knows and has
/// nothing to show for isn't.
#[tokio::test]
async fn an_unknown_frame_is_logged_once() {
    let heard = Heard::start();
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    let t1 = turn("t1");
    let pi = start_run(&rig, &t1, "say something new").await;
    for _ in 0..2 {
        pi.send(&json!({"type": "turn_start"}));
        pi.send(&json!({"type": "hologram", "text": "private"}));
        pi.send(&json!({"type": "summarization_retry_finished"}));
        pi.send(&json!({"type": "turn_end"}));
    }
    pi.send(&json!({"type": "agent_settled"}));
    rig.host.until_ended(&t1).await;
    assert_eq!(heard.names(), ["hologram"]);
    rig.close().await;
}

#[tokio::test]
async fn a_declined_dialog_is_cancelled_and_its_turn_s_end_takes_the_rest() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    let t1 = turn("t1");
    let pi = start_run(&rig, &t1, "ask twice").await;
    pi.send(&dialog("one", "input", json!({"title": "First?"})));
    pi.send(&dialog("two", "confirm", json!({"title": "Second?"})));
    rig.host.until_opened("one").await;
    let second = rig.host.until_opened("two").await;
    // No tool runs: a confirm of its own.
    assert!(matches!(
        &second.payload,
        RequestPayload::Approval { subject: ApprovalSubject::Unknown, .. }
    ));
    let decline = RequestAnswer::Decline { feedback: None };
    answer_dialog(&rig, "one", decline).await.unwrap();
    until_written(&pi, &requests::cancelled("one")).await;

    pi.send(&json!({"type": "agent_settled", "aborted": true}));
    rig.host.until_ended(&t1).await;
    // The driver tells Pi, should it still wait; the broker withdraws the
    // request itself, so the driver doesn't.
    until_written(&pi, &requests::cancelled("two")).await;
    let late = answer_dialog(&rig, "two", confirm(requests::CONFIRM_YES)).await;
    assert!(matches!(late, Err(DriverError::UnknownRequest(_))), "{late:?}");
    assert!(rig.host.withdrawn().is_empty(), "{:?}", rig.host.withdrawn());
    rig.close().await;
}

/// Pi ends a stopped turn only once its extension has its answer: the stop
/// gives it, for the dialogs that are open and for those that come after it.
#[tokio::test]
async fn a_stop_answers_the_dialogs_pi_waits_on() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    let pi = rig.pi(0);
    pi.send(&dialog("own", "input", json!({"title": "Between turns?"})));
    rig.host.until_opened("own").await;
    let t1 = turn("t1");
    start_run(&rig, &t1, "clean up").await;
    pi.send(&dialog("sure", "confirm", json!({"title": "Dangerous!", "message": "rm -rf"})));
    rig.host.until_opened("sure").await;

    let cancel = tokio::spawn({
        let driver = rig.driver.clone();
        async move { driver.cancel(FENCE).await }
    });
    let clear = command_of(&pi, "clear_queue", 0).await;
    pi.respond(&clear, true, json!({"steering": [], "followUp": []}));
    cancel.await.unwrap().unwrap();
    until_written(&pi, &requests::cancelled("sure")).await;
    let kinds = rig.kinds(0);
    let at = |kind: &str| kinds.iter().position(|sent| sent == kind).expect(kind);
    assert!(at("abort") < at("extension_ui_response"), "{kinds:?}");
    assert_eq!(
        rig.host.withdrawn(),
        [(RequestId::new("sure"), CancelCause::TurnEnded)],
        "the other isn't the turn's"
    );

    pi.send(&dialog("else", "input", json!({"title": "What then?"})));
    until_written(&pi, &requests::cancelled("else")).await;
    pi.send(&json!({"type": "agent_settled", "aborted": true}));
    assert_eq!(rig.host.until_ended(&t1).await.stop_reason, StopReason::Cancelled);
    let opened: Vec<String> = rig
        .host
        .opened()
        .iter()
        .map(|request| request.request_id.as_str().to_owned())
        .collect();
    assert_eq!(opened, ["own", "sure"]);
    answer_dialog(&rig, "own", reply("yes")).await.unwrap();
    rig.close().await;
}

/// An extension's command asks before Pi has answered the prompt: no run, and
/// no turn the dialog says it is in.
#[tokio::test(start_paused = true)]
async fn a_stop_answers_the_dialog_of_a_running_command() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    let pi = rig.pi(0);
    let t1 = turn("t1");
    let driver = rig.driver.clone();
    let sent = dispatch("op-1", &t1, "/deploy");
    let prompt = tokio::spawn(async move { driver.prompt(FENCE, sent).await });
    let command = command_of(&pi, "prompt", 0).await;
    pi.send(&dialog("sure", "confirm", json!({"title": "Deploy?"})));
    rig.host.until_opened("sure").await;
    assert_eq!(prompt.await.unwrap(), DispatchOutcome::Admitted);

    rig.driver.cancel(FENCE).await.unwrap();
    until_written(&pi, &requests::cancelled("sure")).await;
    pi.respond(&command, true, json!({"disposition": "handled"}));
    rig.host.until_ended(&t1).await;
    assert_eq!(
        rig.host.withdrawn(),
        [(RequestId::new("sure"), CancelCause::TurnEnded)]
    );
    rig.close().await;
}

#[tokio::test]
async fn a_dialog_pi_stopped_waiting_for_is_withdrawn_as_timed_out() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    let pi = rig.pi(0);
    // Between turns: an extension's own question.
    let frame = json!({"title": "Pick", "options": ["a", "b"], "timeout": 50});
    pi.send(&dialog("late", "select", frame));
    let request = rig.host.until_opened("late").await;
    assert_eq!(request.turn_id, None);
    assert!(request.outlives_turn);
    rig.host
        .until("the timeout", |host| {
            host.withdrawn()
                .iter()
                .any(|(id, cause)| id.as_str() == "late" && *cause == CancelCause::TimedOut)
        })
        .await;
    let answer = answer_dialog(&rig, "late", reply("a")).await;
    assert!(matches!(answer, Err(DriverError::UnknownRequest(_))), "{answer:?}");
    assert!(!rig.kinds(0).iter().any(|kind| kind == "extension_ui_response"));
    rig.close().await;
}

#[tokio::test]
async fn a_dialog_goes_with_its_process() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    let t1 = turn("t1");
    let pi = start_run(&rig, &t1, "ask then crash").await;
    pi.send(&dialog("lost", "input", json!({"title": "Name?"})));
    rig.host.until_opened("lost").await;
    pi.exit();
    let end = rig.host.until_ended(&t1).await;
    assert_eq!(end.stop_reason, StopReason::Error);
    // Withdrawn as the session's end, once.
    let withdrawn = rig.host.withdrawn();
    assert_eq!(
        withdrawn,
        [(RequestId::new("lost"), CancelCause::SessionEnded)],
        "{withdrawn:?}"
    );
    let answer = answer_dialog(&rig, "lost", reply("codeg")).await;
    assert!(
        matches!(answer, Err(DriverError::UnknownRequest(_) | DriverError::Closed)),
        "{answer:?}"
    );
    rig.close().await;
}

/// The recorded approval (`permission`): the extension's `confirm` comes
/// after `tool_execution_start`; the tool shows as awaiting it until it is
/// answered, and runs once it is.
#[tokio::test]
async fn a_confirm_during_a_tool_holds_it_pending_until_answered() {
    let rig = Rig::new(Case::new(
        "1.10.0/permission",
        "f7381ea3-6413-4bea-94e9-7f4f20cda3cd",
    ))
    .await;
    rig.new_session().await;
    let t1 = turn("t1");
    let text = "Use the bash tool to run exactly this command: echo approved-run. \
                Then reply with only its output.";
    let outcome = rig.driver.prompt(FENCE, dispatch("op-1", &t1, text)).await;
    assert_eq!(outcome, DispatchOutcome::Accepted);
    let id = "7dbbff6f-ec97-4b8c-981c-c7095286441b";
    let request = rig.host.until_opened(id).await;
    assert_eq!(request.turn_id.as_ref(), Some(&t1.turn_id));
    let RequestPayload::Approval { subject, title, .. } = &request.payload else {
        panic!("expected an approval, got {:?}", request.payload);
    };
    assert_eq!(*subject, ApprovalSubject::Tool);
    assert_eq!(title, "__codeg_permission__");
    assert!(request.item_id.is_some(), "the tool call it approves");

    let published = crate::driver::shell::request_id_for(FENCE, &RequestId::new(id));
    // The call this confirm approves (by its rebound id), its approval, and
    // its status.
    let approved = |host: &Host| -> Option<(ToolApproval, ItemStatus)> {
        let events = host.events();
        let statuses = reduce(&events);
        bodies(&events).into_iter().find_map(|(item_id, body)| match body {
            ItemBody::ToolCall(call) => call
                .approval
                .filter(|approval| approval.request_id == published)
                .zip(statuses.get(&item_id).copied()),
            _ => None,
        })
    };
    let (waiting, status) = approved(&rig.host).expect("the tool call");
    assert_eq!(status, ItemStatus::Pending);
    assert_eq!(waiting.option_id, None);

    answer_dialog(&rig, id, confirm(requests::CONFIRM_YES))
        .await
        .unwrap();
    let end = rig.host.until_ended(&t1).await;
    assert_eq!(end.stop_reason, StopReason::EndTurn);
    let answered: Vec<Value> = rig
        .commands(0)
        .into_iter()
        .filter(|command| command["type"] == "extension_ui_response")
        .collect();
    assert_eq!(
        answered,
        [json!({"type": "extension_ui_response", "id": id, "confirmed": true})]
    );
    let (approval, status) = approved(&rig.host).expect("the tool call");
    assert_eq!(status, ItemStatus::Completed);
    assert_eq!(approval.option_id.as_deref(), Some(requests::CONFIRM_YES));
    let late = answer_dialog(&rig, id, confirm(requests::CONFIRM_YES)).await;
    assert!(matches!(late, Err(DriverError::UnknownRequest(_))), "{late:?}");
    rig.close().await;
}

#[tokio::test]
async fn a_compact_prompt_runs_pi_s_compaction_as_its_turn_and_holds_prompts() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    let pi = rig.pi(0);
    let t1 = turn("t1");
    let outcome = rig
        .driver
        .prompt(FENCE, dispatch("op-1", &t1, "/compact keep the API notes"))
        .await;
    assert_eq!(outcome, DispatchOutcome::Admitted);
    let compact = command_of(&pi, "compact", 0).await;
    assert_eq!(compact["customInstructions"], "keep the API notes");
    assert!(!rig.kinds(0).iter().any(|kind| kind == "prompt"), "never a prompt");

    // A prompt meanwhile waits for the compaction.
    let t2 = turn("t2");
    let driver = rig.driver.clone();
    let sent = dispatch("op-2", &t2, "after");
    let held = tokio::spawn(async move { driver.prompt(FENCE, sent).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!held.is_finished(), "the prompt waits for the compaction");
    assert!(!rig.kinds(0).iter().any(|kind| kind == "prompt"));

    let result = json!({
        "summary": "The API notes.",
        "firstKeptEntryId": "e1",
        "tokensBefore": 900,
    });
    pi.send(&json!({"type": "compaction_start", "reason": "manual"}));
    pi.send(&json!({
        "type": "compaction_end",
        "reason": "manual",
        "aborted": false,
        "result": result,
    }));
    pi.respond(&compact, true, result);
    let end = rig.host.until_ended(&t1).await;
    assert_eq!(end.stop_reason, StopReason::EndTurn);
    assert!(end.failure.is_none());
    assert!(rig.host.log().iter().any(|entry| {
        matches!(entry, Entry::Update(update)
            if update.op_id == "op-1" && update.outcome == DispatchOutcome::Accepted)
    }));
    // The compaction item is the turn's.
    let compaction = rig
        .host
        .events()
        .into_iter()
        .find_map(|event| match event {
            AgentEvent::ItemUpsert { item } if is_compaction(&item.body) => Some(item),
            _ => None,
        })
        .expect("the compaction item");
    assert_eq!(compaction.turn_id.as_ref(), Some(&t1.turn_id));

    // Now the held prompt goes.
    let prompt = command_of(&pi, "prompt", 0).await;
    assert_eq!(prompt["message"], "after");
    pi.respond(&prompt, true, json!({"disposition": "handled"}));
    assert_eq!(held.await.unwrap(), DispatchOutcome::Handled);
    rig.close().await;
}

#[tokio::test]
async fn a_stop_during_a_compact_prompt_aborts_it_and_ends_its_turn_cancelled() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    let pi = rig.pi(0);
    let t1 = turn("t1");
    let outcome = rig.driver.prompt(FENCE, dispatch("op-1", &t1, "/compact")).await;
    assert_eq!(outcome, DispatchOutcome::Admitted);
    let compact = command_of(&pi, "compact", 0).await;
    assert!(compact.get("customInstructions").is_none());
    pi.send(&json!({"type": "compaction_start", "reason": "manual"}));
    rig.driver.cancel(FENCE).await.unwrap();
    command_of(&pi, "abort", 0).await;
    pi.send(&json!({"type": "compaction_end", "reason": "manual", "aborted": true}));
    pi.respond(&compact, false, json!("Compaction cancelled"));
    let end = rig.host.until_ended(&t1).await;
    assert_eq!(end.stop_reason, StopReason::Cancelled);
    assert!(end.failure.is_none());
    rig.close().await;
}

/// Pi ends a stopped turn in answer to the stop: one still open is a hang.
#[tokio::test]
async fn a_turn_still_open_after_a_stop_has_pi_restarted() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    start_run(&rig, &turn("t1"), "work").await;
    assert_eq!(rig.driver.stop_verdict(FENCE), StopVerdict::Restart);
    assert_eq!(rig.driver.stop_verdict(Fence(FENCE.0 + 1)), StopVerdict::Settle);
    rig.close().await;
}

/// The process going is no answer to a stop: the host hears why the turn
/// ended, for a `/compact` as for a run.
#[tokio::test]
async fn an_exit_under_a_stopped_compact_prompt_fails_its_turn() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    let pi = rig.pi(0);
    let t1 = turn("t1");
    rig.driver.prompt(FENCE, dispatch("op-1", &t1, "/compact")).await;
    command_of(&pi, "compact", 0).await;
    rig.driver.cancel(FENCE).await.unwrap();
    command_of(&pi, "abort", 0).await;
    pi.exit();
    let end = rig.host.until_ended(&t1).await;
    assert_eq!(end.stop_reason, StopReason::Error);
    assert_eq!(
        end.failure.map(|failure| failure.class),
        Some(FailureClass::Transport)
    );
    rig.close().await;
}

/// `compact` over the recorded compaction: the prompt's turn holds the
/// compaction item and ends when Pi answers.
#[tokio::test]
async fn a_recorded_compaction_runs_for_a_compact_prompt() {
    let rig = Rig::new(Case::new(
        "1.10.0/compact",
        "15615b7e-ea30-4130-9add-d0dcd7cfb5c0",
    ))
    .await;
    rig.new_session().await;
    for (n, text) in ["Reply with exactly: one", "Reply with exactly: two"]
        .into_iter()
        .enumerate()
    {
        let turn = turn(&format!("t{n}"));
        let outcome = rig
            .driver
            .prompt(FENCE, dispatch(&format!("op-{n}"), &turn, text))
            .await;
        assert_eq!(outcome, DispatchOutcome::Accepted);
        rig.host.until_ended(&turn).await;
    }
    let t3 = turn("t3");
    let outcome = rig.driver.prompt(FENCE, dispatch("op-3", &t3, "/compact")).await;
    assert_eq!(outcome, DispatchOutcome::Admitted);
    let end = rig.host.until_ended(&t3).await;
    assert_eq!(end.stop_reason, StopReason::EndTurn);
    assert!(end.failure.is_none());
    let payload = bodies(&rig.host.events())
        .into_values()
        .find_map(|body| match body {
            ItemBody::Unmodelled { frame, payload, .. } if frame == items::COMPACTION_FRAME => {
                payload
            }
            _ => None,
        })
        .expect("the compaction item");
    let compaction = &payload["meta"]["contextCompaction"];
    assert_eq!(compaction["trigger"], "manual");
    assert!(compaction["preTokens"].is_u64(), "{payload}");
    rig.close().await;
}

/// "Nothing to compact" ends a `/compact` turn normally, with a notice.
#[tokio::test]
async fn a_compact_prompt_with_nothing_to_compact_ends_normally() {
    let rig = Rig::new(Case::new(
        "1.10.0/compact-nothing-to-compact",
        "9bac0a3e-790d-4eaf-9f8b-f64056896a55",
    ))
    .await;
    rig.new_session().await;
    let t1 = turn("t1");
    rig.driver
        .prompt(FENCE, dispatch("op-1", &t1, "Reply with exactly: one"))
        .await;
    rig.host.until_ended(&t1).await;
    let t2 = turn("t2");
    let outcome = rig.driver.prompt(FENCE, dispatch("op-2", &t2, "/compact")).await;
    assert_eq!(outcome, DispatchOutcome::Admitted);
    let end = rig.host.until_ended(&t2).await;
    assert_eq!(end.stop_reason, StopReason::EndTurn);
    assert!(end.failure.is_none());
    assert!(notices(&rig.host.events()).iter().any(|(severity, text)| {
        *severity == NoticeSeverity::Info && text.contains("Nothing to compact")
    }));
    rig.close().await;
}

// ---------------------------------------------------------------------------
// The commands pi-acp answered (task G1).
// ---------------------------------------------------------------------------

/// The last thing the assistant said, with its turn.
fn said(events: &[AgentEvent]) -> Option<(Option<TurnId>, String)> {
    events.iter().rev().find_map(|event| match event {
        AgentEvent::ItemUpsert { item } => match &item.body {
            ItemBody::AssistantText { text } => Some((item.turn_id.clone(), text.clone())),
            _ => None,
        },
        _ => None,
    })
}

/// Type `text`, answer the command `kind` it makes with `data`: the reply.
async fn typed(rig: &Rig, id: &str, text: &str, kind: &str, data: Value) -> (Value, String) {
    let pi = rig.pi(0);
    let nth = rig.kinds(0).iter().filter(|sent| *sent == kind).count();
    let t = turn(id);
    let driver = rig.driver.clone();
    let sent = dispatch(&format!("op-{id}"), &t, text);
    let running = tokio::spawn(async move { driver.prompt(FENCE, sent).await });
    let command = command_of(&pi, kind, nth).await;
    pi.respond(&command, true, data);
    assert_eq!(running.await.unwrap(), DispatchOutcome::Handled);
    let (turn_id, reply) = said(&rig.host.events()).expect("a reply");
    assert_eq!(turn_id, Some(t.turn_id));
    (command, reply)
}

#[tokio::test]
async fn a_session_lists_what_there_is_to_type() {
    let rig = Rig::scripted(|_| Script {
        commands: vec![json!({"name": "deploy", "description": "Ship it", "source": "extension"})],
        ..Script::new()
    })
    .await;
    rig.new_session().await;
    let listed = |host: &Host| {
        host.events().into_iter().find_map(|event| match event {
            AgentEvent::SessionPatch { patch } => patch.commands,
            _ => None,
        })
    };
    rig.host
        .until("the commands", |host| listed(host).is_some())
        .await;
    let names: Vec<String> = listed(&rig.host)
        .unwrap()
        .into_iter()
        .map(|command| command.name)
        .collect();
    assert_eq!(names.first().map(String::as_str), Some("compact"));
    assert_eq!(names.last().map(String::as_str), Some("deploy"));
    rig.close().await;
}

#[tokio::test]
async fn a_command_is_answered_without_the_model() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;

    let stats = json!({"sessionId": "s-1", "totalMessages": 2});
    let (_, reply) = typed(&rig, "t1", "/session", "get_session_stats", stats).await;
    assert_eq!(reply, "Session: s-1\nMessages: 2");

    let (command, reply) = typed(
        &rig,
        "t2",
        "/steering one-at-a-time",
        "set_steering_mode",
        Value::Null,
    )
    .await;
    assert_eq!(command["mode"], "one-at-a-time");
    assert_eq!(reply, "Steering mode set to: one-at-a-time");

    let (command, reply) = typed(
        &rig,
        "t3",
        "/autocompact off",
        "set_auto_compaction",
        Value::Null,
    )
    .await;
    assert_eq!(command["enabled"], false);
    assert_eq!(reply, "Auto-compaction disabled.");

    // Nothing written yet: Pi isn't asked for an export.
    let t4 = turn("t4");
    let outcome = rig.driver.prompt(FENCE, dispatch("op-4", &t4, "/export")).await;
    assert_eq!(outcome, DispatchOutcome::Handled);
    let (_, reply) = said(&rig.host.events()).expect("a reply");
    assert!(reply.starts_with("Nothing to export yet"), "{reply}");

    let kinds = rig.kinds(0);
    assert!(!kinds.iter().any(|kind| kind == "prompt" || kind == "export_html"));
    // The controller ends a handled turn.
    assert!(rig.host.ends().is_empty());
    rig.close().await;
}

#[tokio::test]
async fn a_name_becomes_the_title() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    let (command, reply) = typed(
        &rig,
        "t1",
        "/name \"The parser\"",
        "set_session_name",
        Value::Null,
    )
    .await;
    assert_eq!(command["name"], "The parser");
    assert_eq!(reply, "Session name set: The parser");
    rig.pi(0)
        .send(&json!({"type": "session_info_changed", "name": "The parser"}));
    rig.host
        .until("the title", |host| {
            host.events().iter().any(|event| {
                matches!(event, AgentEvent::SessionPatch { patch }
                    if patch.title.as_deref() == Some("The parser"))
            })
        })
        .await;
    rig.close().await;
}

#[tokio::test]
async fn a_command_typed_during_a_run_waits_for_its_own_turn() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    let t1 = turn("t1");
    start_run(&rig, &t1, "work").await;
    for (op, text) in [("op-s1", "/session"), ("op-s2", "/compact")] {
        let steered = rig.driver.steering().unwrap();
        let outcome = steered.steer(FENCE, dispatch(op, &t1, text)).await.unwrap();
        assert_eq!(outcome, SteerOutcome::PromptRequired, "{text}");
    }
    rig.close().await;
}

/// A command with a picture is a prompt like any other, as with pi-acp.
#[tokio::test]
async fn a_command_with_an_image_goes_to_pi() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    let mut sent = dispatch("op-1", &turn("t1"), "/compact");
    sent.input.push(PromptInputBlock::Image {
        data: "aGVsbG8=".to_owned(),
        mime_type: "image/png".to_owned(),
        uri: None,
    });
    let driver = rig.driver.clone();
    let running = tokio::spawn(async move { driver.prompt(FENCE, sent).await });
    let prompt = command_of(&rig.pi(0), "prompt", 0).await;
    assert_eq!(prompt["message"], "/compact");
    assert!(!rig.kinds(0).iter().any(|kind| kind == "compact"));
    running.abort();
    rig.close().await;
}

#[test]
fn an_extension_error_says_what_failed() {
    for (event, text) in [
        (
            json!({"event": "command", "extensionPath": "command:boom", "error": "kaboom"}),
            "/boom failed: kaboom",
        ),
        (
            json!({"event": "skill_expansion", "extensionPath": "review", "error": "gone"}),
            "Skill \"review\" could not be loaded: gone",
        ),
        (
            json!({"event": "input", "extensionPath": "/x/ext.ts", "error": "no"}),
            "Extension \"/x/ext.ts\" error: no",
        ),
        (json!({}), "Extension error: unknown error"),
    ] {
        assert_eq!(extension_failure(&event), text);
    }
}

// ---------------------------------------------------------------------------
// The process going by itself.
// ---------------------------------------------------------------------------

/// `exited` as it stands now, without waiting.
fn exited_now(rig: &Rig, fence: Fence) -> Option<Failure> {
    rig.driver.exited(fence).now_or_never()
}

async fn until_exited(rig: &Rig) -> Failure {
    tokio::time::timeout(PATIENCE, rig.driver.exited(FENCE))
        .await
        .expect("the exit is reported")
}

#[tokio::test]
async fn its_error_output_can_be_read_while_it_runs() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    rig.pi(0).stderr("Error: slow disk");
    let output = error_output::of(&rig.host.context().events).expect("it is shared");
    let lines = || output.tail_since(0, 20, 1024).lines;
    let written = async {
        while lines().is_empty() {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(PATIENCE, written)
        .await
        .expect("the line is kept");
    assert_eq!(lines(), ["Error: slow disk"]);
    rig.close().await;
}

#[tokio::test]
async fn a_process_that_goes_while_idle_is_reported_and_stays_reported() {
    let rig = Rig::scripted(|_| Script::new()).await;
    assert!(exited_now(&rig, FENCE).is_none(), "no session yet");
    rig.new_session().await;
    let pi = rig.pi(0);
    // A dialog between runs: no turn takes it along.
    pi.send(&dialog("idle", "input", json!({"title": "Name?"})));
    rig.host.until_opened("idle").await;
    assert!(exited_now(&rig, FENCE).is_none());

    pi.stderr("FATAL: out of memory");
    pi.exit();
    let failure = until_exited(&rig).await;
    assert_eq!(failure.class, FailureClass::Transport);
    assert!(failure.message.starts_with("pi exited"), "{}", failure.message);
    assert!(failure.message.contains("out of memory"), "{}", failure.message);
    assert!(rig.host.ends().is_empty());
    assert_eq!(
        rig.host.withdrawn(),
        [(RequestId::new("idle"), CancelCause::SessionEnded)]
    );
    // Asked after the exit: at once. Never under another fence.
    assert_eq!(exited_now(&rig, FENCE), Some(failure));
    assert!(exited_now(&rig, Fence(FENCE.0 + 1)).is_none());
    rig.close().await;
}

#[tokio::test]
async fn a_process_that_goes_in_a_turn_is_reported_after_the_turn_s_end() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    let t1 = turn("t1");
    let pi = start_run(&rig, &t1, "work then crash").await;
    // Waiting since before the exit: told once everything is delivered.
    let waiting = tokio::spawn({
        let (driver, host) = (rig.driver.clone(), rig.host.clone());
        async move { (driver.exited(FENCE).await, host.log().len()) }
    });
    pi.exit();
    let (failure, told_at) = tokio::time::timeout(PATIENCE, waiting)
        .await
        .expect("the exit is reported")
        .unwrap();
    let ends = rig.host.ends();
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0].turn, t1);
    assert_eq!(ends[0].stop_reason, StopReason::Error);
    assert!(failure.is_process_exit(), "{failure:?}");
    assert_eq!(ends[0].failure, Some(failure));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(rig.host.log().len(), told_at, "nothing comes after it");
    rig.close().await;
}

#[tokio::test]
async fn a_close_is_never_reported_as_an_exit() {
    let rig = Rig::scripted(|_| Script::new()).await;
    rig.new_session().await;
    start_run(&rig, &turn("t1"), "work").await;
    let waiting = tokio::spawn({
        let driver = rig.driver.clone();
        async move { driver.exited(FENCE).await }
    });
    tokio::task::yield_now().await;
    rig.close().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!waiting.is_finished(), "a close resolved exited");
    waiting.abort();
    assert!(exited_now(&rig, FENCE).is_none());
}

/// A rewind stops the session's process and goes on in another: only that
/// one's exit is the session's.
#[tokio::test]
async fn a_rewind_moves_the_watch_to_the_process_it_starts() {
    let rig = Rig::scripted(|dir| {
        let entries = [
            message_entry("u1", None, user_message("one", 1)),
            message_entry("a1", Some("u1"), assistant_message("m1", "first", 2)),
        ];
        let file = write_session(&dir.join("sessions"), "rx-0001", dir, &entries);
        Script {
            file: Some((file, "rx-0001".to_owned())),
            ..Script::new()
        }
    })
    .await;
    rig.driver
        .resume_session(
            FENCE,
            ResumeSession {
                session_id: "rx-0001".to_owned(),
                store: Some(rig.sessions().join("rx-0001.jsonl")),
                open: open_session(&rig.cwd()),
            },
        )
        .await
        .expect("resume");
    let waiting = tokio::spawn({
        let driver = rig.driver.clone();
        async move { driver.exited(FENCE).await }
    });
    tokio::task::yield_now().await;
    // Before the first prompt: a new session takes over.
    let before = ItemId::new(format!("{SEG}:pi:rx-0001:u1"));
    rig.driver
        .rewinding()
        .expect("rewind")
        .rewind(FENCE, before, false)
        .await
        .expect("rewind");
    assert_eq!(rig.spawner.spawned().len(), 2);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!waiting.is_finished(), "the stopped process is not an exit");

    rig.pi(1).exit();
    let failure = tokio::time::timeout(PATIENCE, waiting)
        .await
        .expect("the exit is reported")
        .unwrap();
    assert_eq!(failure.class, FailureClass::Transport);
    rig.close().await;
}
