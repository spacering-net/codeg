//! What a live tool call is called, and the other facts about it that only
//! the `meta` of its frames says.
//!
//! An ACP frame has no tool name: it has a human title, a coarse kind, an
//! input and a `_meta` object the dialects read, forward and stamp. This is
//! the live half of the frontend's `inferLiveToolName`
//! (`src/lib/tool-call-normalization.ts`); [`canonical_tool`] is the other
//! half. Every reader here is keyed on the shape of the frame, never on the
//! agent, and this file is the only one of the mapper that looks into `meta`.

use codeg_history::canonical::canonical_tool;
use codeg_protocol::agent::{SubagentProgress, ToolCanonical};
use serde_json::{Map, Value};

use crate::acp::connection::PARENT_TOOL_CALL_META_KEY;
use crate::models::agent::AgentType;

/// The name of a context compaction's item (`unmodelled.frame`).
pub(super) const COMPACTION_FRAME: &str = "context_compaction";

const COMPACTION_META_KEY: &str = "contextCompaction";

/// Codeg's own MCP tools, which hosts prefix with the server in several ways.
const CODEG_TOOLS: &[&str] = &[
    "delegate_to_agent",
    "get_delegation_status",
    "cancel_delegation",
    "resume_delegation",
    "steer_delegation",
    "check_user_feedback",
    "get_session_info",
    "task_progress",
    "task_complete",
    "create_automation",
    "create_work_task",
];

/// What names a call.
pub(super) struct Signals<'a> {
    pub kind: AgentType,
    pub title: Option<&'a str>,
    pub acp_kind: Option<&'a str>,
    /// The input once it parses as JSON.
    pub input: Option<&'a Value>,
    /// The input as it was sent.
    pub input_text: &'a str,
    pub meta: Option<&'a Value>,
}

/// The call's tool name: the agent's own where a frame states it, else what
/// the input's shape says, else the title. Never empty.
pub(super) fn tool_name(call: &Signals<'_>) -> String {
    let title = call.title.map(str::trim).filter(|title| !title.is_empty());
    // A dialect that knows a call launches a sub-agent titles it so.
    if title.is_some_and(|title| title.eq_ignore_ascii_case("agent")) {
        return "agent".to_owned();
    }
    let meta = call.meta;
    // Grok's plan-mode tools: the title changes through the call's life.
    match text_at(meta, "x.ai/tool", "kind") {
        Some("enter_plan") => return "enter_plan_mode".to_owned(),
        Some("exit_plan") => return "exit_plan_mode".to_owned(),
        _ => {}
    }
    let stated = [
        text_at(meta, "claudeCode", "toolName"),
        text_at(meta, "opencode", "toolName"),
        text_at(meta, "kiro", "canonicalToolName"),
        text_at(meta, "qoder", "toolName"),
        // `use_tool` is Grok's envelope of an MCP call; the dialect puts the
        // inner name in the title.
        text_at(meta, "x.ai/tool", "name").filter(|name| *name != "use_tool"),
    ]
    .into_iter()
    .flatten()
    .next();
    // Codeg's own delegation tool, on agents whose frames never name an MCP
    // tool (Cursor): the broker marks the call it claimed.
    if meta.is_some_and(|meta| meta.get("codeg.delegation").is_some()) {
        return stated
            .filter(|name| names_family(call.kind, name) == ToolCanonical::Codeg)
            .unwrap_or("delegate_to_agent")
            .to_owned();
    }
    if let Some(name) = stated.filter(|name| names_family(call.kind, name) != ToolCanonical::Other)
    {
        return name.to_owned();
    }
    if flag_at(meta, "claudeCode", "subagent") {
        return "agent".to_owned();
    }
    // Codex's plan review is asked with a question for a title and no input.
    if text_at(meta, "codex", "kind") == Some("plan_review") {
        return "plan_review".to_owned();
    }
    // A Codeg tool names itself in the title where the meta doesn't; its
    // input (`{task_id}`) would read as something else.
    if let Some(title) = title.filter(|title| is_codeg_tool(title)) {
        return title.to_owned();
    }
    if let Some(name) = name_from_input(call, title) {
        return name;
    }
    stated
        .or(title)
        .or(call.acp_kind.map(str::trim).filter(|kind| !kind.is_empty()))
        .unwrap_or("tool")
        .to_owned()
}

