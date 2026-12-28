//! The Claude driver's replay adapter: the driver on an in-memory `claude`
//! (`drivers::claude::transport::memory`) that answers `initialize` with the
//! recorded 2.1.352 answer and plays each beat with the frames the CLI sends
//! for it (the shapes of `tests/recordings/claude/2.1.352`): a prompt's
//! `command_lifecycle` and `--replay-user-messages` echo, and its root
//! `result` listing the prompt's uuid, then `session_state_changed{idle}`.
//!
//! Played here: the capability check, dispatch grading (accepted on the
//! echo, admitted without it and upgraded by a late one, a stale fence) and
//! repeated terminal frames. The rest need what this adapter doesn't fake
//! yet (see `supports`).
//!
//! Fork and rewind have no scenario of their own; the tests at the end play
//! them on a session resumed from the `fork` recording's transcript.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use codeg_acp::driver::{
    create_driver, AgentDriver, Dispatch, DriverContext, DriverError, Fence, OpenSession,
    ResumeSession, TrustDecision, TurnRef,
};
use codeg_acp::drivers::claude::launch::CONFIG_DIR_VAR;
use codeg_acp::drivers::claude::transport::memory::{
    control_error, control_success, MemoryPeer, MemorySpawner, PeerEvent, Responder,
};
use codeg_acp::drivers::claude::turn::prompt_uuid;
use codeg_acp::drivers::claude::{declared, ClaudeFactory};
use codeg_acp::trust::claude::{ClaudeTrustHost, ClaudeTrustStore};
use codeg_protocol::agent::{
    AgentEvent, AgentInstanceId, CredentialBinding, DispatchOutcome, ItemBody, ItemId,
    ResolvedLaunch, SessionCapabilities, TurnId,
};
use codeg_protocol::models::agent::AgentType;
use serde_json::{json, Value};

use crate::harness::{self, Beat, Call, DriverUnderTest, ProcessMode, SessionUnderTest};
use crate::host::{Entry, RecordingHost};
use crate::scenarios::{Grade, Scenario, TurnEndPath, SCENARIOS};

/// The recordings this adapter replays.
const RECORDINGS: &str = "tests/recordings/claude/2.1.352";

pub struct ClaudeUnderTest {
    /// The instance's config dir and the launches' files: never the real
    /// home.
    dirs: tempfile::TempDir,
    initialize: Value,
}

impl ClaudeUnderTest {
    pub fn new() -> Self {
        Self {
            dirs: tempfile::tempdir().unwrap(),
            initialize: recorded_initialize_answer(),
        }
    }

    pub fn factory(&self, spawner: Arc<MemorySpawner>) -> ClaudeFactory {
        ClaudeFactory::new(
            spawner,
            self.dirs.path().join("launch"),
            None,
            trust_store(self.dirs.path()),
        )
    }

    pub fn launch(&self) -> ResolvedLaunch {
        ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::ClaudeCode),
            // Never started: the spawner is in memory.
            program: PathBuf::from("claude"),
            args: Vec::new(),
            env_set: BTreeMap::new(),
            env_remove: Vec::new(),
            home: BTreeMap::from([(
                CONFIG_DIR_VAR.to_string(),
                self.dirs.path().join("config"),
            )]),
            credential_binding: CredentialBinding::new("claude_code:contract"),
            provider_binding: None,
        }
    }
}

#[async_trait]
impl DriverUnderTest for ClaudeUnderTest {
    fn name(&self) -> &str {
        "claude"
    }

    fn modes(&self) -> Vec<ProcessMode> {
        vec![ProcessMode::PerConversation]
    }

    fn supports(&self, scenario: Scenario) -> Result<(), &'static str> {
        match scenario {
            Scenario::CapabilityHonesty
            | Scenario::RepeatedTerminalFrames
            | Scenario::Dispatch(
                Grade::Accepted | Grade::AdmittedThenAccepted | Grade::StaleFence,
            ) => Ok(()),
            Scenario::Dispatch(Grade::Rejected) => {
                Err("a stream-json prompt that is written is never refused at dispatch")
            }
            Scenario::Dispatch(Grade::Handled) => {
                Err("the scenario's prompt is not a command Codeg runs itself")
            }
            Scenario::Dispatch(Grade::Unknown) => {
                Err("the in-memory pipe can't break after a frame is queued")
            }
            Scenario::UpsertWithoutStart => {
                Err("stream-json has no rejoin replay: a resumed session starts clean")
            }
            Scenario::TurnEnd(_)
            | Scenario::Destroy
            | Scenario::StuckDispatch
            | Scenario::SiblingSurvivesClose => {
                Err("needs the CLI's control requests (D8) played as beats here")
            }
        }
    }

    async fn open(
        &self,
        scenario: Scenario,
        _mode: ProcessMode,
        fence: Fence,
        ctx: DriverContext,
    ) -> Result<Box<dyn SessionUnderTest>, DriverError> {
        // Without the echo a prompt comes back admitted.
        let echo = scenario != Scenario::Dispatch(Grade::AdmittedThenAccepted);
        let spawner = Arc::new(MemorySpawner::new(responder(self.initialize.clone(), echo)));
        let factory = self.factory(spawner.clone());
        let driver = create_driver(&factory, fence, self.launch(), ctx).await?;
        Ok(Box::new(ClaudeSessionUnderTest {
            driver,
            spawner,
            native: Mutex::default(),
        }))
    }
}

/// A trust store that reads nothing outside `root`.
fn trust_store(root: &Path) -> ClaudeTrustStore {
    ClaudeTrustStore::new(ClaudeTrustHost {
        home_dir: Some(root.join("home")),
        inherited_env: BTreeMap::new(),
        chat_sessions_dir: Some(root.join("data").join("chat-sessions")),
        managed_settings_file: None,
        answer_folders_file: Some(root.join("data").join("answer-folders.json")),
        scan_boundary: Some(root.to_path_buf()),
        owner_check: None,
        cli_version: Arc::new(|_| None),
    })
}

