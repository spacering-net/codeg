//! claude driver: `remote_control` (task D8).
//!
//! Claude Remote Control (DESIGN §3.3): the CLI bridges the session to
//! claude.ai/code and the Claude app. Codeg asks for it with the host's
//! `remote_control{enabled, name?}` control request; the answer carries the
//! `session_url`. The state goes out as the `session.patch`
//! `remote_control` (`null` when off).
//!
//! - `/remote-control [name]` and `/remote-control off` are not in the
//!   CLI's SDK command list, so the prompt path runs them here
//!   ([`command_for`] tells a prompt that is one).
//! - When `initialize` says the session starts with it
//!   (`remote_control_auto_enable`), [`start_at_startup`] connects it.
//! - The CLI refusing (`refusal_cause: not_first_party` behind a custom
//!   `ANTHROPIC_BASE_URL`, a policy, …) is a warning notice in the
//!   transcript, not an error: the session works on without it.
//!
//! `ask_remote_control` (the host forwarding an elicitation to the Remote
//! Control device) is not used: Codeg answers elicitations on its own
//! cards.

use std::collections::BTreeMap;

use codeg_history::item_ids::claude::PROVIDER;
use codeg_protocol::agent::{
    AgentEvent, Item, ItemBody, ItemId, ItemStatus, NoticeSeverity, RemoteControl, TurnId,
};
use serde_json::{Map, Value};

use super::control::{ControlChannel, ControlError, CONTROL_TIMEOUT};
use super::options::{Options, REMOTE_CONTROL_COMMAND};
use super::ClaudeSession;
use crate::driver::DriverError;

/// What `/remote-control` asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteControlCommand {
    /// Connect (again, if on already), optionally naming the session.
    Connect { name: Option<String> },
    Disconnect,
}

/// How a Remote Control request went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteControlOutcome {
    On(RemoteControl),
    Off,
    /// The CLI refused: its words and its cause (`not_first_party`, …). A
    /// warning notice says so in the transcript.
    Unavailable {
        message: String,
        cause: Option<String>,
    },
}

/// `/remote-control [name]` or `/remote-control off`, as typed; `None` for
/// any other text.
pub fn parse_command(text: &str) -> Option<RemoteControlCommand> {
    let rest = text
        .trim()
        .strip_prefix('/')?
        .strip_prefix(REMOTE_CONTROL_COMMAND)?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let argument = rest.trim();
    Some(if argument.eq_ignore_ascii_case("off") {
        RemoteControlCommand::Disconnect
    } else {
        RemoteControlCommand::Connect {
            name: (!argument.is_empty()).then(|| argument.to_string()),
        }
    })
}

/// The Remote Control command a prompt of `text` is, for Codeg to run
/// instead of sending it; `None` when it is none, or the CLI offers a
/// command of that name itself.
pub fn command_for(session: &ClaudeSession, text: &str) -> Option<RemoteControlCommand> {
    let command = parse_command(text)?;
    if session.options().cli_offers_command(REMOTE_CONTROL_COMMAND) {
        return None;
    }
    Some(command)
}

/// Run `command`; a notice the CLI refused belongs to `turn_id`.
pub async fn set_remote_control(
    session: &ClaudeSession,
    command: RemoteControlCommand,
    turn_id: Option<TurnId>,
) -> Result<RemoteControlOutcome, DriverError> {
    let target = Target::of(session);
    target.run(command, false, turn_id).await
}

/// Connect Remote Control when `initialize` says the session starts with
/// it; `None` when it doesn't.
pub async fn start_at_startup(
    session: &ClaudeSession,
) -> Option<Result<RemoteControlOutcome, DriverError>> {
    let asked = session
        .initialize_response()
        .and_then(|response| response.raw.get("remote_control_auto_enable"))
        .and_then(Value::as_bool)
        == Some(true);
    if !asked {
        return None;
    }
    let command = RemoteControlCommand::Connect { name: None };
    Some(Target::of(session).run(command, true, None).await)
}

/// What a Remote Control request needs of the session.
struct Target<'a> {
    options: &'a Options,
    control: &'a ControlChannel,
    segment: &'a str,
    session_id: &'a str,
}

impl<'a> Target<'a> {
    fn of(session: &'a ClaudeSession) -> Self {
        Self {
            options: session.options(),
            control: session.control(),
            segment: session.segment(),
            session_id: session.session_id(),
        }
    }

