//! ACP dialect for Cursor (`cursor-agent acp`).
//!
//! What is Cursor's here: the root-level launch flags and the credential policy
//! its panel knobs ask for, the `parameterizedModelPicker` client capability,
//! the MCP servers it reads from its own `mcp.json`, the companion title of a
//! codeg-mcp call it announces without an identity, the turn-timing journal its
//! history parser reads, and its workspace trust refusal.
//!
//! The answers to the extension requests it sends with an id but needs no user
//! for (`cursor/update_todos`, `cursor/task`, `cursor/generate_image`) are
//! here too, as [`answer_extension_request`]. They are keyed on the wire
//! method, not on the agent, so the connection asks for them on every
//! connection (an extension agent running `cursor-agent acp` sends them as
//! well) rather than through a hook only this dialect would answer.
//!
//! `cursor/ask_question` and `cursor/create_plan` park a card and wait on the
//! user, which no plain-data hook carries; they stay in `connection`
//! (`permissions.rs`).

use std::collections::{BTreeMap, HashSet};

use serde_json::Value;

use super::{
    AcpDialect, BoxFuture, ClientCapabilityExtras, DialectState, HandshakeFlag, InitInfo, Launch,
    LaunchChannel, OpenFailure, SharedState, ToolEdit, ToolFrame, TurnFlag,
};
use crate::acp::connection::{
    args_carry_flag, cursor_force_enabled, json_value_to_text, serialize_tool_call_content,
    CURSOR_GROK_API_KEY_ENV,
};
use crate::models::agent::AgentType;

pub struct Cursor;

/// What the Cursor dialect remembers for one connection.
#[derive(Default)]
struct CursorMemory {
    /// Tool calls announced with the identity-less "MCP: tool" title
    /// ([`crate::acp::lifecycle::CURSOR_IDENTITYLESS_MCP_TITLE`]). Only these
    /// are eligible for the completion-time result sniff
    /// ([`companion_title_from_content`]) — a `shell`/`read` call whose OUTPUT
    /// merely echoes a delegation ack must never be re-titled. Entries are
    /// dropped once the call reaches a terminal status (the sniff, if any, has
    /// recorded its title by then), so the set tracks only in-flight calls.
    generic_mcp_ids: HashSet<String>,
}

impl AcpDialect for Cursor {
    /// Cursor's ROOT-level flags, which must precede its subcommand:
    /// `--model <id>` (the panel's default model, env_json key `CURSOR_MODEL` —
    /// a codeg-side knob; the CLI itself reads no model env var) and `--force`
    /// (Run Everything, key `CURSOR_FORCE`; unset means Ask, see
    /// [`cursor_force_enabled`]).
    ///
    /// The `System` channel never carried them, so it is left alone.
    fn launch_args(&self, launch: &Launch<'_>, args: &mut Vec<String>) -> bool {
        if launch.channel == LaunchChannel::System {
            return false;
        }
        prepend_root_args(args, launch.knob_env);
        true
    }

    /// The credential policy ([`apply_cursor_env_policy`]): a managed binary
    /// always gets it; the `npx` / `uvx` branches only for a custom agent,
    /// whose env row can hold the panel knob exactly like the built-in's (a
    /// built-in launched through them has never needed one). `System` applies
    /// none.
    fn launch_env(&self, launch: &Launch<'_>, env: &mut Vec<(String, String)>) -> bool {
        let applies = match launch.channel {
            LaunchChannel::Binary => true,
            LaunchChannel::Npx | LaunchChannel::Uvx => launch.agent.is_custom(),
            LaunchChannel::System => false,
        };
        if applies {
            apply_cursor_env_policy(env, launch.knob_env);
        }
        applies
    }