/// What the native side has done so far.
#[derive(Default)]
struct Native {
    /// Each dispatch's turn and op id, in order.
    prompts: Vec<(TurnRef, String)>,
    /// The last terminal frame sent for each turn.
    ends: Vec<(TurnRef, Value)>,
}

struct ClaudeSessionUnderTest {
    driver: Arc<dyn AgentDriver>,
    spawner: Arc<MemorySpawner>,
    native: Mutex<Native>,
}

impl ClaudeSessionUnderTest {
    fn native(&self) -> std::sync::MutexGuard<'_, Native> {
        self.native.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// The session's process.
    fn peer(&self) -> Arc<MemoryPeer> {
        self.spawner.peers().pop().expect("the session runs a process")
    }

    /// The native session the process runs.
    fn session_id(&self) -> String {
        self.spawner
            .launches()
            .last()
            .and_then(|launch| launch.session_id.clone())
            .unwrap_or_default()
    }

    /// The uuid of the prompt that opened `turn`.
    fn uuid_of(&self, turn: &TurnRef) -> String {
        let native = self.native();
        let (_, op_id) = native
            .prompts
            .iter()
            .rev()
            .find(|(prompted, _)| prompted == turn)
            .unwrap_or_else(|| panic!("no prompt opened {turn:?}"));
        prompt_uuid(op_id)
    }

    /// Send `frame` as `turn`'s terminal frame, then the idle the CLI sends
    /// after it.
    fn end(&self, turn: &TurnRef, frame: Value) {
        let peer = self.peer();
        peer.send(frame.clone());
        peer.send(idle(&self.session_id()));
        self.native().ends.push((turn.clone(), frame));
    }
}

#[async_trait]
impl SessionUnderTest for ClaudeSessionUnderTest {
    fn driver(&self) -> Arc<dyn AgentDriver> {
        Arc::clone(&self.driver)
    }

    fn declared(&self) -> SessionCapabilities {
        declared()
    }

    fn prepare(&self, call: Call<'_>) {
        if let Call::Prompt(dispatch) = call {
            self.native()
                .prompts
                .push((dispatch.turn.clone(), dispatch.op_id.clone()));
        }
    }

    async fn beat(&self, beat: Beat) {
        let session_id = self.session_id();
        match beat {
            Beat::Confirm(op_id, _) => {
                let peer = self.peer();
                for frame in echo(&prompt_uuid(&op_id), &session_id) {
                    peer.send(frame);
                }
            }
            Beat::End(turn, TurnEndPath::EndTurn) => {
                let frame = completed(&self.uuid_of(&turn), &session_id);
                self.end(&turn, frame);
            }
            Beat::End(turn, TurnEndPath::Failure) => {
                let frame = api_error(&self.uuid_of(&turn), &session_id);
                self.end(&turn, frame);
            }
            Beat::RepeatEnd(turn) => {
                let frame = self
                    .native()
                    .ends
                    .iter()
                    .rev()
                    .find(|(ended, _)| *ended == turn)
                    .map(|(_, frame)| frame.clone())
                    .unwrap_or_else(|| panic!("{turn:?} has no terminal frame to repeat"));
                self.peer().send(frame);
            }
            other => panic!("the Claude adapter doesn't play {other:?}"),
        }
    }

    /// The op id of every `user` frame written (its uuid is the op's).
    fn writes(&self) -> Vec<String> {
        let ops: Vec<String> = self
            .native()
            .prompts
            .iter()
            .map(|(_, op_id)| op_id.clone())
            .collect();
        self.spawner
            .peers()
            .iter()
            .flat_map(|peer| peer.received())
            .filter(|frame| frame["type"] == "user")
            .filter_map(|frame| frame["uuid"].as_str().map(str::to_string))
            .map(|uuid| {
                ops.iter()
                    .find(|op_id| prompt_uuid(op_id) == uuid)
                    .cloned()
                    .unwrap_or(uuid)
            })
            .collect()
    }

    fn half_streamed(&self) -> Vec<ItemId> {
        Vec::new()
    }
}

/// Answers every control request (`initialize` with `initialize`, the rest
/// with an empty success) and, when `echo`, takes in each prompt the way
/// the CLI does.
fn responder(initialize: Value, echo: bool) -> Responder {
    Arc::new(move |frame: &Value| {
        match frame.get("type").and_then(Value::as_str) {
            Some("control_request") => {
                let request_id = frame["request_id"].as_str().unwrap_or_default();
                let body = if frame.pointer("/request/subtype") == Some(&json!("initialize")) {
                    initialize.clone()
                } else {
                    json!({})
                };
                vec![control_success(request_id, body)]
            }
            Some("user") if echo => {
                let uuid = frame["uuid"].as_str().unwrap_or_default();
                let session_id = frame["session_id"].as_str().unwrap_or_default();
                self::echo(uuid, session_id)
            }
            _ => Vec::new(),
        }
    })
}

/// The CLI taking in the prompt `uuid`: queued, started, echoed.
fn echo(uuid: &str, session_id: &str) -> Vec<Value> {
    let lifecycle = |state: &str| {
        json!({
            "type": "command_lifecycle",
            "command_uuid": uuid,
            "state": state,
            "session_id": session_id,
            "uuid": uuid::Uuid::new_v4().to_string(),
        })
    };
    vec![
        lifecycle("queued"),
        lifecycle("started"),
        json!({
            "type": "user",
            "message": {"role": "user", "content": [{"type": "text", "text": "Run the tests."}]},
            "parent_tool_use_id": null,
            "session_id": session_id,
            "uuid": uuid,
            "isReplay": true,
        }),
    ]
}

/// The root `result` of the prompt `uuid`'s turn, done.
fn completed(uuid: &str, session_id: &str) -> Value {
    json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "terminal_reason": "completed",
        "result": "Done.",
        "num_turns": 1,
        "parent_tool_use_id": null,
        "user_message_uuid": uuid,
        "user_message_uuids": [uuid],
        "session_id": session_id,
        "uuid": uuid::Uuid::new_v4().to_string(),
    })
}

