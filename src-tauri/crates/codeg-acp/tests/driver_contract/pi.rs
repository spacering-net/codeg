//! The Pi driver (`drivers::pi`, D4/D5) in the contract suite: a scripted
//! `pi --mode rpc` per session ([`ScriptedSpawner`]) whose frames have the
//! shapes of `tests/recordings/pi/1.10.0/…`, answering the driver's
//! commands and playing each [`Beat`] as Pi would. The Codeg extension the
//! driver loads is written into a temp dir per session.
//!
//! Pi sessions run one process each, so the only mode is per conversation.
//! Pi's requests are its extensions' dialogs: one opened during a run is
//! that run's and goes with it, one opened between runs names no turn. No
//! dialog names a turn and outlives it, which the scenarios with a turn's
//! requests (`Beat::Work`) need; Pi has no rejoin replay.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use codeg_acp::driver::{create_driver, AgentDriver, DriverContext, DriverError, Fence};
use codeg_acp::drivers::pi::testing::{FakePi, ScriptedSpawner};
use codeg_acp::drivers::pi::{declared_caps, PiFactory};
use codeg_history::item_ids::pi::{self as ids, LiveRef, Part};
use codeg_protocol::agent::{
    AgentInstanceId, CredentialBinding, Failure, FailureClass, ItemId, ResolvedLaunch,
    SessionCapabilities,
};
use codeg_protocol::models::agent::AgentType;
use serde_json::{json, Value};

use crate::harness::{Beat, Call, DriverUnderTest, ProcessMode, SessionUnderTest};
use crate::scenarios::{Grade, Scenario, TurnEndPath};

/// The segment the harness opens its sessions in (`harness::open_session`),
/// which live Pi items are keyed in.
const SEGMENT: &str = "s0";
const PROVIDER: &str = "fixture";
const MODEL: &str = "fixture-model";

/// The Pi driver over a scripted Pi.
pub struct PiUnderTest;

#[async_trait]
impl DriverUnderTest for PiUnderTest {
    fn name(&self) -> &str {
        "pi"
    }

    fn modes(&self) -> Vec<ProcessMode> {
        vec![ProcessMode::PerConversation]
    }

    fn supports(&self, scenario: Scenario) -> Result<(), &'static str> {
        match scenario {
            Scenario::Dispatch(_)
            | Scenario::RepeatedTerminalFrames
            | Scenario::CapabilityHonesty
            | Scenario::TurnEnd(TurnEndPath::ProcessExit) => Ok(()),
            Scenario::UpsertWithoutStart => Err(
                "Pi has no rejoin replay: one process per session, every message starts with \
                 message_start",
            ),
            _ => Err(
                "the scenario needs a request that names its turn and outlives it; a Pi dialog \
                 is its run's, or opened between runs",
            ),
        }
    }

    async fn open(
        &self,
        scenario: Scenario,
        _mode: ProcessMode,
        fence: Fence,
        ctx: DriverContext,
    ) -> Result<Box<dyn SessionUnderTest>, DriverError> {
        let grade = match scenario {
            Scenario::Dispatch(grade) => Some(grade),
            _ => None,
        };
        let native = Arc::new(Mutex::new(Native {
            grade,
            ..Native::default()
        }));
        let spawner = ScriptedSpawner::new({
            let native = native.clone();
            move |pi: FakePi| {
                {
                    let mut state = lock(&native);
                    state.session = pi.arg("--session-id").unwrap_or_default();
                    state.pi = Some(pi.clone());
                }
                let mut commands = pi.commands();
                let native = native.clone();
                tokio::spawn(async move {
                    while let Some(command) = commands.recv().await {
                        answer(&native, &pi, &command);
                    }
                });
            }
        });
        let extension_root = tempfile::tempdir().map_err(|error| {
            DriverError::failed(Failure::new(FailureClass::Other, error.to_string()))
        })?;
        let factory =
            PiFactory::with_spawner(spawner, extension_root.path().join("pi-extension"));
        let driver = create_driver(&factory, fence, launch(), ctx).await?;
        Ok(Box::new(PiSession {
            driver,
            native,
            _extension_root: extension_root,
        }))
    }
}