    /// Cursor ACP gates Composer 2.5's `fast` parameter behind this client
    /// capability. cursor-agent's ACP layer reads exactly this key
    /// (`clientSupportsParameterizedModelPicker`, strictly `=== true`) to pick
    /// between its two model-picker shapes. Without it the `model` select is
    /// the EXPLODED variant list — one row per model×parameter combination,
    /// valued by the variant string — and `set_config_option` accepts no other
    /// id. With it the picker splits into a `model` select over model names
    /// plus one option per model parameter (`fast`, thinking level), which is
    /// the only way Composer's Fast switch is reachable. A build that predates
    /// the key ignores it and stays on variants.
    fn client_capabilities(&self, extras: &mut ClientCapabilityExtras) {
        extras
            .meta
            .insert("parameterizedModelPicker".to_string(), Value::Bool(true));
    }

    /// Cursor reads its MCP servers from `~/.cursor/mcp.json` (`mcpServers`,
    /// shared with the IDE), which codeg's MCP page manages.
    fn handshake_flag(
        &self,
        flag: HandshakeFlag,
        _agent: AgentType,
        _init: Option<&InitInfo<'_>>,
    ) -> bool {
        flag == HandshakeFlag::ReadsOwnMcpConfig
    }

    fn tool_frame<'a>(
        &'a self,
        frame: ToolFrame<'a>,
        _state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, ToolEdit>> {
        let title = companion_title(&frame, memory.get_or_default::<CursorMemory>())?;
        let edit = ToolEdit {
            title: Some(title.to_string()),
            ..ToolEdit::default()
        };
        Some(Box::pin(std::future::ready(edit)))
    }

    /// Cursor's ACP store omits root `turn_timings` (and older or
    /// run-record-free turns lack a complete prompt → `end_turn` wall span —
    /// see `crate::turn_timings`), so codeg journals its own observation of
    /// each prompt turn for the history parser.
    fn turn_flag(&self, flag: TurnFlag) -> bool {
        flag == TurnFlag::JournalsTurnTimings
    }

    /// From 2026.12.14-b001b4d Cursor refuses to open a session in a folder it
    /// does not trust ([`crate::acp::cursor_workspace_trust`]). Neither the
    /// session-load banner (the session is fine) nor a `session/new` fallback
    /// (it is refused the same way) is the answer: the folder has to be
    /// trusted.
    fn session_open_failure(&self, error: &agent_client_protocol::Error) -> Option<OpenFailure> {
        crate::acp::cursor_workspace_trust::untrusted_workspace(error)
            .map(|path| OpenFailure::WorkspaceUntrusted { path })
    }
}

/// The answer to a Cursor extension request that needs no user, or `None` for
/// any other method.
///
/// Cursor's CLI sends `cursor/update_todos`, `cursor/task` and
/// `cursor/generate_image` as JSON-RPC requests with ids; each needs the
/// documented outcome envelope back, not `-32601` (see
/// [`crate::acp::cursor_ext`]). Keyed on the method alone: the connection
/// answers them for every agent, whatever its dialect.
pub(crate) fn answer_extension_request(method: &str, params: &Value) -> Option<Value> {
    use crate::acp::cursor_ext;
    let answer = match method {
        "cursor/update_todos" => cursor_ext::build_cursor_update_todos_response(params),
        "cursor/task" => cursor_ext::build_cursor_task_response(params),
        "cursor/generate_image" => cursor_ext::build_cursor_generate_image_response(params),
        _ => return None,
    };
    tracing::debug!(target: "codeg_lib::acp::dialect::cursor",
        "[cursor] answered {method} keys={:?}",
        cursor_ext::param_keys(params)
    );
    Some(answer)
}