/// The root `result` of the prompt `uuid`'s turn, failed on the API.
fn api_error(uuid: &str, session_id: &str) -> Value {
    json!({
        "type": "result",
        "subtype": "success",
        "is_error": true,
        "terminal_reason": "api_error",
        "api_error_status": 500,
        "result": "API Error: 500 Internal server error",
        "num_turns": 1,
        "parent_tool_use_id": null,
        "user_message_uuid": uuid,
        "user_message_uuids": [uuid],
        "session_id": session_id,
        "uuid": uuid::Uuid::new_v4().to_string(),
    })
}

fn idle(session_id: &str) -> Value {
    json!({
        "type": "system",
        "subtype": "session_state_changed",
        "state": "idle",
        "session_id": session_id,
        "uuid": uuid::Uuid::new_v4().to_string(),
    })
}

/// The payload of the recorded `initialize` answer.
fn recorded_initialize_answer() -> Value {
    let wire = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(RECORDINGS)
        .join("permission/wire.ndjson");
    let text = std::fs::read_to_string(&wire).unwrap();
    text.lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|record| record["dir"] == "a2c" && record["line"]["type"] == "control_response")
        .map(|record| record["line"]["response"]["response"].clone())
        .unwrap_or_else(|| panic!("{} has no initialize answer", wire.display()))
}

#[tokio::test(start_paused = true)]
async fn the_claude_driver_keeps_the_contract_so_far() {
    let claude = ClaudeUnderTest::new();
    let mut found = Vec::new();
    let mut played = Vec::new();
    for &scenario in SCENARIOS {
        if let Ok(violations) = harness::run(&claude, scenario).await {
            played.push(scenario);
            found.extend(violations);
        }
    }
    let mut expected = vec![
        Scenario::Dispatch(Grade::Accepted),
        Scenario::Dispatch(Grade::AdmittedThenAccepted),
        Scenario::Dispatch(Grade::StaleFence),
        Scenario::RepeatedTerminalFrames,
        Scenario::CapabilityHonesty,
    ];
    expected.sort_by_key(|scenario| SCENARIOS.iter().position(|known| known == scenario));
    assert_eq!(played, expected);
    assert!(found.is_empty(), "{}", found.join("\n\n"));
}

// ---------------------------------------------------------------------------
// Fork and rewind.
// ---------------------------------------------------------------------------

const FENCE: Fence = Fence(1);

/// A CLI that answers each control request from `answers` (by subtype), the
/// rest as one that has no objection, and takes prompts in without ending
/// their turns. `in_place`: it says it rewinds without a restart.
fn cli(in_place: bool, answers: &[(&str, Value)]) -> Responder {
    // The recorded answer says it does.
    let mut initialize = recorded_initialize_answer();
    if !in_place {
        initialize["capabilities"] = json!([]);
    }
    let mut known = BTreeMap::from([
        ("initialize".to_string(), initialize),
        ("rewind_files".to_string(), json!({"canRewind": true})),
        ("rewind_conversation".to_string(), json!({"rewound": true})),
    ]);
    for (subtype, answer) in answers {
        known.insert((*subtype).to_string(), answer.clone());
    }
    Arc::new(move |frame: &Value| match frame["type"].as_str() {
        Some("control_request") => {
            let subtype = frame["request"]["subtype"].as_str().unwrap_or_default();
            let answer = known.get(subtype).cloned().unwrap_or_else(|| json!({}));
            let id = frame["request_id"].as_str().unwrap_or_default();
            vec![control_success(id, answer)]
        }
        Some("user") => echo(frame["uuid"].as_str().unwrap_or_default(), ""),
        _ => Vec::new(),
    })
}

fn resume_of(claude: &ClaudeUnderTest, session_id: &str) -> ResumeSession {
    ResumeSession {
        session_id: session_id.to_string(),
        store: None,
        open: OpenSession {
            cwd: claude.dirs.path().join("folder"),
            segment: "s0".to_string(),
            history: Vec::new(),
            mcp_servers: Vec::new(),
            initial_options: Vec::new(),
            instructions: None,
            trust: TrustDecision::NotAsked,
            one_shot: None,
            suggest_prompts: true,
        },
    }
}

/// A session resumed from a transcript of three turns: the `fork`
/// recording's two and one more.
struct Conversation {
    claude: ClaudeUnderTest,
    host: Arc<RecordingHost>,
    driver: Arc<dyn AgentDriver>,
    spawner: Arc<MemorySpawner>,
    session_id: String,
    transcript: PathBuf,
    /// Each prompt's uuid and the entry before it.
    prompts: Vec<(String, Option<String>)>,
}

impl Conversation {
    async fn open(responder: Responder) -> Self {
        let claude = ClaudeUnderTest::new();
        let session_id = "f2b33f9d-289f-4a70-b984-ffa27d35bdd1".to_string();
        let bucket = "projects/-NDLIVE-w-fork";
        let recorded = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(RECORDINGS)
            .join("fork/transcript")
            .join(bucket)
            .join(format!("{session_id}.jsonl"));
        let mut text = std::fs::read_to_string(recorded).unwrap();
        let entries: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let of_type = |kind: &str| -> Vec<&Value> {
            entries.iter().filter(|entry| entry["type"] == kind).collect()
        };
        let uuid = |entry: &Value| entry["uuid"].as_str().map(str::to_string);
        let mut prompts: Vec<(String, Option<String>)> = of_type("user")
            .into_iter()
            .map(|entry| {
                let parent = entry["parentUuid"].as_str().map(str::to_string);
                (uuid(entry).unwrap(), parent)
            })
            .collect();
        assert_eq!(prompts.len(), 2, "the recording has two turns");
        let last_reply = uuid(of_type("assistant").pop().unwrap()).unwrap();
        let third = "0b7b5f0e-58c5-4a8e-9d0c-6a2f1f6f7a11".to_string();
        for entry in [
            json!({"type": "user", "uuid": third, "parentUuid": last_reply,
                "sessionId": session_id, "isSidechain": false,
                "message": {"role": "user", "content": [{"type": "text", "text": "Again?"}]}}),
            json!({"type": "assistant", "uuid": "c5e2bb7e-30ab-4b0c-8f6a-77f7f3f9a922",
                "parentUuid": third, "sessionId": session_id, "isSidechain": false,
                "message": {"role": "assistant", "content": [
                    {"type": "text", "text": "HERON-7"}]}}),
        ] {
            text.push_str(&format!("{entry}\n"));
        }
        prompts.push((third, Some(last_reply)));

        let dir = claude.dirs.path().join("config").join(bucket);
        std::fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join(format!("{session_id}.jsonl"));
        std::fs::write(&transcript, text).unwrap();

        let host = RecordingHost::new(FENCE);
        let spawner = Arc::new(MemorySpawner::new(responder));
        let factory = claude.factory(spawner.clone());
        let driver = create_driver(&factory, FENCE, claude.launch(), host.context())
            .await
            .unwrap();
        driver
            .resume_session(FENCE, resume_of(&claude, &session_id))
            .await
            .unwrap();
        Self {
            claude,
            host,
            driver,
            spawner,
            session_id,
            transcript,
            prompts,
        }
    }

