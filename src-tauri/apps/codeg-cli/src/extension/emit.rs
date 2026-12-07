//! `codeg-cli extension emit DIR|ID EVENT [--data JSON]` (extensions plan
//! §9.2): delivers an event to one instance (`route::EMIT`). The target is
//! a development folder (`CliTarget::DevPath`, made absolute) or an
//! instance id (`CliTarget::Instance`); the event name must be one
//! `codeg_extension::capability::EventName` knows; `--data` is JSON or
//! `@FILE`. Exit 0 when delivered, 1 when the instance does not subscribe.
//! Stream C2.

use std::io::Write;
use std::path::Path;
use std::str::FromStr;

use codeg_extension::capability::EventName;
use codeg_extension::cli_wire::{CliTarget, EmitRequest};
use codeg_extension::ids::InstanceId;
use codeg_protocol::cli_run::wire::Subtype;
use serde_json::Value;

use crate::args::GlobalArgs;
use crate::connect::Env;
use crate::Failure;

use super::client::{json_line, text_line, HostClient};
use super::dev::runtime_path;
use super::EmitArgs;

/// Runs the command; `Ok` carries the exit code.
pub async fn run(global: &GlobalArgs, args: &EmitArgs, env: &Env) -> Result<i32, Failure> {
    // Both checked before anything is sent, the runtime's hello included.
    let event = event_arg(&args.event)?;
    let payload = json_arg(&args.data)?;
    let client = HostClient::connect(global, env).await?;
    let target = target_of(&args.target, client.conn.remote)?;
    let request = EmitRequest {
        target,
        event,
        payload,
    };
    deliver(&client, &request, args.json, &mut std::io::stdout()).await
}

/// The target a `DIR|ID` argument names: an instance id when it parses as
/// one, else a folder (made absolute when the runtime is local).
pub fn target_of(raw: &str, remote: bool) -> Result<CliTarget, Failure> {
    match InstanceId::from_str(raw) {
        Ok(instance) => Ok(CliTarget::Instance { instance }),
        Err(_) => Ok(CliTarget::DevPath {
            path: runtime_path(Path::new(raw), remote)?,
        }),
    }
}

/// A JSON argument: inline JSON, or `@FILE`.
pub fn json_arg(raw: &str) -> Result<Value, Failure> {
    let (text, what) = match raw.strip_prefix('@') {
        Some(file) => {
            let text = std::fs::read_to_string(file).map_err(|error| {
                Failure::usage(
                    "json_file_unreadable",
                    format!("cannot read {file}: {error}"),
                )
            })?;
            (text, file.to_string())
        }
        None => (raw.to_string(), format!("{raw:?}")),
    };
    serde_json::from_str(&text)
        .map_err(|error| Failure::usage("invalid_json", format!("{what} is not JSON: {error}")))
}