    async fn run(
        &self,
        command: RemoteControlCommand,
        at_startup: bool,
        turn_id: Option<TurnId>,
    ) -> Result<RemoteControlOutcome, DriverError> {
        let mut fields = Map::new();
        let enabled = matches!(command, RemoteControlCommand::Connect { .. });
        fields.insert("enabled".to_string(), Value::Bool(enabled));
        if let RemoteControlCommand::Connect { name: Some(name) } = &command {
            fields.insert("name".to_string(), Value::from(name.as_str()));
        }
        let reply = self
            .control
            .request("remote_control", fields, CONTROL_TIMEOUT)
            .await;
        match reply {
            Ok(reply) if enabled => {
                let state = RemoteControl {
                    session_url: reply
                        .payload
                        .get("session_url")
                        .and_then(Value::as_str)
                        .filter(|url| !url.is_empty())
                        .map(str::to_string),
                    at_startup,
                };
                self.options.set_remote_control(Some(state.clone()));
                Ok(RemoteControlOutcome::On(state))
            }
            Ok(_) => {
                self.options.set_remote_control(None);
                Ok(RemoteControlOutcome::Off)
            }
            Err(ControlError::Refused {
                message,
                refusal_cause,
                ..
            }) => {
                let text = if enabled {
                    "Could not start Remote Control"
                } else {
                    "Could not stop Remote Control"
                };
                self.notice(text, &message, turn_id);
                Ok(RemoteControlOutcome::Unavailable {
                    message,
                    cause: refusal_cause,
                })
            }
            Err(error) => Err(DriverError::failed(error.into_failure())),
        }
    }

    fn notice(&self, text: &str, detail: &str, turn_id: Option<TurnId>) {
        let id = ItemId::new(format!(
            "{}:{PROVIDER}:{}:~rc:{}",
            self.segment,
            self.session_id,
            uuid::Uuid::new_v4()
        ));
        self.options.emit(AgentEvent::ItemUpsert {
            item: Item {
                id,
                turn_id,
                parent_id: None,
                status: ItemStatus::Completed,
                at: Some(chrono::Utc::now()),
                body: ItemBody::Notice {
                    severity: NoticeSeverity::Warning,
                    text: text.to_string(),
                    detail: (!detail.is_empty()).then(|| detail.to_string()),
                    code: None,
                    params: BTreeMap::new(),
                },
            },
        });
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use codeg_protocol::agent::SessionPatch;
    use serde_json::json;

    use super::super::control::NoHandler;
    use super::super::launch::ClaudeLaunch;
    use super::super::transport::memory::{control_success, MemorySpawner, Responder};
    use super::super::transport::{FrameRouter, Outbox, ProcessExit, StdoutFrame, Transport};
    use super::*;
    use crate::driver::fake::FakeHost;
    use crate::driver::process::LaunchSpec;
    use crate::driver::Fence;

    const FENCE: Fence = Fence(1);

    #[test]
    fn the_command_is_parsed_as_the_adapter_did() {
        assert_eq!(
            parse_command("/remote-control"),
            Some(RemoteControlCommand::Connect { name: None })
        );
        assert_eq!(
            parse_command("  /remote-control   My laptop \n"),
            Some(RemoteControlCommand::Connect {
                name: Some("My laptop".to_string())
            })
        );
        assert_eq!(
            parse_command("/remote-control OFF"),
            Some(RemoteControlCommand::Disconnect)
        );
        assert_eq!(parse_command("/remote-controller"), None);
        assert_eq!(parse_command("remote-control"), None);
        assert_eq!(parse_command("please /remote-control"), None);
    }

    struct Route(Arc<ControlChannel>);

    impl FrameRouter for Route {
        fn on_frame(&self, frame: StdoutFrame) {
            let _ = self.0.route(frame);
        }
        fn on_exit(&self, exit: &ProcessExit) {
            self.0.on_exit(exit);
        }
    }

    struct Rig {
        host: Arc<FakeHost>,
        options: Options,
        control: Arc<ControlChannel>,
        transport: Transport,
        spawner: MemorySpawner,
    }

    impl Rig {
        fn new(responder: Responder) -> Self {
            let host = FakeHost::new(FENCE);
            let launch = ClaudeLaunch {
                spec: LaunchSpec {
                    program: PathBuf::from("claude-fixture"),
                    args: Vec::new(),
                    env: Vec::new(),
                    current_dir: None,
                },
                session_id: Some("sess".to_string()),
                files_dir: None,
                files: Vec::new(),
            };
            let options = Options::new(FENCE, host.context(), &launch);
            let spawner = MemorySpawner::new(responder);
            let (outbox, pipe) = Outbox::new();
            let control = Arc::new(ControlChannel::new(outbox, Arc::new(NoHandler)));
            let transport =
                Transport::start(spawner.open(), pipe, Arc::new(Route(Arc::clone(&control))));
            Self {
                host,
                options,
                control,
                transport,
                spawner,
            }
        }

        fn target(&self) -> Target<'_> {
            Target {
                options: &self.options,
                control: &self.control,
                segment: "s0",
                session_id: "sess",
            }
        }

        fn sent(&self) -> Vec<Value> {
            self.spawner.peers()[0]
                .received()
                .into_iter()
                .map(|frame| frame["request"].clone())
                .collect()
        }

        fn patches(&self) -> Vec<SessionPatch> {
            self.host
                .log()
                .events
                .into_iter()
                .filter_map(|event| match event {
                    AgentEvent::SessionPatch { patch } => Some(*patch),
                    _ => None,
                })
                .collect()
        }

        fn notices(&self) -> Vec<Item> {
            self.host
                .log()
                .events
                .into_iter()
                .filter_map(|event| match event {
                    AgentEvent::ItemUpsert { item } => Some(item),
                    _ => None,
                })
                .collect()
        }
    }