    /// A driver of its own on `session_id`, as after a restart of Codeg.
    async fn reopen(&self, session_id: &str, load: bool) -> Arc<dyn AgentDriver> {
        let factory = self.claude.factory(self.spawner.clone());
        let launch = self.claude.launch();
        let driver = create_driver(&factory, FENCE, launch, self.host.context())
            .await
            .unwrap();
        let resume = resume_of(&self.claude, session_id);
        let opened = if load {
            driver.load_session(FENCE, resume).await
        } else {
            driver.resume_session(FENCE, resume).await
        };
        assert_eq!(opened.unwrap().session_id, session_id);
        driver
    }

    /// The marker of the fork `session_id`.
    fn fork_marker(&self, session_id: &str) -> Value {
        let marker = self.transcript.with_file_name(session_id).join("fork.json");
        serde_json::from_str(&std::fs::read_to_string(marker).unwrap()).unwrap()
    }

    /// The item of the `turn`-th prompt.
    fn prompt_item(&self, turn: usize) -> ItemId {
        ItemId::new(format!(
            "s0:claude:{}:u:{}",
            self.session_id, self.prompts[turn].0
        ))
    }

    /// The last entry before the `turn`-th prompt.
    fn entry_before(&self, turn: usize) -> Option<String> {
        self.prompts[turn].1.clone()
    }

    async fn rewind(&self, turn: usize, restore_files: bool) -> Result<(), DriverError> {
        self.driver
            .rewinding()
            .unwrap()
            .rewind(FENCE, self.prompt_item(turn), restore_files)
            .await
    }

    async fn fork(&self, turn: Option<usize>) -> Result<String, DriverError> {
        let at = turn.map(|turn| self.prompt_item(turn));
        let forked = self.driver.forking().unwrap().fork(FENCE, at).await?;
        Ok(forked.session_id)
    }

    async fn prompt(&self, op_id: &str) -> DispatchOutcome {
        let dispatch = Dispatch {
            op_id: op_id.to_string(),
            turn: TurnRef {
                turn_id: TurnId::new(op_id),
                attempt: 1,
            },
            input: Vec::new(),
        };
        self.driver.prompt(FENCE, dispatch).await
    }

    /// What `flag` was given on the `process`-th launch.
    fn flag(&self, process: usize, flag: &str) -> Option<String> {
        let args = &self.spawner.launches()[process].spec.args;
        let at = args.iter().position(|arg| arg == flag)?;
        args.get(at + 1).cloned()
    }

    /// The requests of a rewind the `process`-th process got.
    fn asked(&self, process: usize) -> Vec<Value> {
        self.spawner.peers()[process]
            .received()
            .into_iter()
            .map(|frame| frame["request"].clone())
            .filter(|request| {
                request["subtype"]
                    .as_str()
                    .is_some_and(|subtype| subtype.starts_with("rewind_"))
            })
            .collect()
    }

    /// The items the thread was cut at, in order.
    fn truncations(&self) -> Vec<ItemId> {
        self.host
            .log()
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Event(AgentEvent::ThreadTruncate { item_id }) => Some(item_id),
                _ => None,
            })
            .collect()
    }

    fn has_exited(&self, process: usize) -> bool {
        self.spawner.peers()[process]
            .events()
            .iter()
            .any(|event| matches!(event, PeerEvent::Exited(_)))
    }

    /// The transcript's last line.
    fn last_line(&self) -> Value {
        let text = std::fs::read_to_string(&self.transcript).unwrap();
        serde_json::from_str(text.lines().last().unwrap()).unwrap()
    }

    /// The marker of a rewind no prompt has followed yet.
    fn marker(&self) -> Value {
        let marker = self.transcript.with_extension("").join("rewind.json");
        serde_json::from_str(&std::fs::read_to_string(marker).unwrap()).unwrap()
    }

    /// A rewind left no session: `error` says `left`, and `exited` ends the
    /// connection with the same words, for a caller asking after it too.
    async fn assert_lost(&self, error: DriverError, left: &str) {
        let DriverError::Failed(failure) = error else {
            panic!("{error:?}");
        };
        assert!(failure.message.starts_with(left), "{}", failure.message);
        assert!(
            failure.message.contains("could not be read"),
            "{}",
            failure.message
        );
        let exited = tokio::time::timeout(Duration::from_secs(5), self.driver.exited(FENCE))
            .await
            .expect("the lost session is reported");
        assert_eq!(exited, *failure);
        assert!(matches!(
            self.prompt("op-lost").await,
            DispatchOutcome::Rejected { .. }
        ));
    }

    async fn close(self) {
        self.driver.close(FENCE).await.unwrap();
        for peer in self.spawner.peers() {
            assert!(
                peer.events()
                    .iter()
                    .any(|event| matches!(event, PeerEvent::Exited(_))),
                "a process outlived the close"
            );
        }
        // The launches' private files went too.
        let left = std::fs::read_dir(self.claude.dirs.path().join("launch"))
            .map_or(0, |left| left.count());
        assert_eq!(left, 0);
    }
}