/// Whether the title is the tool that signs the user in to an MCP server:
/// `mcp__<server>__authenticate`.
pub(super) fn is_mcp_sign_in(title: &str) -> bool {
    title
        .trim()
        .strip_prefix("mcp__")
        .and_then(|rest| rest.strip_suffix("__authenticate"))
        .is_some_and(|server| !server.is_empty())
}

/// The family a name gives on its own.
fn names_family(kind: AgentType, name: &str) -> ToolCanonical {
    canonical_tool(kind, name, None)
}

/// `delegate_to_agent`, `mcp__codeg-mcp__delegate_to_agent`,
/// `codeg-mcp/delegate_to_agent`, …
fn is_codeg_tool(title: &str) -> bool {
    CODEG_TOOLS.iter().any(|tool| {
        title
            .strip_suffix(tool)
            .is_some_and(|server| !server.ends_with(|c: char| c.is_ascii_alphanumeric()))
    })
}

/// `inferFromInput`, where the shape settles the tool whatever the title is
/// (live, a command's title is the command). `None` leaves it to the title,
/// under which `canonical_tool` still reads the input.
fn name_from_input(call: &Signals<'_>, title: Option<&str>) -> Option<String> {
    if call.input_text.contains("*** Begin Patch") {
        return Some("apply_patch".to_owned());
    }
    let Some(input) = call.input.and_then(Value::as_object) else {
        // A bare command line.
        let text = call.input_text.trim();
        let bare = !text.is_empty() && !text.starts_with(['{', '[']);
        return (bare && call.acp_kind == Some("execute")).then(|| "bash".to_owned());
    };
    // codex-acp's MCP call, under the title it gives that server and tool.
    if let (Some(server), Some(tool), true) = (
        text(input, "server"),
        text(input, "tool"),
        input
            .keys()
            .all(|key| matches!(key.as_str(), "server" | "tool" | "arguments")),
    ) {
        let spoken = title.unwrap_or_default();
        if spoken == format!("{server}: {tool}") || spoken == format!("mcp.{server}.{tool}") {
            return Some(format!("mcp__{server}__{tool}"));
        }
    }
    // Cursor's MCP call.
    if let (Some(provider), Some(tool)) = (
        input.get("providerIdentifier").and_then(Value::as_str),
        text(input, "toolName"),
    ) {
        return Some(if provider.is_empty() {
            tool.to_owned()
        } else {
            format!("{provider}__{tool}")
        });
    }
    // OpenCode's code mode: the script can quote anything.
    if title == Some("execute") && input.get("code").is_some_and(Value::is_string) {
        return Some("execute".to_owned());
    }
    let has = |keys: &[&str]| {
        keys.iter()
            .any(|key| input.get(*key).is_some_and(|value| !value.is_null()))
    };
    let name = if has(&[
        "command",
        "cmd",
        "script",
        "args",
        "argv",
        "command_args",
        "command_line",
        "CommandLine",
    ]) {
        "bash"
    } else if has(&[
        "old_string",
        "new_string",
        "replace_all",
        "oldString",
        "newString",
        "replaceAll",
        "changes",
    ]) {
        "edit"
    } else if has(&["todos"]) {
        "todowrite"
    } else if has(&["query"]) {
        // Many MCP tools take a query: the title decides.
        return None;
    } else if has(&["url"]) {
        "webfetch"
    } else if has(&["glob"]) {
        "glob"
    } else if has(&["pattern"]) {
        "grep"
    } else if has(&["question", "questions"]) {
        "question"
    } else if has(&["subagent_type", "subagentType"]) {
        "agent"
    } else if has(&["taskId", "task_id", "subject"]) {
        return None;
    } else if let Some(hint) = text(input, "_toolName") {
        // Cursor names a call whose arguments have not streamed yet.
        return Some(if hint == "task" {
            "agent".to_owned()
        } else {
            snake_case(hint)
        });
    } else if has(&["file_path", "notebook_path", "path", "filePath"]) {
        if has(&["content", "new_source", "cell_type", "edit_mode"]) {
            "write"
        } else {
            match call.acp_kind {
                Some("read") => "read",
                Some("edit") => "edit",
                Some("delete") => "delete",
                Some("move") => "move",
                _ => return None,
            }
        }
    } else {
        return None;
    };
    Some(name.to_owned())
}