pub fn launch() -> ResolvedLaunch {
    ResolvedLaunch {
        instance: AgentInstanceId::default_for(AgentType::Pi),
        program: PathBuf::from("pi"),
        // Names only: the scripted Pi reads and writes no files.
        args: ["--mode", "rpc", "--session-dir", "driver-contract-sessions"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        env_set: BTreeMap::new(),
        env_remove: Vec::new(),
        home: BTreeMap::new(),
        credential_binding: CredentialBinding::new("pi:driver-contract"),
        provider_binding: None,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The scripted Pi's side of one session.
#[derive(Default)]
struct Native {
    /// The grade a dispatch scenario plays.
    grade: Option<Grade>,
    pi: Option<FakePi>,
    /// Its `--session-id`.
    session: String,
    /// What `get_entries` answers: one entry per message ended.
    entries: Vec<Value>,
    /// Message timestamps (ms).
    clock: i64,
    /// The op id of the prompt the harness is about to send.
    next_op: Option<String>,
    writes: Vec<String>,
    half_streamed: Vec<ItemId>,
    /// Texts of prompts whose run started and whose user message Pi
    /// delivers only at `Confirm`.
    undelivered: Vec<String>,
}

impl Native {
    fn tick(&mut self) -> i64 {
        self.clock += 1;
        1_800_000_000_000 + self.clock
    }

    /// Persist `message` as Pi does at its `message_end`.
    fn persist(&mut self, message: &Value) {
        let parent = self.entries.last().map(|entry| entry["id"].clone());
        let id = format!("entry{}", self.entries.len() + 1);
        self.entries.push(json!({
            "type": "message",
            "id": id,
            "parentId": parent.unwrap_or(Value::Null),
            "timestamp": "2026-12-22T00:00:00.000Z",
            "message": message,
        }));
    }

    /// Pi delivers a user message.
    fn deliver_user(&mut self, pi: &FakePi, text: &str) {
        let message = json!({
            "role": "user",
            "content": [{"type": "text", "text": text}],
            "timestamp": self.tick(),
        });
        pi.send(&json!({"type": "message_start", "message": message}));
        pi.send(&json!({"type": "message_end", "message": message}));
        self.persist(&message);
    }
}

fn model() -> Value {
    json!({
        "id": MODEL,
        "name": MODEL,
        "provider": PROVIDER,
        "contextWindow": 200_000,
        "reasoning": false,
    })
}

fn assistant(timestamp: i64, content: Value) -> Value {
    json!({
        "role": "assistant",
        "content": content,
        "timestamp": timestamp,
        "provider": PROVIDER,
        "model": MODEL,
    })
}

/// Answer one command the driver wrote.
fn answer(native: &Mutex<Native>, pi: &FakePi, command: &Value) {
    let mut state = lock(native);
    match command["type"].as_str().unwrap_or_default() {
        "get_state" => pi.respond(
            command,
            true,
            json!({
                "sessionId": state.session,
                "sessionFile": null,
                "model": model(),
                "thinkingLevel": "off",
                "isStreaming": false,
                "isCompacting": false,
            }),
        ),
        "get_available_models" => pi.respond(command, true, json!({ "models": [model()] })),
        "get_available_thinking_levels" => {
            pi.respond(command, true, json!({ "levels": ["off"] }))
        }
        "get_entries" => {
            let entries = state.entries.clone();
            pi.respond(command, true, json!({ "entries": entries }));
        }
        "prompt" => {
            let text = command["message"].as_str().unwrap_or_default().to_owned();
            if let Some(op_id) = state.next_op.take() {
                state.writes.push(op_id);
            }
            match state.grade {
                Some(Grade::Rejected) => pi.respond(
                    command,
                    false,
                    json!("Agent is already processing. Specify streamingBehavior ('steer' or \
                           'followUp') to queue the message."),
                ),
                Some(Grade::Handled) => {
                    pi.respond(command, true, json!({ "disposition": "handled" }))
                }
                // Gone with the prompt on the wire, unanswered.
                Some(Grade::Unknown) => pi.exit(),
                // The run starts, its user message comes late (after the
                // driver stopped waiting for it): `Admitted`, then the
                // delivery upgrades it.
                Some(Grade::AdmittedThenAccepted) => {
                    state.undelivered.push(text);
                    pi.respond(command, true, json!({ "disposition": "started" }));
                    pi.send(&json!({"type": "agent_start"}));
                }
                _ => {
                    pi.respond(command, true, json!({ "disposition": "started" }));
                    pi.send(&json!({"type": "agent_start"}));
                    state.deliver_user(pi, &text);
                }
            }
        }
        "clear_queue" => pi.respond(command, true, json!({ "steering": [], "followUp": [] })),
        // An answer to a dialog: Pi sends nothing back.
        "extension_ui_response" => {}
        _ => pi.respond(command, true, Value::Null),
    }
}

struct PiSession {
    driver: Arc<dyn AgentDriver>,
    native: Arc<Mutex<Native>>,
    /// Where the driver writes the Codeg extension; removed with the
    /// session.
    _extension_root: tempfile::TempDir,
}

#[async_trait]
impl SessionUnderTest for PiSession {
    fn driver(&self) -> Arc<dyn AgentDriver> {
        self.driver.clone()
    }

    fn declared(&self) -> SessionCapabilities {
        declared_caps()
    }

    fn prepare(&self, call: Call<'_>) {
        if let Call::Prompt(dispatch) = call {
            lock(&self.native).next_op = Some(dispatch.op_id.clone());
        }
    }

    async fn beat(&self, beat: Beat) {
        let mut state = lock(&self.native);
        let Some(pi) = state.pi.clone() else {
            return;
        };
        match beat {
            // A tool call running, and the next message half-streamed when
            // the process goes. `message_update` carries no `message`, as
            // Pi sends it.
            Beat::Work(_) => {
                let at = state.tick();
                let call = json!({
                    "type": "toolCall",
                    "id": "call-1",
                    "name": "bash",
                    "arguments": {"command": "cargo test"},
                });
                pi.send(&json!({"type": "message_start", "message": assistant(at, json!([]))}));
                pi.send(&json!({
                    "type": "message_update",
                    "assistantMessageEvent": {
                        "type": "toolcall_start",
                        "contentIndex": 0,
                        "id": "call-1",
                        "toolName": "bash",
                    },
                }));
                pi.send(&json!({
                    "type": "message_update",
                    "assistantMessageEvent": {
                        "type": "toolcall_end",
                        "contentIndex": 0,
                        "toolCall": call,
                    },
                }));
                let mut ended = assistant(at, json!([call]));
                ended["stopReason"] = json!("toolUse");
                ended["usage"] = json!({"totalTokens": 1200});
                pi.send(&json!({"type": "message_end", "message": ended}));
                state.persist(&ended);
                pi.send(&json!({
                    "type": "tool_execution_start",
                    "toolCallId": "call-1",
                    "toolName": "bash",
                    "args": {"command": "cargo test"},
                }));
                let next = state.tick();
                pi.send(&json!({"type": "message_start", "message": assistant(next, json!([]))}));
                pi.send(&json!({
                    "type": "message_update",
                    "assistantMessageEvent": {
                        "type": "text_delta",
                        "contentIndex": 0,
                        "delta": "Running the tests",
                    },
                }));
                let draft = ids::live_id(
                    SEGMENT,
                    &state.session,
                    LiveRef::Message {
                        role: "assistant",
                        timestamp: next,
                    },
                    Part::Content(0),
                );
                state.half_streamed.push(draft);
            }
            Beat::End(_, TurnEndPath::EndTurn) => {
                let at = state.tick();
                let reply = "All tests pass.";
                let content = json!([{"type": "text", "text": reply}]);
                pi.send(&json!({"type": "message_start", "message": assistant(at, json!([]))}));
                pi.send(&json!({
                    "type": "message_update",
                    "assistantMessageEvent": {
                        "type": "text_delta",
                        "contentIndex": 0,
                        "delta": reply,
                    },
                }));
                pi.send(&json!({
                    "type": "message_update",
                    "assistantMessageEvent": {
                        "type": "text_end",
                        "contentIndex": 0,
                        "content": reply,
                    },
                }));
                let mut ended = assistant(at, content);
                ended["stopReason"] = json!("stop");
                ended["usage"] = json!({"totalTokens": 1400});
                pi.send(&json!({"type": "message_end", "message": ended}));
                state.persist(&ended);
                pi.send(&json!({"type": "agent_end", "messages": []}));
                pi.send(&json!({"type": "agent_settled", "aborted": false}));
            }
            // Out of credits: the catalog's `insufficient_quota` pattern.
            Beat::End(_, TurnEndPath::Failure) => {
                let at = state.tick();
                let mut ended = assistant(at, json!([]));
                ended["stopReason"] = json!("error");
                ended["errorMessage"] = json!(
                    r#"fixture API error (429): {"error":{"code":"insufficient_quota"}}"#
                );
                pi.send(&json!({"type": "message_start", "message": assistant(at, json!([]))}));
                pi.send(&json!({"type": "message_end", "message": ended}));
                state.persist(&ended);
                pi.send(&json!({"type": "agent_end", "messages": []}));
                pi.send(&json!({"type": "agent_settled", "aborted": false}));
            }
            Beat::End(_, TurnEndPath::ProcessExit) => pi.exit(),
            // `agent_end` again: Pi's run ends only at `agent_settled`, which
            // a run sends once.
            Beat::RepeatEnd(_) => {
                pi.send(&json!({"type": "turn_end"}));
                pi.send(&json!({"type": "agent_end", "messages": []}));
            }
            Beat::Confirm(_, _) => {
                let text = if state.undelivered.is_empty() {
                    pi.send(&json!({"type": "agent_start"}));
                    "Run the tests.".to_owned()
                } else {
                    state.undelivered.remove(0)
                };
                state.deliver_user(&pi, &text);
            }
            // Not in the scenarios Pi plays (`supports`).
            Beat::End(_, TurnEndPath::Cancel | TurnEndPath::Superseded)
            | Beat::AgentTurn
            | Beat::Aside
            | Beat::Rejoin(_) => {}
        }
    }

    fn writes(&self) -> Vec<String> {
        lock(&self.native).writes.clone()
    }

    fn half_streamed(&self) -> Vec<ItemId> {
        lock(&self.native).half_streamed.clone()
    }
}