#[tokio::test]
async fn a_fork_ends_with_the_turn_it_is_taken_at() {
    let talk = Conversation::open(cli(true, &[])).await;
    let forked = talk.fork(Some(0)).await.unwrap();
    assert_ne!(forked, talk.session_id);
    assert_eq!(talk.flag(1, "--resume"), Some(talk.session_id.clone()));
    assert_eq!(talk.flag(1, "--session-id"), Some(forked.clone()));
    assert_eq!(talk.flag(1, "--resume-session-at"), talk.entry_before(1));
    let args = &talk.spawner.launches()[1].spec.args;
    assert!(args.iter().any(|arg| arg == "--fork-session"));

    // The driver goes on with the fork; the parent's process is gone.
    assert!(talk.has_exited(0) && !talk.has_exited(1));
    assert_eq!(talk.prompt("op-1").await, DispatchOutcome::Accepted);
    let prompted = talk.spawner.peers()[1].received();
    assert!(prompted.iter().any(|frame| frame["type"] == "user"));
    assert!(talk.truncations().is_empty());

    // Its exit is the one that counts now.
    talk.spawner.peers()[1].exit(Some(7));
    let failure = tokio::time::timeout(Duration::from_secs(5), talk.driver.exited(FENCE))
        .await
        .expect("the fork's exit is reported");
    assert!(failure.message.contains("code 7"), "{}", failure.message);
    talk.close().await;
}

#[tokio::test]
async fn a_fork_at_the_tip_takes_the_whole_conversation() {
    let talk = Conversation::open(cli(true, &[])).await;
    // `exited` was asked for before the fork: it follows it.
    let exited = tokio::spawn({
        let driver = Arc::clone(&talk.driver);
        async move { driver.exited(FENCE).await }
    });
    talk.fork(None).await.unwrap();
    assert_eq!(talk.flag(1, "--resume"), Some(talk.session_id.clone()));
    assert_eq!(talk.flag(1, "--resume-session-at"), None);
    assert!(!exited.is_finished(), "the parent's end is no exit");
    talk.spawner.peers()[1].exit(Some(7));
    let failure = tokio::time::timeout(Duration::from_secs(5), exited)
        .await
        .expect("the fork's exit is reported")
        .unwrap();
    assert!(failure.message.contains("code 7"), "{}", failure.message);
    talk.close().await;

    // The last turn's end is the tip too.
    let talk = Conversation::open(cli(true, &[])).await;
    talk.fork(Some(2)).await.unwrap();
    assert_eq!(talk.flag(1, "--resume-session-at"), None);
    talk.close().await;
}

/// [`cli`], refusing `initialize` in the `process`-th process.
fn cli_failing_to_start(in_place: bool, process: usize) -> Responder {
    let works = cli(in_place, &[]);
    let started = AtomicUsize::new(0);
    Arc::new(move |frame: &Value| {
        if frame["request"]["subtype"] == "initialize"
            && started.fetch_add(1, Ordering::SeqCst) == process
        {
            let id = frame["request_id"].as_str().unwrap_or_default();
            return vec![control_error(id, "the session could not be read")];
        }
        works(frame)
    })
}

#[tokio::test]
async fn a_fork_that_does_not_start_leaves_the_parent_running() {
    let talk = Conversation::open(cli_failing_to_start(true, 1)).await;
    let error = talk.fork(Some(0)).await.unwrap_err();
    assert!(error.to_string().contains("could not be read"), "{error}");
    assert!(talk.has_exited(1) && !talk.has_exited(0));
    assert_eq!(talk.prompt("op-1").await, DispatchOutcome::Accepted);
    talk.close().await;
}

#[tokio::test]
async fn the_running_cli_rewinds_twice_in_a_row() {
    let talk = Conversation::open(cli(true, &[])).await;
    talk.rewind(2, false).await.unwrap();
    assert_eq!(
        talk.asked(0),
        [json!({"subtype": "rewind_conversation",
            "target_message_uuid": talk.prompts[2].0, "replaces_restart": true})]
    );
    assert_eq!(
        talk.marker(),
        json!({"resumeSessionAt": talk.entry_before(2), "droppedPromptUuid": talk.prompts[2].0})
    );
    // What the CLI keeps of a cut: the entry the session goes on from.
    let mut text = std::fs::read_to_string(&talk.transcript).unwrap();
    let cut = json!({"type": "last-prompt", "leafUuid": talk.entry_before(2), "explicit": true,
        "sessionId": talk.session_id});
    text.push_str(&format!("{cut}\n"));
    std::fs::write(&talk.transcript, text).unwrap();

    talk.rewind(1, false).await.unwrap();
    assert_eq!(talk.truncations(), [talk.prompt_item(2), talk.prompt_item(1)]);
    // The one already gone can't go again.
    assert!(talk.rewind(2, false).await.is_err());
    assert_eq!(talk.truncations().len(), 2);
    // One process all along, and the session goes on in it.
    assert_eq!(talk.spawner.peers().len(), 1);
    assert_eq!(talk.prompt("op-1").await, DispatchOutcome::Accepted);
    talk.close().await;
}

