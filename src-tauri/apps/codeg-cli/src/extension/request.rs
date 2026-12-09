//! `codeg-cli extension request DIR|ID PANEL NAME [--input JSON]`
//! (extensions plan §9.2): calls a panel's request handler
//! (`route::REQUEST`) and prints its result; an extension error
//! (`CallOutcome::Error`) is printed and exits 1. Targets as in `emit`.
//! Stream C2.

use std::io::Write;

use codeg_extension::cli_wire::{CallOutcome, PanelCallRequest};
use codeg_protocol::cli_run::wire::Subtype;

use crate::args::GlobalArgs;
use crate::connect::Env;
use crate::Failure;

use super::client::{json_line, text_line, HostClient};
use super::emit::{json_arg, target_of};
use super::RequestArgs;

/// Runs the command; `Ok` carries the exit code.
pub async fn run(global: &GlobalArgs, args: &RequestArgs, env: &Env) -> Result<i32, Failure> {
    // Checked before anything is sent.
    let input = args.input.as_deref().map(json_arg).transpose()?;
    let client = HostClient::connect(global, env).await?;
    let request = PanelCallRequest {
        target: target_of(&args.target, client.conn.remote)?,
        panel: args.panel.clone(),
        name: args.name.clone(),
        input,
    };
    call(&client, &request, args.json, &mut std::io::stdout()).await
}

/// Calls the handler and prints its result; its error is a failure
/// (exit 1) carrying the extension's code and message.
async fn call(
    client: &HostClient,
    request: &PanelCallRequest,
    json: bool,
    out: &mut dyn Write,
) -> Result<i32, Failure> {
    let answer = client.panel_request(request).await?;
    match answer.outcome {
        CallOutcome::Ok { value } => {
            if json {
                json_line(out, &value);
            } else {
                let pretty = serde_json::to_string_pretty(&value).unwrap_or_default();
                text_line(out, &pretty);
            }
            Ok(0)
        }
        CallOutcome::Error { error } => {
            let panel = &request.panel;
            let name = &request.name;
            let code = error.code;
            let message = &error.message;
            Err(Failure::new(
                Subtype::ErrorDuringExecution,
                code.name(),
                format!("{panel}/{name} answered with an error ({code}): {message}"),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use codeg_extension::cli_wire::{route, PanelCallResponse};
    use codeg_extension::testing::cli_wire::{FakeCliServer, FakeReply};
    use codeg_extension::ExtError;
    use serde_json::json;

    use super::super::client::fake_client;
    use super::*;

    fn request() -> PanelCallRequest {
        PanelCallRequest {
            target: target_of("dev:acme.board", true).expect("target"),
            panel: "board".to_string(),
            name: "refresh".to_string(),
            input: Some(json!({ "column": "todo" })),
        }
    }

    #[tokio::test]
    async fn request_prints_the_handlers_result() {
        let server = FakeCliServer::start().expect("start the fake runtime");
        let outcome = CallOutcome::Ok {
            value: json!({ "moved": true }),
        };
        server.reply_always(route::REQUEST, FakeReply::ok(PanelCallResponse { outcome }));
        let client = fake_client(&server).await;

        let mut out: Vec<u8> = Vec::new();
        let code = call(&client, &request(), true, &mut out)
            .await
            .expect("answered");
        assert_eq!(code, 0);
        assert_eq!(String::from_utf8_lossy(&out), "{\"moved\":true}\n");

        let mut out: Vec<u8> = Vec::new();
        call(&client, &request(), false, &mut out)
            .await
            .expect("answered");
        let printed: serde_json::Value = serde_json::from_slice(&out).expect("JSON");
        assert_eq!(printed, json!({ "moved": true }));

        assert_eq!(
            server.bodies(route::REQUEST)[0],
            json!({
                "target": { "kind": "instance", "instance": "dev:acme.board" },
                "panel": "board",
                "name": "refresh",
                "input": { "column": "todo" }
            })
        );
    }

    #[tokio::test]
    async fn request_extension_error_exits_one() {
        let server = FakeCliServer::start().expect("start the fake runtime");
        let outcome = CallOutcome::Error {
            error: ExtError::not_found("no such issue"),
        };
        server.reply(route::REQUEST, FakeReply::ok(PanelCallResponse { outcome }));
        let client = fake_client(&server).await;

        let mut out: Vec<u8> = Vec::new();
        let failure = call(&client, &request(), false, &mut out)
            .await
            .expect_err("the handler failed");
        assert_eq!(failure.exit_code(), 1);
        assert_eq!(failure.code, "not_found");
        assert!(
            failure.message.contains("no such issue"),
            "{}",
            failure.message
        );
        assert!(
            failure.message.contains("board/refresh"),
            "{}",
            failure.message
        );
        assert!(out.is_empty());
    }
}