    /// The recorded refusal (2.1.352 `remote-control`, behind a gateway).
    fn recorded_refusal() -> Responder {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/recordings/claude/2.1.352/remote-control/wire.ndjson");
        let refusal = std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .map(|record| record["line"].clone())
            .find(|line| line["response"]["refusal_cause"] == "not_first_party")
            .unwrap();
        Arc::new(move |frame: &Value| {
            let mut answer = refusal.clone();
            answer["response"]["request_id"] = frame["request_id"].clone();
            vec![answer]
        })
    }

    #[tokio::test]
    async fn a_not_first_party_refusal_is_a_notice_not_an_error() {
        let rig = Rig::new(recorded_refusal());
        let outcome = rig
            .target()
            .run(
                RemoteControlCommand::Connect { name: None },
                false,
                Some(TurnId::new("t1")),
            )
            .await
            .unwrap();
        let RemoteControlOutcome::Unavailable { message, cause } = outcome else {
            panic!("Remote Control was not refused")
        };
        assert_eq!(cause.as_deref(), Some("not_first_party"));
        assert!(message.contains("api.anthropic.com"), "{message}");
        assert_eq!(rig.sent()[0], json!({ "subtype": "remote_control", "enabled": true }));

        let notices = rig.notices();
        assert_eq!(notices.len(), 1);
        let notice = &notices[0];
        assert!(notice.id.as_str().starts_with("s0:claude:sess:~rc:"));
        assert_eq!(notice.turn_id, Some(TurnId::new("t1")));
        let ItemBody::Notice {
            severity,
            text,
            detail,
            ..
        } = &notice.body
        else {
            panic!("{:?}", notice.body)
        };
        assert_eq!(*severity, NoticeSeverity::Warning);
        assert_eq!(text, "Could not start Remote Control");
        assert_eq!(detail.as_deref(), Some(message.as_str()));
        assert!(rig.patches().is_empty(), "the state didn't change");
        rig.transport.close().await;
    }

    #[tokio::test]
    async fn connecting_and_disconnecting_patch_the_state() {
        let rig = Rig::new(Arc::new(|frame: &Value| {
            let id = frame["request_id"].as_str().unwrap_or_default();
            let answer = if frame["request"]["enabled"] == true {
                json!({
                    "session_url": "https://claude.ai/code/session_1",
                    "bridge_session_id": "b1",
                })
            } else {
                json!({})
            };
            vec![control_success(id, answer)]
        }));
        let on = rig
            .target()
            .run(
                RemoteControlCommand::Connect {
                    name: Some("Desk".to_string()),
                },
                true,
                None,
            )
            .await
            .unwrap();
        let state = RemoteControl {
            session_url: Some("https://claude.ai/code/session_1".to_string()),
            at_startup: true,
        };
        assert_eq!(on, RemoteControlOutcome::On(state.clone()));
        assert_eq!(
            rig.sent()[0],
            json!({ "subtype": "remote_control", "enabled": true, "name": "Desk" })
        );
        assert_eq!(rig.options.remote_control(), Some(state.clone()));
        assert_eq!(rig.patches()[0].remote_control, Some(Some(state)));

        let off = rig
            .target()
            .run(RemoteControlCommand::Disconnect, false, None)
            .await
            .unwrap();
        assert_eq!(off, RemoteControlOutcome::Off);
        assert_eq!(rig.sent()[1], json!({ "subtype": "remote_control", "enabled": false }));
        assert_eq!(rig.patches()[1].remote_control, Some(None));
        assert!(rig.notices().is_empty());
        rig.transport.close().await;
    }
}