#[tokio::test]
async fn an_older_cli_is_started_again_at_the_cut_twice_in_a_row() {
    let talk = Conversation::open(cli(false, &[])).await;
    for (process, turn) in [(1, 2), (2, 1)] {
        talk.rewind(turn, false).await.unwrap();
        // The same session, from the entry before the prompt.
        assert_eq!(talk.flag(process, "--resume"), Some(talk.session_id.clone()));
        assert_eq!(
            talk.flag(process, "--resume-session-at"),
            talk.entry_before(turn)
        );
        let args = &talk.spawner.launches()[process].spec.args;
        assert!(!args.iter().any(|arg| arg == "--fork-session"));
        let named = talk.last_line();
        assert_eq!(named["leafUuid"].as_str().map(str::to_string), talk.entry_before(turn));
        assert_eq!(named["explicit"], true);
        assert!(talk.has_exited(process - 1) && !talk.has_exited(process));
    }
    assert_eq!(talk.truncations(), [talk.prompt_item(2), talk.prompt_item(1)]);
    // It has no entry to start again from before the first prompt.
    assert!(talk.rewind(0, false).await.is_err());
    assert_eq!(talk.spawner.peers().len(), 3);
    assert_eq!(talk.prompt("op-1").await, DispatchOutcome::Accepted);
    talk.close().await;
}

#[tokio::test]
async fn a_rewind_that_can_not_start_again_keeps_the_whole_conversation() {
    let talk = Conversation::open(cli_failing_to_start(false, 1)).await;
    let error = talk.rewind(2, false).await.unwrap_err();
    assert!(error.to_string().contains("could not be read"), "{error}");
    assert!(talk.truncations().is_empty());
    // Started once more, uncut, with its last entry named again.
    assert_eq!(talk.flag(2, "--resume"), Some(talk.session_id.clone()));
    assert_eq!(talk.flag(2, "--resume-session-at"), None);
    assert_eq!(
        talk.last_line()["leafUuid"],
        "c5e2bb7e-30ab-4b0c-8f6a-77f7f3f9a922"
    );
    assert_eq!(talk.prompt("op-1").await, DispatchOutcome::Accepted);
    talk.close().await;
}

/// [`cli`] without a rewind of its own, whose processes from the second to
/// the `last`-th don't start. From the second on `transcript` can't be
/// written.
fn cli_losing_the_transcript(last: usize, transcript: Arc<OnceLock<PathBuf>>) -> Responder {
    let works = cli(false, &[]);
    let started = AtomicUsize::new(0);
    Arc::new(move |frame: &Value| {
        if frame["request"]["subtype"] == "initialize" {
            let process = started.fetch_add(1, Ordering::SeqCst);
            if (1..=last).contains(&process) {
                let path = transcript.get().expect("the session is open");
                let mut permissions = std::fs::metadata(path).unwrap().permissions();
                permissions.set_readonly(true);
                std::fs::set_permissions(path, permissions).unwrap();
                let id = frame["request_id"].as_str().unwrap_or_default();
                return vec![control_error(id, "the session could not be read")];
            }
        }
        works(frame)
    })
}

#[tokio::test]
async fn a_cut_that_can_not_be_taken_back_has_happened() {
    // The second start works, or fails too.
    for (last, restore_files) in [(1, false), (2, false), (2, true)] {
        let path = Arc::new(OnceLock::new());
        let talk = Conversation::open(cli_losing_the_transcript(last, Arc::clone(&path))).await;
        path.set(talk.transcript.clone()).unwrap();
        let writable = std::fs::metadata(&talk.transcript).unwrap().permissions();
        let outcome = talk.rewind(2, restore_files).await;
        let append = std::fs::OpenOptions::new()
            .append(true)
            .open(&talk.transcript);
        if append.is_ok() {
            // Root writes read-only files too: nothing to see here.
            return;
        }
        // The CLI opens the session where the transcript says: at the cut.
        assert_eq!(
            talk.last_line()["leafUuid"].as_str().map(str::to_string),
            talk.entry_before(2)
        );
        assert_eq!(talk.flag(2, "--resume"), Some(talk.session_id.clone()));
        assert_eq!(talk.marker()["droppedPromptUuid"], talk.prompts[2].0);
        if last == 1 {
            outcome.unwrap();
            assert_eq!(talk.truncations(), [talk.prompt_item(2)]);
            assert_eq!(talk.prompt("op-1").await, DispatchOutcome::Accepted);
        } else {
            // The session is lost; whoever reads the history next sees the
            // cut.
            let left = if restore_files {
                "The files and the conversation are back as they were before this message."
            } else {
                "The conversation is back as it was before this message."
            };
            talk.assert_lost(outcome.unwrap_err(), left).await;
            assert!(talk.truncations().is_empty());
        }
        std::fs::set_permissions(&talk.transcript, writable).unwrap();
        talk.close().await;
    }
}

#[tokio::test]
async fn a_rewind_that_loses_the_session_says_what_it_left() {
    for (restore_files, left) in [
        (false, "The conversation is unchanged."),
        (
            true,
            "The files are back as they were before this message, but the conversation is \
             unchanged (rewind to it again to finish).",
        ),
    ] {
        // Neither the cut session nor the whole one starts.
        let works = cli(false, &[]);
        let started = AtomicUsize::new(0);
        let talk = Conversation::open(Arc::new(move |frame: &Value| {
            if frame["request"]["subtype"] == "initialize"
                && started.fetch_add(1, Ordering::SeqCst) > 0
            {
                let id = frame["request_id"].as_str().unwrap_or_default();
                return vec![control_error(id, "the session could not be read")];
            }
            works(frame)
        }))
        .await;
        // Asked before the rewind, as the shell does.
        let waiting = tokio::spawn({
            let driver = Arc::clone(&talk.driver);
            async move { driver.exited(FENCE).await }
        });
        tokio::task::yield_now().await;
        let error = talk.rewind(2, restore_files).await.unwrap_err();
        let told = tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .expect("the lost session is reported")
            .unwrap();
        assert!(told.message.starts_with(left), "{}", told.message);
        talk.assert_lost(error, left).await;
        assert!(talk.truncations().is_empty());
        assert_eq!(
            talk.last_line()["leafUuid"],
            "c5e2bb7e-30ab-4b0c-8f6a-77f7f3f9a922"
        );
        // Closed after that, it is no exit.
        talk.driver.close(FENCE).await.unwrap();
        let exited = talk.driver.exited(FENCE);
        let pending = tokio::time::timeout(Duration::from_millis(20), exited).await;
        assert!(pending.is_err());
        talk.close().await;
    }
}