/// An `EVENT` argument: one of the events extensions subscribe to.
pub(super) fn event_arg(raw: &str) -> Result<EventName, Failure> {
    EventName::from_str(raw).map_err(|_| {
        let known = EventName::ALL
            .iter()
            .map(|event| event.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        Failure::usage(
            "unknown_event",
            format!("{raw:?} is not an event extensions get; one of: {known}"),
        )
    })
}

/// How a target is shown to people.
pub(super) fn target_label(target: &CliTarget) -> String {
    match target {
        CliTarget::DevPath { path } => path.clone(),
        CliTarget::Instance { instance } => instance.to_string(),
    }
}

/// Sends the event; an instance that does not subscribe to it is a failure
/// (exit 1).
async fn deliver(
    client: &HostClient,
    request: &EmitRequest,
    json: bool,
    out: &mut dyn Write,
) -> Result<i32, Failure> {
    let answer = client.emit(request).await?;
    let target = target_label(&request.target);
    let event = request.event;
    if !answer.delivered {
        return Err(Failure::new(
            Subtype::ErrorDuringExecution,
            "not_subscribed",
            format!("{target} does not subscribe to {event}: nothing was delivered"),
        )
        .with_next_steps([format!(
            "list {event} under contributes.events in its manifest, with the matching events:* \
             capability"
        )]));
    }
    if json {
        json_line(out, &answer);
    } else {
        text_line(out, &format!("delivered {event} to {target}"));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use codeg_extension::cli_wire::{route, EmitResponse};
    use codeg_extension::testing::cli_wire::{FakeCliServer, FakeReply};
    use serde_json::json;

    use super::super::client::fake_client;
    use super::*;

    #[test]
    fn emit_target_is_a_path_or_an_instance() {
        for raw in ["./board", "board"] {
            match target_of(raw, false).expect("a local folder") {
                CliTarget::DevPath { path } => {
                    let path = Path::new(&path);
                    assert!(path.is_absolute(), "{}", path.display());
                    assert!(path.ends_with("board"), "{}", path.display());
                }
                other => panic!("{raw}: {other:?}"),
            }
        }
        assert_eq!(
            target_of("/abs/board", true).expect("an absolute folder"),
            CliTarget::DevPath {
                path: "/abs/board".to_string()
            }
        );
        assert!(target_of("./board", true).is_err());
        assert_eq!(
            target_of("acme.board", false).expect("an install"),
            CliTarget::Instance {
                instance: "acme.board".parse().expect("valid instance")
            }
        );
        match target_of("dev:acme.board", true).expect("a link") {
            CliTarget::Instance { instance } => assert!(instance.is_dev()),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn emit_sends_the_event_and_reports_delivery() {
        let server = FakeCliServer::start().expect("start the fake runtime");
        server.reply(route::EMIT, FakeReply::ok(EmitResponse { delivered: true }));
        server.reply(
            route::EMIT,
            FakeReply::ok(EmitResponse { delivered: false }),
        );
        let client = fake_client(&server).await;
        let request = EmitRequest {
            target: target_of("dev:acme.board", true).expect("target"),
            event: event_arg("turn.completed").expect("event"),
            payload: json_arg(r#"{"x":1}"#).expect("payload"),
        };

        let mut out: Vec<u8> = Vec::new();
        let code = deliver(&client, &request, false, &mut out)
            .await
            .expect("delivered");
        assert_eq!(code, 0);
        assert_eq!(
            String::from_utf8_lossy(&out),
            "delivered turn.completed to dev:acme.board\n"
        );

        let mut out: Vec<u8> = Vec::new();
        let failure = deliver(&client, &request, false, &mut out)
            .await
            .expect_err("not subscribed");
        assert_eq!(failure.exit_code(), 1);
        assert!(
            failure
                .message
                .contains("does not subscribe to turn.completed"),
            "{}",
            failure.message
        );
        assert!(out.is_empty());

        let body = json!({
            "target": { "kind": "instance", "instance": "dev:acme.board" },
            "event": "turn.completed",
            "payload": { "x": 1 }
        });
        assert_eq!(server.bodies(route::EMIT), vec![body.clone(), body]);
    }

    #[test]
    fn emit_unknown_event_or_bad_json_is_a_usage_error() {
        let failure = event_arg("turn.finished").expect_err("unknown event");
        assert_eq!(failure.exit_code(), 2);
        assert!(
            failure.message.contains("turn.completed"),
            "{}",
            failure.message
        );

        let failure = json_arg("{").expect_err("bad JSON");
        assert_eq!(failure.exit_code(), 2);
        assert_eq!(failure.code, "invalid_json");

        let dir = tempfile::tempdir().expect("temporary directory");
        let missing = dir.path().join("missing.json");
        let failure = json_arg(&format!("@{}", missing.display())).expect_err("no file");
        assert_eq!(failure.exit_code(), 2);
        assert_eq!(failure.code, "json_file_unreadable");

        let file = dir.path().join("data.json");
        std::fs::write(&file, r#"{"issue":"ACME-1"}"#).expect("write");
        assert_eq!(
            json_arg(&format!("@{}", file.display())).expect("from the file"),
            json!({ "issue": "ACME-1" })
        );
        std::fs::write(&file, "not json").expect("write");
        let failure = json_arg(&format!("@{}", file.display())).expect_err("bad file");
        assert_eq!(failure.code, "invalid_json");
        assert_eq!(json_arg("{}").expect("inline"), json!({}));
    }
}