/// Prepend Cursor's root flags to `cmd_args` (see [`Cursor::launch_args`]).
///
/// A recipe that pins its own `--model` / `--force` keeps it: the CLI reads the
/// last occurrence, so codeg's copy would override the user's. Only a custom
/// agent's outcome ever depends on that: the built-in Cursor's recipe is
/// `["acp"]`, which carries neither flag, so its argv is the
/// `["--force", "--model", <id>, "acp"]` it has always been.
fn prepend_root_args(cmd_args: &mut Vec<String>, knob_env: &BTreeMap<String, String>) {
    let mut root: Vec<String> = Vec::new();
    // Root `--force` = Run Everything: the ACP session swaps its permission
    // prompter for an auto-allow one, so tool calls never reach
    // session/request_permission (deny rules still apply, and an org policy
    // can downgrade it to rule-based approval).
    if cursor_force_enabled(knob_env.get("CURSOR_FORCE").map(String::as_str))
        && !args_carry_flag(cmd_args, "--force")
    {
        root.push("--force".to_string());
    }
    if let Some(model) = knob_env
        .get("CURSOR_MODEL")
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
    {
        if !args_carry_flag(cmd_args, "--model") {
            root.push("--model".to_string());
            root.push(model.to_string());
        }
    }
    if !root.is_empty() {
        root.append(cmd_args);
        *cmd_args = root;
    }
}

/// Cursor subscription-mode launch policy. When the user picked the official
/// subscription (browser login), guarantee the launched CLI sees NONE of the
/// custom-endpoint credentials — not even a stale `CURSOR_API_KEY` /
/// `CURSOR_API_BASE_URL` inherited from this process's environment (e.g. a dev
/// shell export). cursor-agent would otherwise validate that leaked key and
/// refuse to fall back to the login credential. An empty value tells the spawn
/// layer (`acp::agent_process`) to `env_remove` the inherited var.
///
/// Gated on the explicit `CURSOR_AUTH_MODE` knob (written by the Cursor panel),
/// so legacy rows and operator-provided container env are left untouched. In
/// custom mode the credentials are present and non-empty, so nothing of them
/// is cleared.
///
/// From 2026.11.30-6facbbb cursor-agent reads its API key from
/// `GROK_BUILD_API_KEY` ahead of `CURSOR_API_KEY`. codeg never sets it, so in
/// either mode an inherited one would replace the credential the panel chose
/// (the login in subscription mode, the saved key in custom mode); it is
/// cleared too unless the agent's own env sets it.
fn apply_cursor_env_policy(
    merged: &mut Vec<(String, String)>,
    runtime_env: &BTreeMap<String, String>,
) {
    let cleared: &[&str] = match runtime_env.get("CURSOR_AUTH_MODE").map(String::as_str) {
        Some("subscription") => &[
            "CURSOR_API_KEY",
            "CURSOR_API_BASE_URL",
            CURSOR_GROK_API_KEY_ENV,
        ],
        Some("custom") => &[CURSOR_GROK_API_KEY_ENV],
        _ => return,
    };
    for &key in cleared {
        let already_set = merged
            .iter()
            .any(|(k, v)| k == key && !v.trim().is_empty());
        if !already_set {
            merged.retain(|(k, _)| k != key);
            merged.push((key.to_string(), String::new()));
        }
    }
}