/// [`cli`], answering its first `rewind_conversation` with `answer` (`None`:
/// not at all).
fn cli_not_cutting_at_first(answer: Option<Value>) -> Responder {
    let works = cli(true, &[]);
    let asked = AtomicUsize::new(0);
    Arc::new(move |frame: &Value| {
        if frame["request"]["subtype"] == "rewind_conversation"
            && asked.fetch_add(1, Ordering::SeqCst) == 0
        {
            let id = frame["request_id"].as_str().unwrap_or_default();
            return answer
                .iter()
                .map(|answer| control_success(id, answer.clone()))
                .collect();
        }
        works(frame)
    })
}

#[tokio::test(start_paused = true)]
async fn files_restored_without_the_cut_are_told_and_a_second_rewind_finishes() {
    let refusal = json!({"rewound": false, "reason": "persist_failed"});
    for (responder, reason) in [
        (cli_not_cutting_at_first(Some(refusal)), "persist_failed"),
        (cli_not_cutting_at_first(None), "did not answer"),
        // An older CLI that doesn't start at the cut.
        (cli_failing_to_start(false, 1), "could not be read"),
    ] {
        let talk = Conversation::open(responder).await;
        let error = talk.rewind(2, true).await.unwrap_err().to_string();
        for part in [
            "The files are back as they were before this message",
            "the conversation is unchanged",
            reason,
            "Rewind to it again to finish",
        ] {
            assert!(error.contains(part), "{error}");
        }
        assert!(talk.truncations().is_empty());

        talk.rewind(2, true).await.unwrap();
        assert_eq!(talk.truncations(), [talk.prompt_item(2)]);
        talk.close().await;
    }
}

#[tokio::test]
async fn a_fork_without_a_prompt_yet_can_be_forked_and_rewound() {
    let whole = |talk: &Conversation| std::fs::read(&talk.transcript).unwrap();
    // In memory as in the CLI, a fork writes no transcript before its first
    // prompt: its conversation is the parent's up to where it was forked.
    let talk = Conversation::open(cli(true, &[])).await;
    let before = whole(&talk);
    let point = |talk: &Conversation, turn: usize| {
        json!({"parentSessionId": talk.session_id, "resumeSessionAt": talk.entry_before(turn)})
    };
    let first = talk.fork(Some(1)).await.unwrap();
    assert_eq!(talk.fork_marker(&first), point(&talk, 2));
    // A fork of the fork is one of the same parent.
    let second = talk.fork(None).await.unwrap();
    assert_eq!(talk.fork_marker(&second), point(&talk, 2));
    assert_eq!(talk.flag(2, "--resume"), Some(talk.session_id.clone()));
    assert_eq!(talk.flag(2, "--resume-session-at"), talk.entry_before(2));
    // The third turn is the parent's only.
    assert!(talk.fork(Some(2)).await.is_err());
    assert!(talk.rewind(2, false).await.is_err());

    talk.rewind(1, false).await.unwrap();
    assert_eq!(talk.truncations(), [talk.prompt_item(1)]);
    assert_eq!(talk.fork_marker(&second), point(&talk, 1));
    assert_eq!(talk.fork_marker(&first), point(&talk, 2));
    assert!(talk.rewind(1, false).await.is_err(), "it is gone already");
    let forked = talk.fork(None).await.unwrap();
    assert_eq!(talk.flag(3, "--resume"), Some(talk.session_id.clone()));
    assert_eq!(talk.flag(3, "--resume-session-at"), talk.entry_before(1));
    // The parent keeps all of it, unmarked.
    assert_eq!(whole(&talk), before);
    assert!(!talk.transcript.with_extension("").exists());

    // Once it has a transcript, that is the one that counts.
    let own = talk.transcript.with_file_name(format!("{forked}.jsonl"));
    std::fs::copy(&talk.transcript, own).unwrap();
    talk.fork(Some(1)).await.unwrap();
    assert_eq!(talk.flag(4, "--resume"), Some(forked));
    assert_eq!(talk.flag(4, "--resume-session-at"), talk.entry_before(2));
    talk.close().await;

    // An older CLI is started again as a shorter fork, under the same id.
    let talk = Conversation::open(cli(false, &[])).await;
    let before = whole(&talk);
    let forked = talk.fork(Some(1)).await.unwrap();
    talk.rewind(1, false).await.unwrap();
    assert_eq!(talk.truncations(), [talk.prompt_item(1)]);
    assert_eq!(talk.flag(2, "--resume"), Some(talk.session_id.clone()));
    assert_eq!(talk.flag(2, "--session-id"), Some(forked.clone()));
    assert_eq!(talk.flag(2, "--resume-session-at"), talk.entry_before(1));
    assert_eq!(talk.fork_marker(&forked), point(&talk, 1));
    assert_eq!(whole(&talk), before);
    talk.close().await;
}

