//! Extension tools, on the companion side (extensions plan §7.7; plan deltas
//! D9). Owner after wave 0: P2.
//!
//! The companion knows nothing about extensions: the parent binds a fixed set
//! of tools to this launch's token when it injects the companion, and adds the
//! `extension_tools` feature word
//! ([`codeg_protocol::acp::delegation::transport::EXTENSION_TOOLS_FEATURE`]).
//! With it:
//!
//! - `tools/list` appends what [`list_tools`] asks the parent for
//!   (`ListExtensionTools`), after the embedded tools;
//! - `tools/call` of any `ext_…` name goes to the parent (`CallExtensionTool`,
//!   built by [`call_request`]), which resolves the name against its binding
//!   and answers an `ExtensionToolCallOutcome`; [`render_call_result`] turns it
//!   into the MCP result. One render function serves every tool: the outcome
//!   carries its text and structured content, so no per-tool schema is needed
//!   here (output validation happens in the parent);
//! - a cancelled call drops its round trip; the parent takes the closed socket
//!   as the cancel. The call is registered without an `external_handle`: the
//!   companion's cancel path sends a handle to the *delegation* cancel
//!   (`BrokerMessage::Cancel`), which is not where an extension call lives,
//!   and closing the socket already reaches the parent at once.
//!
//! Without the word, `CompanionFeatures::allows_tool` refuses every `ext_…`
//! name and nothing here runs. This crate depends only on `codeg-protocol`
//! (D9): the wire types live there.

use std::time::Duration;

use serde_json::{json, Value};

use codeg_protocol::acp::delegation::transport::{
    client_list_extension_tools_round_trip, BrokerCallExtensionToolRequest,
    BrokerListExtensionToolsRequest, ExtensionToolCallOutcome, ExtensionToolDescriptor,
    ExtensionToolList, EXTENSION_TOOL_NAME_PREFIX,
};

use crate::companion::CompanionContext;

/// Upper bound on asking the parent for this launch's extension tools, as
/// for `submit_result`'s schema.
const LIST_BUDGET: Duration = Duration::from_secs(5);

/// What the model reads when the parent's answer cannot be read at all.
const UNREADABLE_OUTCOME: &str =
    "The extension tool call returned an answer Codeg could not read. Try again, or start a new session.";

/// Whether `name` is in the extension tool namespace.
pub fn is_extension_tool_name(name: &str) -> bool {
    name.starts_with(EXTENSION_TOOL_NAME_PREFIX)
}

/// The extension tools bound to this launch, as MCP `tools/list` entries
/// ([`tool_entry`]). Asked of the parent once per `tools/list`; the parent's
/// binding is fixed for the launch, so the answer does not change. An
/// unreachable parent, or one that predates the message, means no extension
/// tools — never a failed `tools/list`. Bounded like the other probes (a few
/// seconds).
pub async fn list_tools(ctx: &CompanionContext) -> Vec<Value> {
    list_tools_within(ctx, LIST_BUDGET).await
}

/// [`list_tools`] with an explicit budget.
async fn list_tools_within(ctx: &CompanionContext, budget: Duration) -> Vec<Value> {
    let req = BrokerListExtensionToolsRequest {
        token: ctx.token.clone(),
    };
    let resp = match tokio::time::timeout(
        budget,
        client_list_extension_tools_round_trip(&ctx.socket_path, &req),
    )
    .await
    {
        Ok(Ok(resp)) => resp,
        // Timed out, unreachable, or a parent that dropped a message it
        // cannot decode.
        Ok(Err(_)) | Err(_) => return Vec::new(),
    };
    let Ok(list) = serde_json::from_value::<ExtensionToolList>(resp.outcome) else {
        return Vec::new();
    };
    list.tools
        .iter()
        // Only names this companion routes back to the parent.
        .filter(|descriptor| is_extension_tool_name(&descriptor.name))
        .map(tool_entry)
        .collect()
}