/// The title a frame of an identity-less MCP call recovers, and the
/// bookkeeping of which calls are such.
///
/// Cursor loses MCP tool identity on the wire entirely: it announces every MCP
/// call as "MCP: tool" before `McpArgs` exists, and its updates never resend
/// title or raw_input. The opening frame marks the call; a later update's
/// result text is the one signal left, and recovering the codeg-mcp companion
/// identity from it (recorded as the call's title) lets the delegation /
/// status cards resolve instead of a generic tool.
fn companion_title(frame: &ToolFrame<'_>, memory: &mut CursorMemory) -> Option<&'static str> {
    if frame.opening {
        if frame.title == Some(crate::acp::lifecycle::CURSOR_IDENTITYLESS_MCP_TITLE) {
            memory.generic_mcp_ids.insert(frame.tool_call_id.to_string());
        }
        return None;
    }
    if !memory.generic_mcp_ids.contains(frame.tool_call_id) {
        return None;
    }
    // The text the card shows: a frame with no input of its own leaves its
    // diffs to the synthesized edit input, as the shared path does.
    let include_diffs =
        json_value_to_text(&*frame.raw_input).is_some_and(|t| !t.trim().is_empty());
    let content = frame
        .content
        .and_then(|content| serialize_tool_call_content(content, include_diffs));
    let title = companion_title_from_content(content.as_deref());
    if matches!(frame.status, Some("completed") | Some("failed")) {
        memory.generic_mcp_ids.remove(frame.tool_call_id);
    }
    title
}

/// Recover a codeg-mcp companion tool's identity from its RESULT text.
///
/// Cursor's ACP layer announces every MCP call from the first streaming
/// partial — before `McpArgs` exists — so the announcement is the literal
/// title "MCP: tool" with an empty `raw_input`, and `sendToolCallUpdate`
/// (bundle-verified) never forwards `title`/`raw_input` again. The ONLY
/// wire signal that ever identifies the call is the MCP result text arriving
/// on the completion update, and for the codeg-mcp companion tools that text
/// is a codeg-owned contract:
///
/// * a `delegate_to_agent` ack opens with
///   `"Delegation successful. task_id="` (`broker.rs::running_ack`);
/// * `get_delegation_status` renders the compact `{"tasks":[..]}` JSON
///   (`companion.rs::render_batch_report`), whose items carry `task_id` +
///   a `status` from the fixed report vocabulary.
///
/// (`cancel_delegation` results are free-form report messages with no stable
/// prefix, so a canceled call keeps the generic title — a rare op, accepted.)
///
/// Matching those shapes lets the completion update rewrite the title to the
/// canonical `<server>__<tool>` form (the exact name the history parser
/// derives from `McpArgs`), so the frontend resolves the dedicated delegation
/// cards instead of a generic "MCP: tool" call. Returns `None` for everything
/// else — an unrecognized result keeps the wire title untouched. The caller
/// gates the sniff to calls ANNOUNCED with the identity-less "MCP: tool" title
/// ([`CursorMemory::generic_mcp_ids`]), so a native tool whose output merely
/// echoes these shapes is never re-titled.
fn companion_title_from_content(content: Option<&str>) -> Option<&'static str> {
    let text = content?.trim_start();
    if text.starts_with("Delegation successful. task_id=") {
        return Some(crate::acp::delegation::DELEGATE_TOOL_REWRITE_TITLE);
    }
    // Cheap guards before the full JSON parse: the status report is a JSON
    // object whose first key is `tasks`.
    if !text.starts_with('{') || !text.contains("\"tasks\"") {
        return None;
    }
    let v: Value = serde_json::from_str(text).ok()?;
    let tasks = v.get("tasks")?.as_array()?;
    let is_report_item = |t: &Value| {
        t.get("task_id").and_then(|x| x.as_str()).is_some()
            && t.get("status").and_then(|x| x.as_str()).is_some_and(|s| {
                matches!(s, "running" | "completed" | "failed" | "canceled" | "unknown")
            })
    };
    if !tasks.is_empty() && tasks.iter().all(is_report_item) {
        return Some(crate::acp::delegation::STATUS_TOOL_REWRITE_TITLE);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::dialect::dialect_for;
    use crate::acp::session_state::SessionState;
    use agent_client_protocol::schema::v1::ToolCallContent;
    use std::path::Path;
    use std::sync::Arc;
    use tokio::sync::RwLock;

    fn knobs(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    fn launch<'a>(
        agent: AgentType,
        channel: LaunchChannel,
        knob_env: &'a BTreeMap<String, String>,
    ) -> Launch<'a> {
        Launch {
            agent,
            family: AgentType::Cursor,
            channel,
            knob_env,
            runtime_env: knob_env,
            cwd: Path::new("/work/project"),
        }
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| (*a).to_string()).collect()
    }

    #[test]
    fn the_built_in_cursor_speaks_this_dialect() {
        assert_eq!(
            dialect_for(AgentType::Cursor).name(),
            std::any::type_name::<Cursor>()
        );
    }

    /// `--model`/`--force` precede the subcommand, and a recipe's own copy
    /// is kept (the CLI reads the LAST occurrence).
    #[test]
    fn root_flags_precede_the_subcommand_once() {
        let env = knobs(&[("CURSOR_MODEL", "claude-5"), ("CURSOR_FORCE", "1")]);
        let custom = AgentType::Custom("my-cursor");
        for channel in [LaunchChannel::Npx, LaunchChannel::Binary, LaunchChannel::Uvx] {
            let mut args = strings(&["acp"]);
            assert!(Cursor.launch_args(&launch(AgentType::Cursor, channel, &env), &mut args));
            assert_eq!(args, ["--force", "--model", "claude-5", "acp"], "{channel:?}");

            // A recipe that already pins them is left alone.
            let mut pinned = strings(&["--model", "my-model", "--force", "acp"]);
            assert!(Cursor.launch_args(&launch(custom, channel, &env), &mut pinned));
            assert_eq!(pinned, ["--model", "my-model", "--force", "acp"]);
            // One pinned flag does not suppress the other.
            let mut model_only = strings(&["--model", "mine", "acp"]);
            assert!(Cursor.launch_args(&launch(custom, channel, &env), &mut model_only));
            assert_eq!(model_only, ["--force", "--model", "mine", "acp"]);
        }
        // Off and unset knobs add nothing.
        let off = knobs(&[("CURSOR_FORCE", "0"), ("CURSOR_MODEL", "  ")]);
        let mut args = strings(&["acp"]);
        let binary = launch(AgentType::Cursor, LaunchChannel::Binary, &off);
        assert!(Cursor.launch_args(&binary, &mut args));
        assert_eq!(args, ["acp"]);
    }

    /// The `System` channel never carried Cursor's root flags or its policy.
    #[test]
    fn the_system_channel_is_left_to_the_shared_launch() {
        let env = knobs(&[
            ("CURSOR_MODEL", "claude-5"),
            ("CURSOR_FORCE", "1"),
            ("CURSOR_AUTH_MODE", "subscription"),
        ]);
        let system = launch(AgentType::Cursor, LaunchChannel::System, &env);
        let mut args = strings(&["acp"]);
        assert!(!Cursor.launch_args(&system, &mut args));
        assert_eq!(args, ["acp"]);
        let mut merged = vec![("PATH".to_string(), "/usr/bin".to_string())];
        assert!(!Cursor.launch_env(&system, &mut merged));
        assert_eq!(merged, [("PATH".to_string(), "/usr/bin".to_string())]);
    }

    /// A managed binary always gets the policy; `npx` / `uvx` only for a
    /// custom agent.
    #[test]
    fn the_env_policy_runs_where_it_always_did() {
        let env = knobs(&[("CURSOR_AUTH_MODE", "subscription")]);
        let cleared = |merged: &[(String, String)]| {
            merged
                .iter()
                .any(|(k, v)| k == "CURSOR_API_KEY" && v.is_empty())
        };
        let custom = AgentType::Custom("my-cursor");
        for (agent, channel, applies) in [
            (AgentType::Cursor, LaunchChannel::Binary, true),
            (custom, LaunchChannel::Binary, true),
            (custom, LaunchChannel::Npx, true),
            (custom, LaunchChannel::Uvx, true),
            (AgentType::Cursor, LaunchChannel::Npx, false),
            (AgentType::Cursor, LaunchChannel::Uvx, false),
        ] {
            let mut merged = Vec::new();
            assert_eq!(
                Cursor.launch_env(&launch(agent, channel, &env), &mut merged),
                applies,
                "{agent:?} {channel:?}"
            );
            assert_eq!(cleared(&merged), applies, "{agent:?} {channel:?}");
        }
    }

    #[test]
    fn cursor_env_policy_clears_inherited_creds_only_in_subscription() {
        let sub = knobs(&[("CURSOR_AUTH_MODE", "subscription")]);

        // No configured creds → both injected empty (⇒ spawn strips inherited).
        let mut merged = vec![("PATH".to_string(), "/usr/bin".to_string())];
        apply_cursor_env_policy(&mut merged, &sub);
        assert!(merged.iter().any(|(k, v)| k == "CURSOR_API_KEY" && v.is_empty()));
        assert!(merged
            .iter()
            .any(|(k, v)| k == "CURSOR_API_BASE_URL" && v.is_empty()));

        // A configured key is preserved; only the absent base URL is cleared.
        let mut with_key = vec![("CURSOR_API_KEY".to_string(), "sk-x".to_string())];
        apply_cursor_env_policy(&mut with_key, &sub);
        assert!(with_key.iter().any(|(k, v)| k == "CURSOR_API_KEY" && v == "sk-x"));
        assert!(with_key
            .iter()
            .any(|(k, v)| k == "CURSOR_API_BASE_URL" && v.is_empty()));

        // The key cursor-agent reads ahead of `CURSOR_API_KEY` is cleared in
        // both modes, unless the agent's own env sets it.
        let custom = knobs(&[("CURSOR_AUTH_MODE", "custom")]);
        for rt in [&sub, &custom] {
            let mut env = vec![("PATH".to_string(), "/usr/bin".to_string())];
            apply_cursor_env_policy(&mut env, rt);
            assert!(env
                .iter()
                .any(|(k, v)| k == "GROK_BUILD_API_KEY" && v.is_empty()));
            let mut own = vec![("GROK_BUILD_API_KEY".to_string(), "gk".to_string())];
            apply_cursor_env_policy(&mut own, rt);
            let grok_keys: Vec<&str> = own
                .iter()
                .filter(|(k, _)| k == "GROK_BUILD_API_KEY")
                .map(|(_, v)| v.as_str())
                .collect();
            assert_eq!(grok_keys, vec!["gk"]);
        }

        // Custom mode keeps its credentials; legacy/no-mode rows are left
        // untouched.
        for mode in [Some("custom"), None] {
            let rt: BTreeMap<String, String> = mode
                .map(|m| knobs(&[("CURSOR_AUTH_MODE", m)]))
                .unwrap_or_default();
            let mut env = vec![("PATH".to_string(), "/usr/bin".to_string())];
            apply_cursor_env_policy(&mut env, &rt);
            assert!(!env.iter().any(|(k, _)| k == "CURSOR_API_KEY"));
            assert!(!env.iter().any(|(k, _)| k == "CURSOR_API_BASE_URL"));
        }
        let mut legacy = vec![("PATH".to_string(), "/usr/bin".to_string())];
        apply_cursor_env_policy(&mut legacy, &BTreeMap::new());
        assert!(!legacy.iter().any(|(k, _)| k == "GROK_BUILD_API_KEY"));
    }

    #[test]
    fn the_handshake_facts_are_cursors() {
        let mut extras = ClientCapabilityExtras::default();
        Cursor.client_capabilities(&mut extras);
        assert_eq!(extras.meta.get("parameterizedModelPicker"), Some(&Value::Bool(true)));
        assert!(!extras.elicitation_form && !extras.session_notices && !extras.session_compaction);

        assert!(Cursor.handshake_flag(HandshakeFlag::ReadsOwnMcpConfig, AgentType::Cursor, None));
        assert!(Cursor.handshake_flag(
            HandshakeFlag::ReadsOwnMcpConfig,
            AgentType::Custom("my-cursor"),
            None
        ));
        assert!(!Cursor.handshake_flag(HandshakeFlag::NoWireMcp, AgentType::Cursor, None));

        assert!(Cursor.turn_flag(TurnFlag::JournalsTurnTimings));
        assert!(!Cursor.turn_flag(TurnFlag::HoldsCancel));
    }

    /// The three requests that need no user get their outcome envelopes;
    /// the interactive ones are not answered here.
    #[test]
    fn requests_that_need_no_user_are_answered() {
        let todos = serde_json::json!({
            "toolCallId": "call_1",
            "todos": [{"content": "x", "status": "pending"}],
            "merge": false,
        });
        assert_eq!(
            answer_extension_request("cursor/update_todos", &todos),
            Some(crate::acp::cursor_ext::build_cursor_update_todos_response(&todos))
        );
        let task = serde_json::json!({"toolCallId": "call_2", "agentId": "a1"});
        assert_eq!(
            answer_extension_request("cursor/task", &task),
            Some(crate::acp::cursor_ext::build_cursor_task_response(&task))
        );
        let image = serde_json::json!({"toolCallId": "call_3"});
        assert_eq!(
            answer_extension_request("cursor/generate_image", &image),
            Some(crate::acp::cursor_ext::build_cursor_generate_image_response(&image))
        );
        for method in ["cursor/ask_question", "cursor/create_plan", "session/request_permission"] {
            assert_eq!(answer_extension_request(method, &todos), None, "{method}");
        }
    }

    /// Cursor 2026.12.14-b001b4d's trust refusal, as its own trust module
    /// throws it for `session/new` and `session/load` alike.
    #[test]
    fn a_trust_refusal_is_an_untrusted_workspace() {
        let refusal = agent_client_protocol::Error::new(
            -32600,
            "Invalid request: Workspace Trust Required: /p is not trusted. Run 'agent' in \
             this folder interactively to decide, or start the ACP server with --trust, \
             --yolo, or -f if you trust it.",
        )
        .data(serde_json::json!({ "workspacePath": "/p" }));
        assert_eq!(
            Cursor.session_open_failure(&refusal),
            Some(OpenFailure::WorkspaceUntrusted {
                path: "/p".to_string()
            })
        );
        let bad_cwd =
            agent_client_protocol::Error::new(-32600, "Invalid request: cwd must be absolute");
        assert_eq!(Cursor.session_open_failure(&bad_cwd), None);
    }

    fn content(text: &str) -> Vec<ToolCallContent> {
        serde_json::from_value(serde_json::json!([
            {"type": "content", "content": {"type": "text", "text": text}}
        ]))
        .expect("valid tool-call content")
    }

    fn shared_state() -> SharedState {
        Arc::new(RwLock::new(SessionState::new(
            "conn-cursor".to_string(),
            AgentType::Cursor,
            None,
            "main".to_string(),
            None,
        )))
    }

    /// Runs one frame through the hook and returns the title it records.
    async fn frame_title(
        memory: &mut DialectState,
        opening: bool,
        title: Option<&str>,
        status: &str,
        body: Option<&[ToolCallContent]>,
    ) -> Option<String> {
        let state = shared_state();
        let mut raw_input = None;
        let mut raw_output = None;
        let mut meta = None;
        let frame = ToolFrame {
            agent: AgentType::Cursor,
            tool_call_id: "call_mcp",
            opening,
            name: None,
            title,
            kind: Some("other"),
            status: Some(status),
            content: body,
            locations: None,
            raw_input: &mut raw_input,
            raw_output: &mut raw_output,
            meta: &mut meta,
        };
        let pending = Cursor.tool_frame(frame, &state, memory);
        match pending {
            Some(edit) => edit.await.title,
            None => None,
        }
    }

    /// Only a call announced as "MCP: tool" is re-titled from its result,
    /// and only until it settles.
    #[tokio::test]
    async fn an_identity_less_mcp_call_is_titled_from_its_result() {
        let ack = content("Delegation successful. task_id=799467c7. Call get_delegation_status.");
        let generic = Some(crate::acp::lifecycle::CURSOR_IDENTITYLESS_MCP_TITLE);

        let mut memory = DialectState::default();
        assert_eq!(frame_title(&mut memory, true, generic, "pending", None).await, None);
        assert_eq!(
            frame_title(&mut memory, false, None, "completed", Some(&ack)).await.as_deref(),
            Some(crate::acp::delegation::DELEGATE_TOOL_REWRITE_TITLE)
        );
        // Settled: a later frame is no longer sniffed.
        assert_eq!(frame_title(&mut memory, false, None, "completed", Some(&ack)).await, None);

        // A call announced with its own title is never re-titled.
        let mut memory = DialectState::default();
        assert_eq!(frame_title(&mut memory, true, Some("shell"), "pending", None).await, None);
        assert_eq!(frame_title(&mut memory, false, None, "completed", Some(&ack)).await, None);

        // A running update that says nothing yet keeps the call eligible.
        let mut memory = DialectState::default();
        frame_title(&mut memory, true, generic, "pending", None).await;
        assert_eq!(frame_title(&mut memory, false, None, "inprogress", None).await, None);
        assert_eq!(
            frame_title(&mut memory, false, None, "completed", Some(&ack)).await.as_deref(),
            Some(crate::acp::delegation::DELEGATE_TOOL_REWRITE_TITLE)
        );
    }

    #[test]
    fn cursor_companion_title_resolves_delegate_ack() {
        // The broker's running ack (broker.rs::running_ack) — leading
        // whitespace tolerated, the prefix is the contract.
        let ack = "Delegation successful. task_id=799467c7-0188-4e7a-b5ef-241d4b141a83. \
                   Call get_delegation_status with this id in the task_ids array.";
        assert_eq!(
            companion_title_from_content(Some(ack)),
            Some("codeg-mcp__delegate_to_agent")
        );
        assert_eq!(
            companion_title_from_content(Some(&format!("  {ack}"))),
            Some("codeg-mcp__delegate_to_agent")
        );
    }

    #[test]
    fn cursor_companion_title_resolves_status_report() {
        // Real-device shape: companion.rs::render_batch_report's compact JSON.
        let report = r#"{"tasks":[{"agent_type":"claude_code","child_conversation_id":1576,"duration_ms":27288,"status":"completed","task_id":"799467c7-0188-4e7a-b5ef-241d4b141a83","text":"done"}]}"#;
        assert_eq!(
            companion_title_from_content(Some(report)),
            Some("codeg-mcp__get_delegation_status")
        );
        // Mixed batch with a running item still resolves.
        let mixed = r#"{"tasks":[{"task_id":"a","status":"running"},{"task_id":"b","status":"unknown"}]}"#;
        assert_eq!(
            companion_title_from_content(Some(mixed)),
            Some("codeg-mcp__get_delegation_status")
        );
    }

    #[test]
    fn cursor_companion_title_rejects_lookalikes() {
        // Foreign task-manager output: status outside the report vocabulary.
        let foreign =
            r#"{"tasks":[{"task_id":"T-1","status":"todo"},{"task_id":"T-2","status":"done"}]}"#;
        assert_eq!(companion_title_from_content(Some(foreign)), None);
        // Item missing task_id.
        let missing = r#"{"tasks":[{"status":"completed"}]}"#;
        assert_eq!(companion_title_from_content(Some(missing)), None);
        // Empty batch carries nothing to verify — leave the title alone.
        assert_eq!(companion_title_from_content(Some(r#"{"tasks":[]}"#)), None);
        // Plain text / absent / non-JSON.
        assert_eq!(companion_title_from_content(Some("ls -la ok")), None);
        assert_eq!(companion_title_from_content(None), None);
        // Ack prefix must match from the start, not mid-string.
        assert_eq!(
            companion_title_from_content(Some("Note: Delegation successful. task_id=x.")),
            None
        );
    }
}