#[tokio::test]
async fn a_fork_reopened_before_its_first_prompt_is_the_same_fork() {
    let talk = Conversation::open(cli(true, &[])).await;
    let forked = talk.fork(Some(1)).await.unwrap();
    talk.driver.close(FENCE).await.unwrap();
    // Processes 0 and 1 are the parent's and the fork's.
    for (process, load) in [(2, false), (3, true)] {
        let driver = talk.reopen(&forked, load).await;
        assert_eq!(talk.flag(process, "--resume"), Some(talk.session_id.clone()));
        assert_eq!(talk.flag(process, "--session-id"), Some(forked.clone()));
        assert_eq!(
            talk.flag(process, "--resume-session-at"),
            talk.entry_before(2)
        );
        let args = &talk.spawner.launches()[process].spec.args;
        assert!(args.iter().any(|arg| arg == "--fork-session"));
        driver.close(FENCE).await.unwrap();
    }
    // What was loaded is the fork's, under its own ids: two turns.
    let item = |turn: usize| ItemId::new(format!("s0:claude:{forked}:u:{}", talk.prompts[turn].0));
    let loaded: Vec<ItemId> = talk
        .host
        .log()
        .into_iter()
        .filter_map(|entry| match entry {
            Entry::Event(AgentEvent::ItemUpsert { item })
                if matches!(item.body, ItemBody::UserMessage { .. }) =>
            {
                Some(item.id)
            }
            _ => None,
        })
        .collect();
    assert_eq!(loaded, [item(0), item(1)]);

    // Rewound after a reopen, it opens there the next time.
    let driver = talk.reopen(&forked, false).await;
    let rewinding = driver.rewinding().unwrap();
    rewinding.rewind(FENCE, item(1), false).await.unwrap();
    driver.close(FENCE).await.unwrap();
    let driver = talk.reopen(&forked, false).await;
    assert_eq!(talk.flag(5, "--resume-session-at"), talk.entry_before(1));
    driver.close(FENCE).await.unwrap();

    // Prompted, it is a session like any other.
    let own = talk.transcript.with_file_name(format!("{forked}.jsonl"));
    std::fs::copy(&talk.transcript, own).unwrap();
    let driver = talk.reopen(&forked, false).await;
    assert_eq!(talk.flag(6, "--resume"), Some(forked.clone()));
    assert_eq!(talk.flag(6, "--resume-session-at"), None);
    driver.close(FENCE).await.unwrap();
    talk.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_fork_whose_marker_can_not_be_written_leaves_the_parent_running() {
    use std::os::unix::fs::PermissionsExt;

    let talk = Conversation::open(cli(true, &[])).await;
    let project = talk.transcript.parent().unwrap().to_path_buf();
    let mode = |mode| std::fs::set_permissions(&project, PermissionsExt::from_mode(mode)).unwrap();
    mode(0o500);
    if std::fs::create_dir(project.join("probe")).is_ok() {
        // Root writes everywhere: nothing to see here.
        mode(0o700);
        return;
    }
    let outcome = talk.fork(Some(1)).await;
    mode(0o700);
    let error = outcome.unwrap_err();
    assert!(error.to_string().contains("was forked"), "{error}");
    assert!(talk.has_exited(1) && !talk.has_exited(0));
    assert_eq!(talk.prompt("op-1").await, DispatchOutcome::Accepted);
    talk.close().await;
}

#[tokio::test]
async fn files_that_can_not_be_restored_leave_the_conversation_too() {
    let refusal = json!({"canRewind": false, "error": "No file checkpoint found"});
    let talk = Conversation::open(cli(true, &[("rewind_files", refusal)])).await;
    let error = talk.rewind(2, true).await.unwrap_err();
    assert!(
        error.to_string().contains("No file checkpoint found"),
        "{error}"
    );
    // Only the dry run was asked for.
    assert_eq!(
        talk.asked(0),
        [json!({"subtype": "rewind_files", "user_message_id": talk.prompts[2].0,
            "dry_run": true})]
    );
    assert!(talk.truncations().is_empty());
    // The conversation alone can still be rewound.
    talk.rewind(2, false).await.unwrap();
    assert_eq!(talk.truncations(), [talk.prompt_item(2)]);
    talk.close().await;
}

#[tokio::test]
async fn files_are_restored_before_the_conversation_is_cut() {
    let talk = Conversation::open(cli(true, &[])).await;
    talk.rewind(1, true).await.unwrap();
    let steps: Vec<(String, bool)> = talk
        .asked(0)
        .iter()
        .map(|request| {
            (
                request["subtype"].as_str().unwrap().to_string(),
                request["dry_run"] == true,
            )
        })
        .collect();
    assert_eq!(
        steps,
        [
            ("rewind_files".to_string(), true),
            ("rewind_files".to_string(), false),
            ("rewind_conversation".to_string(), false),
        ]
    );
    assert_eq!(talk.truncations(), [talk.prompt_item(1)]);
    talk.close().await;
}

#[tokio::test]
async fn a_cut_the_cli_refuses_is_no_truncation() {
    let refusal = json!({"rewound": false, "reason": "target_not_found"});
    let talk = Conversation::open(cli(true, &[("rewind_conversation", refusal)])).await;
    assert!(talk.rewind(2, false).await.is_err());
    assert!(talk.truncations().is_empty());
    assert_eq!(talk.prompt("op-1").await, DispatchOutcome::Accepted);
    talk.close().await;
}

#[tokio::test]
async fn nothing_is_cut_while_a_turn_runs() {
    let talk = Conversation::open(cli(true, &[])).await;
    assert_eq!(talk.prompt("op-1").await, DispatchOutcome::Accepted);
    for refused in [
        talk.rewind(1, false).await.unwrap_err(),
        talk.fork(Some(0)).await.unwrap_err(),
    ] {
        assert!(matches!(&refused, DriverError::Failed(_)), "{refused:?}");
        assert!(refused.to_string().contains("turn is running"), "{refused}");
    }
    assert!(talk.asked(0).is_empty());
    assert_eq!(talk.spawner.peers().len(), 1);
    assert!(talk.truncations().is_empty());
    talk.close().await;
}

#[tokio::test]
async fn a_background_task_keeps_the_conversation_from_being_cut() {
    let talk = Conversation::open(cli(true, &[])).await;
    talk.spawner.peers()[0].send(json!({
        "type": "system", "subtype": "task_started", "task_id": "brnc84mb7",
        "description": "Wait for the build", "is_backgrounded": true,
        "task_type": "local_bash", "session_id": talk.session_id,
    }));
    talk.host
        .until(|log| {
            log.iter().any(|entry| {
                matches!(
                    entry,
                    Entry::Event(AgentEvent::ItemUpsert { item })
                        if matches!(item.body, ItemBody::BackgroundTask { .. })
                )
            })
        })
        .await;
    let refused = talk.fork(None).await.unwrap_err();
    assert!(refused.to_string().contains("background task"), "{refused}");
    assert!(talk.rewind(1, false).await.is_err());
    talk.close().await;
}