/// The MCP `tools/list` entry of one bound tool:
/// `{name, description, inputSchema, outputSchema?}`.
pub fn tool_entry(descriptor: &ExtensionToolDescriptor) -> Value {
    let mut entry = serde_json::Map::new();
    entry.insert("name".to_owned(), Value::String(descriptor.name.clone()));
    entry.insert(
        "description".to_owned(),
        Value::String(descriptor.description.clone()),
    );
    entry.insert("inputSchema".to_owned(), descriptor.input_schema.clone());
    if let Some(output) = &descriptor.output_schema {
        entry.insert("outputSchema".to_owned(), output.clone());
    }
    Value::Object(entry)
}

/// The broker request for one call of `tool` with `arguments`, under this
/// launch's token, with a fresh handle. MCP lets a client leave `arguments`
/// out (the dispatcher then passes `null`): that is an empty argument object,
/// which the parent checks against the tool's input schema like any other.
pub fn call_request(
    ctx: &CompanionContext,
    tool: &str,
    arguments: Value,
) -> BrokerCallExtensionToolRequest {
    let arguments = if arguments.is_null() {
        Value::Object(serde_json::Map::new())
    } else {
        arguments
    };
    BrokerCallExtensionToolRequest {
        token: ctx.token.clone(),
        tool: tool.to_owned(),
        arguments,
        external_handle: uuid::Uuid::new_v4().to_string(),
    }
}

/// Maps a serialized `ExtensionToolCallOutcome` into the MCP `tools/call`
/// result: `completed` is the text in `content` plus `structuredContent` when
/// there is one; `failed` and `refused` are `isError: true` with the message
/// or reason as text, which the model reads and can act on. A function
/// pointer, as `register_and_spawn` takes.
pub fn render_call_result(outcome: &Value) -> Value {
    match serde_json::from_value::<ExtensionToolCallOutcome>(outcome.clone()) {
        Ok(ExtensionToolCallOutcome::Completed { text, structured }) => {
            let mut result = serde_json::Map::new();
            result.insert(
                "content".to_owned(),
                json!([{ "type": "text", "text": text }]),
            );
            if let Some(structured) = structured {
                result.insert("structuredContent".to_owned(), structured);
            }
            Value::Object(result)
        }
        Ok(ExtensionToolCallOutcome::Failed { message }) => error_result(&message),
        Ok(ExtensionToolCallOutcome::Refused { reason }) => error_result(&reason),
        Err(_) => error_result(UNREADABLE_OUTCOME),
    }
}