/// `createPlan` → `create_plan`.
fn snake_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    let mut after_word = false;
    for c in name.chars() {
        if c.is_ascii_uppercase() && after_word {
            out.push('_');
        }
        after_word = c.is_ascii_lowercase() || c.is_ascii_digit();
        out.push(c.to_ascii_lowercase());
    }
    out
}

/// The native id of the call this one ran under (a sub-agent's launch).
pub(super) fn parent_call(meta: Option<&Value>) -> Option<&str> {
    text_at(meta, "claudeCode", "parentToolUseId").or_else(|| {
        ["codebuddy.ai/parentToolCallId", PARENT_TOOL_CALL_META_KEY]
            .into_iter()
            .find_map(|key| non_blank(meta?.get(key)?.as_str()?))
    })
}

/// The session a sub-agent's launch runs in, when it is one of its own.
pub(super) fn child_session(meta: Option<&Value>) -> Option<&str> {
    ["grokSubagentSession", "antigravitySubagent"]
        .into_iter()
        .find_map(|key| text_at(meta, key, "childSessionId"))
}

/// Where a running sub-agent's launch says how far the child is (Grok).
pub(super) const SUBAGENT_PROGRESS_META_KEY: &str = "grokSubagentProgress";

/// How far the sub-agent the call launched is, when the frame says.
pub(super) fn subagent_progress(meta: Option<&Value>) -> Option<SubagentProgress> {
    let said = meta?.get(SUBAGENT_PROGRESS_META_KEY)?;
    let count = |key: &str| said.get(key).and_then(Value::as_u64);
    let progress = SubagentProgress {
        tool_calls: count("toolCallCount"),
        turns: count("turnCount"),
        duration_ms: count("durationMs"),
        context_percent: said.get("contextUsagePct").and_then(Value::as_f64),
    };
    (progress != SubagentProgress::default()).then_some(progress)
}

/// Whether the call stands for a context compaction.
pub(super) fn is_compaction(meta: Option<&Value>) -> bool {
    match meta.and_then(|meta| meta.get(COMPACTION_META_KEY)) {
        Some(Value::Bool(on)) => *on,
        Some(Value::Object(marker)) => marker
            .get("version")
            .and_then(Value::as_u64)
            .is_some_and(|version| version >= 1),
        _ => false,
    }
}

/// A command's exit code, where a dialect lifted it off the frame.
pub(super) fn exit_code(meta: Option<&Value>) -> Option<i32> {
    i32::try_from(meta?.get("codeg.exitCode")?.as_i64()?).ok()
}

fn text_at<'a>(meta: Option<&'a Value>, key: &str, field: &str) -> Option<&'a str> {
    non_blank(meta?.get(key)?.get(field)?.as_str()?)
}

fn flag_at(meta: Option<&Value>, key: &str, field: &str) -> bool {
    meta.and_then(|meta| meta.get(key)?.get(field)?.as_bool()) == Some(true)
}

fn text<'a>(input: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    non_blank(input.get(key)?.as_str()?)
}

fn non_blank(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty()).then_some(value)
}