/// An MCP tool error the model reads.
fn error_result(text: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    use std::sync::{Arc, Mutex};

    #[cfg(unix)]
    use crate::companion::{
        dispatch_line, AssistantSupportProbe, CompanionFeatures, InflightCalls, LineAction,
    };
    #[cfg(unix)]
    use codeg_protocol::acp::delegation::transport::BrokerMessage;

    // The tests that need a parent listen on a Unix socket, like the
    // companion's own; the rendering test runs everywhere.
    #[cfg(unix)]
    fn ctx_on(socket_path: &str, features: &str) -> CompanionContext {
        CompanionContext {
            parent_connection_id: "p1".into(),
            socket_path: socket_path.to_owned(),
            token: "tok".into(),
            features: CompanionFeatures::parse(Some(features)),
            custom_agents: Vec::new(),
            disabled_agents: Vec::new(),
            assistant_support: AssistantSupportProbe::default(),
            assistant_roster: Default::default(),
            result_schema: Default::default(),
        }
    }

    #[cfg(unix)]
    fn bound_tools() -> Value {
        serde_json::to_value(ExtensionToolList {
            tools: vec![
                ExtensionToolDescriptor {
                    name: "ext_board__search".into(),
                    description: "Search cards".into(),
                    input_schema: json!({ "type": "object" }),
                    output_schema: None,
                },
                ExtensionToolDescriptor {
                    name: "ext_jira__get".into(),
                    description: "Read an issue".into(),
                    input_schema: json!({
                        "type": "object",
                        "properties": { "key": { "type": "string" } }
                    }),
                    output_schema: Some(json!({ "type": "object" })),
                },
            ],
        })
        .unwrap()
    }

    /// A fake parent answering every connection through `answer` (`None`
    /// drops the connection without a reply); records every message.
    #[cfg(unix)]
    fn fake_parent(
        dir: &tempfile::TempDir,
        answer: impl Fn(&BrokerMessage) -> Option<Value> + Send + Sync + 'static,
    ) -> (String, Arc<Mutex<Vec<BrokerMessage>>>) {
        use codeg_protocol::acp::delegation::transport::{read_frame, write_frame, BrokerResponse};
        use tokio::net::UnixListener;
        let sock = dir.path().join("ext.sock").to_string_lossy().to_string();
        let listener = UnixListener::bind(&sock).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_by_parent = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut conn, _)) = listener.accept().await {
                let Ok(msg) = read_frame::<_, BrokerMessage>(&mut conn).await else {
                    continue;
                };
                seen_by_parent.lock().unwrap().push(msg.clone());
                if let Some(outcome) = answer(&msg) {
                    let _ = write_frame(&mut conn, &BrokerResponse { outcome }).await;
                }
            }
        });
        (sock, seen)
    }

    #[cfg(unix)]
    fn kinds(seen: &Arc<Mutex<Vec<BrokerMessage>>>) -> Vec<String> {
        seen.lock()
            .unwrap()
            .iter()
            .map(|msg| {
                serde_json::to_value(msg).unwrap()["kind"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect()
    }

    #[cfg(unix)]
    async fn tools_list(ctx: &CompanionContext) -> Vec<String> {
        let line = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;
        let LineAction::Respond(resp) =
            dispatch_line(ctx, Arc::new(InflightCalls::new()), line).await
        else {
            panic!("tools/list answers at once");
        };
        resp.result.unwrap()["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect()
    }

    #[cfg(unix)]
    fn call_line(id: u64, name: &str, arguments: Value) -> String {
        json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        })
        .to_string()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ext_tools_companion_lists_bound_tools_after_the_builtin_ones() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let (sock, seen) = fake_parent(&dir, |msg| match msg {
            // A parent without assistants, so the delegation schema stays
            // the embedded one.
            BrokerMessage::Ping => Some(json!({ "ok": true })),
            BrokerMessage::ListExtensionTools(req) => {
                assert_eq!(req.token, "tok");
                Some(bound_tools())
            }
            _ => None,
        });
        let ctx = ctx_on(&sock, "delegation,extension_tools");
        let line = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;
        let LineAction::Respond(resp) =
            dispatch_line(&ctx, Arc::new(InflightCalls::new()), line).await
        else {
            panic!("tools/list answers at once");
        };
        let tools = resp.result.unwrap()["tools"].as_array().unwrap().clone();
        let names: Vec<&str> = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        let n = names.len();
        assert!(n > 2, "{names:?}");
        assert!(names.contains(&"delegate_to_agent"), "{names:?}");
        assert_eq!(&names[n - 2..], ["ext_board__search", "ext_jira__get"]);
        assert!(names[..n - 2]
            .iter()
            .all(|name| !is_extension_tool_name(name)));

        assert_eq!(
            tools[n - 2],
            json!({
                "name": "ext_board__search",
                "description": "Search cards",
                "inputSchema": { "type": "object" }
            })
        );
        assert_eq!(tools[n - 1]["outputSchema"], json!({ "type": "object" }));
        assert_eq!(
            tools[n - 1]["inputSchema"]["properties"]["key"]["type"],
            "string"
        );
        assert!(kinds(&seen).contains(&"list_extension_tools".to_owned()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ext_tools_companion_hides_extension_tools_without_the_feature_word() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let (sock, seen) = fake_parent(&dir, |msg| match msg {
            BrokerMessage::Ping => Some(json!({ "ok": true })),
            BrokerMessage::ListExtensionTools(_) => Some(bound_tools()),
            _ => None,
        });
        let ctx = ctx_on(&sock, "delegation");
        assert!(!ctx.features.extension_tools);
        let names = tools_list(&ctx).await;
        assert!(names.iter().all(|name| !is_extension_tool_name(name)));

        let action = dispatch_line(
            &ctx,
            Arc::new(InflightCalls::new()),
            &call_line(3, "ext_board__search", json!({})),
        )
        .await;
        let LineAction::Respond(resp) = action else {
            panic!("an unknown tool is refused at once");
        };
        let error = resp.error.expect("unknown tool");
        assert_eq!(error.code, -32602);
        assert!(error.message.contains("unknown tool"), "{}", error.message);

        let kinds = kinds(&seen);
        assert!(
            !kinds.contains(&"list_extension_tools".to_owned()),
            "{kinds:?}"
        );
        assert!(
            !kinds.contains(&"call_extension_tool".to_owned()),
            "{kinds:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ext_tools_companion_routes_ext_names_to_the_host() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let (sock, seen) = fake_parent(&dir, |msg| match msg {
            BrokerMessage::CallExtensionTool(_) => Some(json!({
                "status": "completed",
                "text": "{\"hits\":1}",
                "structured": { "hits": 1 }
            })),
            _ => None,
        });
        let ctx = ctx_on(&sock, "extension_tools");
        let action = dispatch_line(
            &ctx,
            Arc::new(InflightCalls::new()),
            &call_line(4, "ext_board__search", json!({ "q": "bug" })),
        )
        .await;
        let LineAction::Spawn(call) = action else {
            panic!("an extension tool call is spawned");
        };
        let result = call.future.await;
        let resp = result.response.expect("a response");
        let body = resp.result.expect("a result");
        assert_eq!(body["content"][0]["text"], "{\"hits\":1}");
        assert_eq!(body["structuredContent"], json!({ "hits": 1 }));
        assert!(body.get("isError").is_none());

        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 1);
        match &seen[0] {
            BrokerMessage::CallExtensionTool(req) => {
                assert_eq!(req.token, "tok");
                assert_eq!(req.tool, "ext_board__search");
                assert_eq!(req.arguments, json!({ "q": "bug" }));
                assert!(!req.external_handle.is_empty());
            }
            other => panic!("expected CallExtensionTool, got {other:?}"),
        }
        // A fresh handle per call; omitted arguments are an empty object.
        let ctx_b = ctx_on("/nonexistent", "extension_tools");
        let first = call_request(&ctx_b, "ext_a__b", Value::Null);
        let second = call_request(&ctx_b, "ext_a__b", json!({ "k": 1 }));
        assert_ne!(first.external_handle, second.external_handle);
        assert_eq!(first.arguments, json!({}));
        assert_eq!(second.arguments, json!({ "k": 1 }));
    }

    #[test]
    fn ext_tools_companion_namespace_is_the_ext_prefix() {
        assert!(is_extension_tool_name("ext_board__search"));
        assert!(!is_extension_tool_name("delegate_to_agent"));
        assert!(!is_extension_tool_name("extension"));
    }

    #[test]
    fn ext_tools_companion_renders_completed_failed_and_refused() {
        let text = render_call_result(&json!({ "status": "completed", "text": "plain" }));
        assert_eq!(
            text,
            json!({ "content": [{ "type": "text", "text": "plain" }] })
        );

        let structured = render_call_result(&json!({
            "status": "completed",
            "text": "{\"n\":1}",
            "structured": { "n": 1 }
        }));
        assert_eq!(
            structured,
            json!({
                "content": [{ "type": "text", "text": "{\"n\":1}" }],
                "structuredContent": { "n": 1 }
            })
        );

        let failed = render_call_result(&json!({ "status": "failed", "message": "boom" }));
        assert_eq!(failed["isError"], true);
        assert_eq!(failed["content"][0]["text"], "boom");

        let refused = render_call_result(&json!({
            "status": "refused",
            "reason": "start a new session"
        }));
        assert_eq!(refused["isError"], true);
        assert_eq!(refused["content"][0]["text"], "start a new session");

        // Something unreadable is still an error the model can read.
        let unreadable = render_call_result(&json!({ "status": "weird" }));
        assert_eq!(unreadable["isError"], true);
        assert_eq!(unreadable["content"][0]["text"], UNREADABLE_OUTCOME);

        // The descriptor maps one to one.
        let entry = tool_entry(&ExtensionToolDescriptor {
            name: "ext_jira__get".into(),
            description: "Read an issue".into(),
            input_schema: json!({ "type": "object" }),
            output_schema: Some(json!({ "type": "object" })),
        });
        assert_eq!(
            entry,
            json!({
                "name": "ext_jira__get",
                "description": "Read an issue",
                "inputSchema": { "type": "object" },
                "outputSchema": { "type": "object" }
            })
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ext_tools_companion_unreachable_parent_lists_no_extension_tools() {
        // No parent at all.
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let missing = dir.path().join("gone.sock").to_string_lossy().to_string();
        let ctx = ctx_on(&missing, "extension_tools");
        assert!(list_tools(&ctx).await.is_empty());
        let names = tools_list(&ctx).await;
        assert!(names.iter().all(|name| !is_extension_tool_name(name)));

        // A parent that predates the message drops the connection.
        let (old, _) = fake_parent(&dir, |_| None);
        assert!(list_tools(&ctx_on(&old, "extension_tools"))
            .await
            .is_empty());

        // A parent that accepts and never answers: given up within the
        // budget.
        let hung_dir = tempfile::tempdir_in("/tmp").unwrap();
        let hung = hung_dir
            .path()
            .join("hung.sock")
            .to_string_lossy()
            .to_string();
        let listener = tokio::net::UnixListener::bind(&hung).unwrap();
        let parent = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((conn, _)) = listener.accept().await {
                held.push(conn);
            }
        });
        let listed = list_tools_within(
            &ctx_on(&hung, "extension_tools"),
            Duration::from_millis(200),
        )
        .await;
        assert!(listed.is_empty());
        parent.abort();

        // A garbled answer is no tools either.
        let garbled_dir = tempfile::tempdir_in("/tmp").unwrap();
        let (garbled, _) = fake_parent(&garbled_dir, |_| Some(json!({ "tools": "nope" })));
        assert!(list_tools(&ctx_on(&garbled, "extension_tools"))
            .await
            .is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ext_tools_companion_cancel_drops_the_round_trip() {
        use codeg_protocol::acp::delegation::transport::read_frame;
        use tokio::io::AsyncReadExt;
        use tokio::net::UnixListener;

        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let sock = dir.path().join("cancel.sock").to_string_lossy().to_string();
        let listener = UnixListener::bind(&sock).unwrap();
        let (received_tx, received_rx) = tokio::sync::oneshot::channel::<()>();
        let (closed_tx, closed_rx) = tokio::sync::oneshot::channel::<()>();
        // The parent reads the call, never answers, and reports when the
        // companion closes the connection (a read of 0 bytes).
        let parent = tokio::spawn(async move {
            let Ok((mut conn, _)) = listener.accept().await else {
                return;
            };
            if let Ok(BrokerMessage::CallExtensionTool(_)) =
                read_frame::<_, BrokerMessage>(&mut conn).await
            {
                let _ = received_tx.send(());
            }
            let mut probe = [0u8; 1];
            let _ = conn.read(&mut probe).await;
            let _ = closed_tx.send(());
        });

        let ctx = ctx_on(&sock, "extension_tools");
        let inflight = Arc::new(InflightCalls::new());
        let action = dispatch_line(
            &ctx,
            inflight.clone(),
            &call_line(9, "ext_board__search", json!({})),
        )
        .await;
        let LineAction::Spawn(call) = action else {
            panic!("an extension tool call is spawned");
        };
        let running = tokio::spawn(call.future);
        tokio::time::timeout(Duration::from_secs(5), received_rx)
            .await
            .expect("the parent got the call")
            .expect("the parent got the call");

        let cancel = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": 9 }
        })
        .to_string();
        assert!(matches!(
            dispatch_line(&ctx, inflight, &cancel).await,
            LineAction::Silent
        ));
        let result = running.await.expect("call task");
        assert!(
            result.response.is_none(),
            "a cancelled call is not answered"
        );
        tokio::time::timeout(Duration::from_secs(5), closed_rx)
            .await
            .expect("the parent sees the connection close")
            .expect("the parent sees the connection close");
        parent.abort();
    }
}
