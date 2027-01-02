//! The family a tool call renders as ([`ToolCanonical`], DESIGN §2.3
//! "`tool_call` fields"), from the native tool name and its input: the Rust
//! port of the name rules in `src/lib/tool-call-normalization.ts`
//! (`normalizeToolName`, `canonicalizeToolName`, `inferFromFreeformName`,
//! `inferFromInput`, the Codex MCP / code-mode / web-search rules and the
//! per-agent shapes that need only a name and an input), read through the
//! family switch of `src/lib/activity/describe-tool-call.ts` (`toolStepKind`).
//!
//! # Order
//!
//! A history record names its tool, so the name decides, as on the
//! frontend's history path. The input decides what the name leaves open (an
//! unknown or catch-all name), and before the name only for the shapes that
//! name the call themselves: Codex collab ops (`senderThreadId`,
//! `receiverThreadIds`, `agentsStates`), Cline's `use_mcp_tool {server_name,
//! tool_name}`, codex-acp's MCP envelope `{server, tool, arguments}` under
//! its `<server>: <tool>` / `mcp.<server>.<tool>` name, and Codex's web-search
//! marker (`{type: "webSearch", query}`, even under `Search`). A name that reads as
//! `bash` whose input is a code-mode script (OpenCode's `execute {code}`) is
//! a script, not a command.
//!
//! # Where the enum and the frontend's names part
//!
//! The frozen enum files a few tools the TS rules leave generic or put
//! elsewhere; the enum wins:
//! - `view_image` is `image_view` (TS: `read`).
//! - `update_plan`, `TaskGet` and Gemini's `write_todos` are `todo` (TS:
//!   generic).
//! - `Task` is `subagent` (TS: generic unless the input has
//!   `subagent_type`), as are OpenCode's `delegate_task` / `background_task`.
//! - `BashOutput`, `KillShell` / `KillBash`, `TaskOutput`, `TaskStop`,
//!   `write_stdin`, Codex's `wait`, Grok's `get_command_or_subagent_output`
//!   and OpenCode's `background_output` / `background_cancel` are
//!   `background`.
//! - `MultiEdit`, Gemini's `replace` and Grok's `search_replace` are `edit`;
//!   Gemini's `run_shell_command`, `list_directory`, `search_file_content` and
//!   `google_web_search` get their families.
//! - Code-mode scripts (`codex_script`, OpenCode `execute {code}`) are
//!   `other`: the enum has no script family (the TS draws a "script" row).
//!   One whose code calls `delegate_to_agent(…)` outside strings and comments
//!   is `codeg` (a lighter scan than `codeg-core`'s `delegation_shape`, which
//!   this crate sits below).
//! - An MCP call is `mcp`, or `codeg` when its server is Codeg's own. A
//!   codeg-mcp tool that has a family keeps it: `ask_user_question` is
//!   `question`, the goal tools are `goal`. Cursor and Grok also spell MCP
//!   calls `<server>__<tool>`.
//!
//! Not ported: live title sniffing (`inferLiveToolName`,
//! `extractToolNameFromLiveCallTitle`) and the `_meta` readers, which are the
//! ACP dialects' (A22); and `aliasToolInputKeys`, which never changes a family
//! (`inferFromInput` reads both spellings itself).

use std::borrow::Cow;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value};

use codeg_protocol::agent::{ToolCanonical, ToolKind};

use crate::models::AgentType;

/// The tool family the UI renders (frozen `ToolCanonical`), from the native
/// tool name and its input. See the module docs for the rules.
pub fn canonical_tool(kind: AgentType, native_name: &str, input: Option<&Value>) -> ToolCanonical {
    let object = input.and_then(Value::as_object);
    if let Some(object) = object {
        if is_codex_collab_input(object) {
            return ToolCanonical::Subagent;
        }
        if let Some(name) = codex_mcp_tool_name(object, native_name) {
            return mcp_family(kind, &name);
        }
        // Codex's explicit web-search marker beats a generic name (`Search`).
        if has_key(object, "query") && is_web_search_marker(object) {
            return ToolCanonical::WebSearch;
        }
    }
    let normalized = normalize_tool_name(native_name).to_lowercase();
    if let Some(object) = object {
        if normalized == "tool" {
            if let Some(name) = cline_mcp_tool_name(object) {
                return mcp_family(kind, &name);
            }
        }
        if normalized == "bash" {
            if let Some(code) = code_mode_script(object) {
                return if calls_delegate_to_agent(code) {
                    ToolCanonical::Codeg
                } else {
                    ToolCanonical::Other
                };
            }
        }
    }
    if let Some(family) = family_by_name(kind, native_name, &normalized) {
        return family;
    }
    input
        .and_then(|input| family_by_input(input, native_name))
        .unwrap_or(ToolCanonical::Other)
}

/// The ACP `kind` string (`"read"`, `"edit"`, …) → [`ToolKind`]. `None` when
/// there is none; a kind ACP doesn't define reads as [`ToolKind::Other`], as
/// it does on the wire.
pub fn tool_kind(acp_kind: &str) -> Option<ToolKind> {
    let kind = acp_kind.trim();
    if kind.is_empty() {
        return None;
    }
    Some(match kind.to_ascii_lowercase().as_str() {
        "read" => ToolKind::Read,
        "edit" => ToolKind::Edit,
        "delete" => ToolKind::Delete,
        "move" => ToolKind::Move,
        "search" => ToolKind::Search,
        "execute" => ToolKind::Execute,
        "think" => ToolKind::Think,
        "fetch" => ToolKind::Fetch,
        "switch_mode" | "switch-mode" | "switchmode" => ToolKind::SwitchMode,
        _ => ToolKind::Other,
    })
}

/// The family of an MCP call named `mcp__<server>__<tool>`: a Codeg tool's
/// own family, else `mcp` / `codeg` by its server.
fn mcp_family(kind: AgentType, name: &str) -> ToolCanonical {
    family_by_name(kind, name, &normalize_tool_name(name).to_lowercase())
        .unwrap_or(ToolCanonical::Mcp)
}

/// The family the name alone gives, `normalized` being
/// [`normalize_tool_name`] of it, lower-cased.
fn family_by_name(kind: AgentType, raw: &str, normalized: &str) -> Option<ToolCanonical> {
    let spelled = canonicalize_tool_name(strip_quotes(raw.trim()));
    // Kiro names no server, and has no tools of its own by these names.
    if kind == AgentType::Kiro && COMPANION_AGENT_TOOLS.contains(&spelled.as_str()) {
        return Some(ToolCanonical::Codeg);
    }
    if let Some(family) = enum_family(&spelled) {
        return Some(family);
    }
    if let Some(family) = normalized_family(normalized) {
        return Some(family);
    }
    if let Some((server, tool)) = mcp_server(raw) {
        return Some(server_family(server, tool));
    }
    if matches!(kind, AgentType::Cursor | AgentType::Grok) {
        if let Some((server, tool)) = raw.trim().split_once("__") {
            if !server.is_empty() && !tool.is_empty() {
                return Some(server_family(server, tool));
            }
        }
    }
    None
}

/// Names the frozen enum files differently from the TS normalization (see the
/// module docs), by their canonicalized spelling.
fn enum_family(canonical: &str) -> Option<ToolCanonical> {
    Some(match canonical {
        "view_image" | "functions_view_image" => ToolCanonical::ImageView,
        "update_plan" | "functions_update_plan" | "task_get" => ToolCanonical::Todo,
        "task" | "delegate_task" | "background_task" => ToolCanonical::Subagent,
        "background_output" | "background_cancel" | "task_output" | "task_stop" => {
            ToolCanonical::Background
        }
        _ => return None,
    })
}

/// `toolStepKind`'s switch, over a lower-cased normalized name, plus the
/// names the enum lists that the TS leaves generic. `None` for the catch-alls
/// (`tool`, `task`) and unknown names.
fn normalized_family(name: &str) -> Option<ToolCanonical> {
    Some(match name {
        "bash" | "exec_command" | "run_shell_command" => ToolCanonical::Shell,
        "wait"
        | "write_stdin"
        | "bashoutput"
        | "bash_output"
        | "killshell"
        | "kill_shell"
        | "killbash"
        | "kill_bash"
        | "taskoutput"
        | "taskstop"
        | "get_command_or_subagent_output" => ToolCanonical::Background,
        "read" | "read file" => ToolCanonical::Read,
        "write" => ToolCanonical::Write,
        "edit" | "apply_patch" | "multiedit" | "multi_edit" | "notebookedit" | "notebook_edit"
        | "delete" | "move" | "replace" | "search_replace" => ToolCanonical::Edit,
        "grep" | "search_file_content" => ToolCanonical::Search,
        "glob" | "find" | "ls" | "list_directory" | "list_dir" => ToolCanonical::Glob,
        "webfetch" => ToolCanonical::WebFetch,
        "websearch" | "google_web_search" => ToolCanonical::WebSearch,
        "todowrite" | "taskcreate" | "taskupdate" | "tasklist" | "taskget" | "write_todos" => {
            ToolCanonical::Todo
        }
        "agent" | "collab_agent" => ToolCanonical::Subagent,
        "enterplanmode" | "exitplanmode" | "switch_mode" | "plan_review" => ToolCanonical::PlanMode,
        "question" => ToolCanonical::Question,
        "skill" => ToolCanonical::Skill,
        "monitor" => ToolCanonical::Monitor,
        "create_goal" | "update_goal" | "get_goal" => ToolCanonical::Goal,
        "lsp" => ToolCanonical::Lsp,
        OWN_AGENT_TOOL
        | "delegate_to_agent"
        | "get_delegation_status"
        | "cancel_delegation"
        | "resume_delegation"
        | "steer_delegation"
        | "check_user_feedback"
        | "get_session_info"
        | "task_progress"
        | "task_complete"
        | "create_automation"
        | "create_work_task" => ToolCanonical::Codeg,
        // OpenCode's `<server>_<tool>` names for the Context7 server.
        "context7_query-docs" | "context7_resolve-library-id" => ToolCanonical::Mcp,
        // Rows of their own on the frontend that no family covers; settled
        // here so their input never reads as something else.
        "codex_script"
        | "attempt_completion"
        | "sandboxnetworkaccess"
        | "memory_recall"
        | "context_compaction" => ToolCanonical::Other,
        _ => return None,
    })
}

/// `codeg` for Codeg's own MCP servers (`codeg`, `codeg-mcp`,
/// `codeg-delegate`, …), `mcp` for any other, and for an agent tool: one of
/// codeg's was known by its whole name ([`is_own_agent_tool`]).
fn server_family(server: &str, tool: &str) -> ToolCanonical {
    let server = server.trim().to_ascii_lowercase();
    if COMPANION_AGENT_TOOLS.contains(&canonicalize_tool_name(tool).as_str()) {
        ToolCanonical::Mcp
    } else if server == "codeg" || server.starts_with("codeg-") || server.starts_with("codeg_") {
        ToolCanonical::Codeg
    } else {
        ToolCanonical::Mcp
    }
}

/// `parseMcpToolName`'s server and tool: `mcp__<server>__<tool>`, or
/// `<server>/<tool>` (also `.` and `:`) unless the prefix is a function
/// namespace.
fn mcp_server(raw: &str) -> Option<(&str, &str)> {
    static PREFIXED: OnceLock<Regex> = OnceLock::new();
    static SEPARATED: OnceLock<Regex> = OnceLock::new();
    let prefixed =
        PREFIXED.get_or_init(|| Regex::new(r"(?i)^mcp__(.+?)__(.+)$").expect("mcp name regex"));
    let separated = SEPARATED.get_or_init(|| {
        Regex::new(r"^([A-Za-z0-9][A-Za-z0-9_-]*)[/.:]([A-Za-z0-9][A-Za-z0-9_.-]*)$")
            .expect("separated mcp name regex")
    });
    let name = raw.trim();
    if let Some(captures) = prefixed.captures(name) {
        return Some((captures.get(1)?.as_str(), captures.get(2)?.as_str()));
    }
    let captures = separated.captures(name)?;
    let (server, tool) = (captures.get(1)?.as_str(), captures.get(2)?.as_str());
    let namespace = matches!(
        server.to_ascii_lowercase().as_str(),
        "functions" | "multi_tool_use" | "tools"
    );
    (!namespace).then_some((server, tool))
}

/// `inferFromInput`, for a call the name left open. `title` is the native
/// name (history has no ACP title or kind).
fn family_by_input(input: &Value, title: &str) -> Option<ToolCanonical> {
    let raw: Cow<'_, str> = match input {
        Value::String(text) => Cow::Borrowed(text.as_str()),
        other => Cow::Owned(other.to_string()),
    };
    if raw.contains("*** Begin Patch") {
        return Some(ToolCanonical::Edit);
    }
    // TS also reads a non-JSON input as a command when the ACP kind is absent
    // or `execute`; history has no kind, and a name that says `bash` was
    // settled by name already.
    let object = input.as_object()?;

    // Cursor's MCP calls: `{providerIdentifier, toolName, args}`.
    let provider = object.get("providerIdentifier").and_then(Value::as_str);
    let tool = object
        .get("toolName")
        .and_then(Value::as_str)
        .filter(|tool| !tool.is_empty());
    if let (Some(provider), Some(tool)) = (provider, tool) {
        let name = if provider.is_empty() {
            tool.to_owned()
        } else {
            format!("{provider}__{tool}")
        };
        let family = normalized_family(&normalize_tool_name(&name).to_lowercase());
        return Some(family.unwrap_or(if provider.is_empty() {
            ToolCanonical::Other
        } else {
            server_family(provider, tool)
        }));
    }

    let has = |keys: &[&str]| {
        keys.iter()
            .any(|key| object.get(*key).is_some_and(|value| !value.is_null()))
    };
    if has(&[
        "command",
        "cmd",
        "script",
        "args",
        "argv",
        "command_args",
        // Antigravity's exec tools, both spellings.
        "command_line",
        "CommandLine",
    ]) {
        return Some(ToolCanonical::Shell);
    }
    if has(&[
        "old_string",
        "new_string",
        "replace_all",
        "oldString",
        "newString",
        "replaceAll",
        "changes",
    ]) {
        return Some(ToolCanonical::Edit);
    }
    if has(&["todos"]) {
        return Some(ToolCanonical::Todo);
    }
    let named = normalize_tool_name(title).to_lowercase();
    // `query` alone is a common MCP argument, not a web search.
    if has(&["query"])
        && (matches!(named.as_str(), "websearch" | "web_search")
            || is_codex_web_search_title(title)
            || is_gemini_web_search_title(title)
            || is_web_search_marker(object))
    {
        return Some(ToolCanonical::WebSearch);
    }
    if has(&["url"]) {
        return Some(ToolCanonical::WebFetch);
    }
    let pattern = has(&["pattern"]);
    let glob = has(&["glob"]);
    if pattern {
        return Some(if glob {
            ToolCanonical::Glob
        } else {
            ToolCanonical::Search
        });
    }
    if glob {
        return Some(ToolCanonical::Glob);
    }
    if has(&["question", "questions"]) {
        return Some(ToolCanonical::Question);
    }
    if has(&["subagent_type", "subagentType"]) {
        return Some(ToolCanonical::Subagent);
    }
    // The TS's generic "task" tool: settled, and no path rule below applies.
    if has(&["taskId", "task_id", "subject"]) {
        return Some(ToolCanonical::Other);
    }
    // Cursor's `_toolName` stamp; its `task` is the sub-agent tool.
    if let Some(hint) = object
        .get("_toolName")
        .and_then(Value::as_str)
        .filter(|hint| !hint.is_empty())
    {
        if hint == "task" {
            return Some(ToolCanonical::Subagent);
        }
        let name = normalize_tool_name(&snake_case(hint)).to_lowercase();
        return Some(normalized_family(&name).unwrap_or(ToolCanonical::Other));
    }
    if has(&["file_path", "notebook_path", "path", "filePath"]) {
        if has(&["content", "new_source", "cell_type", "edit_mode"]) {
            return Some(ToolCanonical::Write);
        }
        return Some(match named.as_str() {
            "edit" => ToolCanonical::Edit,
            "write" => ToolCanonical::Write,
            _ => ToolCanonical::Read,
        });
    }
    None
}

/// codex-acp's collab ops carry these three inter-agent keys (present, not
/// necessarily set).
fn is_codex_collab_input(object: &Map<String, Value>) -> bool {
    ["senderThreadId", "receiverThreadIds", "agentsStates"]
        .iter()
        .all(|key| object.contains_key(*key))
}

/// `mcp__<server>__<tool>` for codex-acp's MCP envelope `{server, tool,
/// arguments}` (nothing else) under the name codex-acp gives that server and
/// tool: `<server>: <tool>` from 2.13.0, `mcp.<server>.<tool>` before.
fn codex_mcp_tool_name(object: &Map<String, Value>, title: &str) -> Option<String> {
    let server = object.get("server")?.as_str()?.trim();
    let tool = object.get("tool")?.as_str()?.trim();
    if server.is_empty()
        || tool.is_empty()
        || !object
            .keys()
            .all(|key| matches!(key.as_str(), "server" | "tool" | "arguments"))
    {
        return None;
    }
    let spoken = title.trim();
    (spoken == format!("{server}: {tool}") || spoken == format!("mcp.{server}.{tool}"))
        .then(|| format!("mcp__{server}__{tool}"))
}

/// Cline's `use_mcp_tool {server_name, tool_name}` as `mcp__<server>__<tool>`.
fn cline_mcp_tool_name(object: &Map<String, Value>) -> Option<String> {
    let server = object.get("server_name")?.as_str()?;
    let tool = object.get("tool_name")?.as_str()?;
    (!server.is_empty() && !tool.is_empty()).then(|| format!("mcp__{server}__{tool}"))
}

/// The script of a code-mode `execute {code}` call: a non-blank `code` and
/// nothing a command carries.
fn code_mode_script(object: &Map<String, Value>) -> Option<&str> {
    let code = object.get("code")?.as_str()?;
    let command_like = ["command", "cmd", "script", "args", "argv"]
        .iter()
        .any(|key| object.contains_key(*key));
    (!code.trim().is_empty() && !command_like).then_some(code)
}

/// Whether `object` has `key`, set (not `null`).
fn has_key(object: &Map<String, Value>, key: &str) -> bool {
    object.get(key).is_some_and(|value| !value.is_null())
}

/// Codex's web-search input marker, `type: "webSearch"` (any spelling).
fn is_web_search_marker(object: &Map<String, Value>) -> bool {
    object
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| canonicalize_tool_name(kind).replace('_', "") == "websearch")
}

/// Whether a code-mode script calls `delegate_to_agent(…)` in its code, not
/// in a string or a comment (`//`, `/* … */`, a line starting with `#`).
///
/// A lighter cut of `codeg-core`'s `acp::delegation_shape::
/// code_mode_delegates`, which sits above this crate: any such call counts,
/// not only one reached through a `tools` accessor, and regex literals are not
/// weighed. It only names the family, so a false positive draws a Codeg card.
fn calls_delegate_to_agent(code: &str) -> bool {
    const NAME: &[u8] = b"delegate_to_agent";
    let b = code.as_bytes();
    let is_ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$';
    let mut i = 0;
    let mut line_start = true;
    while i < b.len() {
        let c = b[i];
        match c {
            b'\n' => {
                line_start = true;
                i += 1;
                continue;
            }
            b' ' | b'\t' | b'\r' => {
                i += 1;
                continue;
            }
            _ => {}
        }
        let at_line_start = line_start;
        line_start = false;
        match c {
            b'#' if at_line_start => i = line_end(b, i),
            b'/' if b.get(i + 1) == Some(&b'/') => i = line_end(b, i),
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = code[i + 2..].find("*/").map_or(b.len(), |end| i + 2 + end + 2);
            }
            b'\'' | b'"' | b'`' => i = quoted_end(b, i),
            _ if b[i..].starts_with(NAME) && (i == 0 || !is_ident(b[i - 1])) => {
                let mut next = i + NAME.len();
                while b.get(next).is_some_and(|c| c.is_ascii_whitespace()) {
                    next += 1;
                }
                if b.get(next) == Some(&b'(') {
                    return true;
                }
                i += NAME.len();
            }
            _ => i += 1,
        }
    }
    false
}

/// The index of the line break ending the line at `from` (or the end).
fn line_end(b: &[u8], from: usize) -> usize {
    b[from..]
        .iter()
        .position(|&c| c == b'\n')
        .map_or(b.len(), |at| from + at)
}

/// The index just past the string literal opened by the quote at `open`
/// (backslash escapes skipped), or the end when it never closes.
fn quoted_end(b: &[u8], open: usize) -> usize {
    let quote = b[open];
    let mut i = open + 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            c if c == quote => return i + 1,
            _ => i += 1,
        }
    }
    b.len()
}

/// `normalizeToolName` (uncached, without the live-title rule): an alias, a
/// family name the rules recognize, or the name itself with its quotes
/// trimmed. Not lower-cased when nothing matched.
fn normalize_tool_name(tool_name: &str) -> String {
    let raw = tool_name.trim();
    let trimmed = strip_quotes(raw);
    if trimmed.is_empty() {
        return "tool".to_owned();
    }
    if let Some(alias) = exact_alias(&trimmed.to_lowercase()) {
        return alias.to_owned();
    }
    if let Some(goal) = goal_update_tool(trimmed) {
        return goal.to_owned();
    }
    // Matched against `raw`: these titles end in the quote that closes the
    // query or path, which the trim above eats.
    if is_codex_search_title(raw) {
        return "grep".to_owned();
    }
    if is_codex_list_files_title(raw) {
        return "glob".to_owned();
    }
    let canonical = canonicalize_tool_name(trimmed);
    if let Some(alias) = exact_alias(&canonical) {
        return alias.to_owned();
    }
    if let Some(name) = companion_suffix(&canonical) {
        return name.to_owned();
    }
    if let Some(name) = infer_from_freeform_name(trimmed) {
        return name.to_owned();
    }
    trimmed.to_owned()
}

/// The TS trim: leading `: ： ' " ` “ ” ‘ ’` and whitespace, trailing quotes
/// and whitespace.
fn strip_quotes(raw: &str) -> &str {
    raw.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, ':' | '：' | '\'' | '"' | '`' | '“' | '”' | '‘' | '’')
    })
    .trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, '\'' | '"' | '`' | '“' | '”' | '‘' | '’')
    })
}

/// `canonicalizeToolName`: trimmed, lower-cased, `(`, `)` and `.` → `_`, and
/// every run of whitespace and `-` → one `_`.
fn canonicalize_tool_name(input: &str) -> String {
    let lowered: String = input
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if matches!(c, '(' | ')' | '.') { '_' } else { c })
        .collect();
    join_gaps(&lowered)
}

/// Every run of whitespace and `-` → one `_`.
fn join_gaps(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_gap = false;
    for c in input.chars() {
        if c.is_whitespace() || c == '-' {
            if !in_gap {
                out.push('_');
            }
            in_gap = true;
        } else {
            in_gap = false;
            out.push(c);
        }
    }
    out
}

/// `hinted.replace(/([a-z0-9])([A-Z])/g, "$1_$2").toLowerCase()`.
fn snake_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    let mut previous: Option<char> = None;
    for c in name.chars() {
        if c.is_ascii_uppercase()
            && previous.is_some_and(|p| p.is_ascii_lowercase() || p.is_ascii_digit())
        {
            out.push('_');
        }
        out.extend(c.to_lowercase());
        previous = Some(c);
    }
    out
}

/// `EXACT_TOOL_NAME_ALIASES`, looked up by the lower-cased name and by its
/// canonical spelling.
fn exact_alias(key: &str) -> Option<&'static str> {
    Some(match key {
        "shell_command"
        | "functions.shell_command"
        | "run_terminal_command"
        | "shell"
        | "run_command"
        | "powershell"
        | "execute_command"
        | "execute" => "bash",
        "exec_command" | "functions.exec_command" => "exec_command",
        "functions.read" | "read_file" | "read_text_file" | "readfile" | "read file"
        | "view_image" | "mcp__acp__read" => "read",
        "functions.edit" | "change" | "functions.change" | "changes" | "edit_file"
        | "update_file" | "mcp__acp__edit" | "editfile" | "replace_in_file"
        | "ast_grep_replace" => "edit",
        "functions.write" | "write_file" | "mcp__acp__write" | "writefile" | "write_to_file" => {
            "write"
        }
        "functions.apply_patch" | "patch" => "apply_patch",
        "todowrite" | "todo_write" => "todowrite",
        "task_update" => "taskupdate",
        "task_create" => "taskcreate",
        "task_list" => "tasklist",
        "enter_plan_mode" => "enterplanmode",
        "exit_plan_mode" => "exitplanmode",
        "web_fetch" | "browser_action" | "fetch" => "webfetch",
        "web_search" => "websearch",
        "context7_query_docs" => "context7_query-docs",
        "context7_resolve_library_id" => "context7_resolve-library-id",
        "agent" | "spawn_agent" | "spawn_subagent" | "subagent" | "call_omo_agent" => "agent",
        "monitor" => "monitor",
        "sandboxnetworkaccess" => "sandboxnetworkaccess",
        "searchtext" | "search_text" | "search_files" | "list_code_definition_names"
        | "ast_grep_search" | "search" => "grep",
        "list_files" => "glob",
        "attempt_completion" => "attempt_completion",
        "ask_followup_question"
        | "request_user_input"
        | "question"
        | "ask_user_question"
        | "askuserquestion"
        | "ask_question"
        | "mcp__codeg-mcp__ask_user_question" => "question",
        "use_mcp_tool" | "other" => "tool",
        "codex_script" => "codex_script",
        "wait" => "wait",
        "write_stdin" => "write_stdin",
        "wait_agent" | "close_agent" | "update_plan" | "delegate_task" | "background_task"
        | "background_cancel" | "background_output" | "think" => "task",
        "create_goal" | "functions.create_goal" => "create_goal",
        "update_goal" | "functions.update_goal" => "update_goal",
        "delegate_to_agent"
        | "mcp__codeg-mcp__delegate_to_agent"
        | "mcp__codeg-delegate__delegate_to_agent"
        | "mcp__codeg__delegate_to_agent" => "delegate_to_agent",
        "get_delegation_status" => "get_delegation_status",
        "cancel_delegation" => "cancel_delegation",
        "resume_delegation" => "resume_delegation",
        "steer_delegation" => "steer_delegation",
        "get_session_info" => "get_session_info",
        "task_progress" => "task_progress",
        "task_complete" => "task_complete",
        "create_automation" => "create_automation",
        "create_work_task" => "create_work_task",
        "check_user_feedback"
        | "mcp__codeg-mcp__check_user_feedback"
        | "mcp__codeg__check_user_feedback" => "check_user_feedback",
        "slashcommand" => "skill",
        "lsp_diagnostics" | "lsp_document_symbols" | "lsp_goto_definition" | "lsp_servers" => {
            "lsp"
        }
        "switch_mode" => "switch_mode",
        _ => return None,
    })
}

/// The codeg-mcp tools under any host's server prefix and separator
/// (`mcp__<server>__<tool>`, `<server>/<tool>`, `<server>_<tool>`, …): the
/// suffix after a character that is not `[a-z0-9]`.
const COMPANION_SUFFIXES: &[(&str, &str)] = &[
    ("delegate_to_agent", "delegate_to_agent"),
    ("get_delegation_status", "get_delegation_status"),
    ("cancel_delegation", "cancel_delegation"),
    ("resume_delegation", "resume_delegation"),
    ("steer_delegation", "steer_delegation"),
    ("create_goal", "create_goal"),
    ("update_goal", "update_goal"),
    ("get_session_info", "get_session_info"),
    ("task_progress", "task_progress"),
    ("task_complete", "task_complete"),
    ("create_automation", "create_automation"),
    ("create_work_task", "create_work_task"),
    ("ask_user_question", "question"),
    ("check_user_feedback", "check_user_feedback"),
];

/// The tools agents have for one another. Other servers, and agents themselves
/// (Codex's `list_agents`, Cursor's `stop_agent`), have some of the same name:
/// they are codeg's under its own server name only ([`is_own_agent_tool`]).
const COMPANION_AGENT_TOOLS: &[&str] = &["start_agent", "tell_agent", "list_agents", "stop_agent"];

/// What one of them normalizes to. No tool has a name like it.
const OWN_AGENT_TOOL: &str = "codeg-mcp agent tool";

/// Whether `name` is `tool` behind the name of codeg's server (`codeg-mcp`,
/// `codeg` in Pi) in any host's spelling, `AGENT_TOOL_RE` of the TS. Only an
/// `mcp`, and the `Run` of Antigravity's titles, may stand ahead of the
/// server: `other-codeg` is another one.
pub fn is_own_agent_tool(name: &str, tool: &str) -> bool {
    let gap = |c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit());
    let name = canonicalize_tool_name(strip_quotes(name));
    let Some(head) = name.strip_suffix(tool) else {
        return false;
    };
    let server = head.trim_end_matches(gap);
    let whole = server.strip_prefix("run_").unwrap_or(server);
    let whole = whole
        .strip_prefix("mcp")
        .filter(|rest| rest.starts_with(gap))
        .map_or(whole, |rest| rest.trim_start_matches(gap));
    server.len() < head.len() && matches!(whole, "codeg" | "codeg_mcp")
}

/// The name of codeg's tool that `title` stands for, in the spelling every
/// reader knows (`mcp__codeg-mcp__start_agent`), where a host spells it in a way
/// of its own:
/// - a server renamed for its session: DeepSeek's `a1_codeg-mcp`, Hermes'
///   `editor_codeg_mcp_1f2e3d4c`;
/// - its arguments in the title: `<name>: …` (Hermes, Cline, OpenClaw),
///   `<tool>(…)` (Gemini, which then leaves out the server);
/// - `<tool> (<server> MCP Server)` (Gemini, its history too).
///
/// `None` for any other name, and for one that is known as it is.
pub fn codeg_tool_name(kind: AgentType, title: &str) -> Option<String> {
    static PARTS: OnceLock<Regex> = OnceLock::new();
    let parts = PARTS.get_or_init(|| {
        let mut tools: Vec<&str> = COMPANION_AGENT_TOOLS.to_vec();
        tools.extend(COMPANION_SUFFIXES.iter().map(|(tool, _)| *tool));
        let tools = tools.join("|");
        let server = r"(?:a\d+_)?codeg(?:[-_]mcp)?|editor_codeg_mcp_[0-9a-f]{8}";
        Regex::new(&format!(
            r"(?ix)^(?:
                (?:mcp_{{1,2}})? (?:{server}) [^a-z0-9]+ (?<named>{tools}) (?: :\s.* | \(.* )?
                | (?<shown>{tools}) \s\((?:{server})\ MCP\ Server\)
                | (?<bare>{tools}) \(.*
            )$"
        ))
        .expect("codeg tool title regex")
    });
    let title = title.trim();
    // What follows the name can be of any length, over several lines.
    let line = title.lines().next()?;
    let found = parts.captures(line)?;
    let tool = found
        .name("named")
        .or_else(|| found.name("shown"))
        .or_else(|| found.name("bare").filter(|_| kind == AgentType::Gemini))?;
    let tool = tool.as_str().to_ascii_lowercase();
    let is_known = companion_suffix(&canonicalize_tool_name(strip_quotes(title))).is_some();
    (!is_known).then(|| format!("mcp__codeg-mcp__{tool}"))
}

fn companion_suffix(canonical: &str) -> Option<&'static str> {
    if COMPANION_AGENT_TOOLS
        .iter()
        .any(|tool| is_own_agent_tool(canonical, tool))
    {
        return Some(OWN_AGENT_TOOL);
    }
    COMPANION_SUFFIXES
        .iter()
        .find(|(suffix, _)| {
            canonical
                .strip_suffix(*suffix)
                .and_then(|head| head.chars().next_back())
                .is_some_and(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit()))
        })
        .map(|(_, name)| *name)
}

/// `parseGoalUpdateTitle`: Codex's `Goal updated (<status>): <objective>`.
fn goal_update_tool(title: &str) -> Option<&'static str> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?is)^goal updated\s*\(([^)]+)\)\s*[:：]\s*(.*)$").expect("goal title regex")
    });
    let captures = re.captures(title.trim())?;
    let status = join_gaps(&captures.get(1)?.as_str().trim().to_lowercase());
    let objective = captures.get(2)?.as_str().trim();
    if status.is_empty() || objective.is_empty() {
        return None;
    }
    Some(if status == "active" {
        "create_goal"
    } else {
        "update_goal"
    })
}

/// codex-acp's search command-action titles (`parseCodexSearchTitle`):
/// `Search for '<query>' in <path>`, `Search for '<query>'`,
/// `Search in '<path>'`, `Search`.
fn is_codex_search_title(title: &str) -> bool {
    let title = title.trim();
    if title == "Search" {
        return true;
    }
    if let Some(rest) = title.strip_prefix("Search for '") {
        const SEPARATOR: &str = "' in ";
        if let Some(at) = rest.rfind(SEPARATOR) {
            if at > 0 && !rest[at + SEPARATOR.len()..].trim().is_empty() {
                return true;
            }
        }
        return rest
            .strip_suffix('\'')
            .is_some_and(|query| !query.is_empty());
    }
    title
        .strip_prefix("Search in '")
        .and_then(|rest| rest.strip_suffix('\''))
        .is_some_and(|path| !path.is_empty())
}

/// codex-acp's list-files titles: `List files in '<path>'`, `List files`.
fn is_codex_list_files_title(title: &str) -> bool {
    let title = title.trim();
    title == "List files"
        || title
            .strip_prefix("List files in '")
            .and_then(|rest| rest.strip_suffix('\''))
            .is_some_and(|path| !path.is_empty())
}

/// Codex's web-search follow-up titles (`Web search: …`, `Open page …`,
/// `Find in page …`).
fn is_codex_web_search_title(title: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:web\s+search|open\s+page|find\s+in\s+page)(?:\s*:|\s|$)")
            .expect("codex web search title regex")
    })
    .is_match(title.trim())
}

/// Gemini's `Searching the web for: "<query>"`.
fn is_gemini_web_search_title(title: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^searching\s+the\s+web\s+for\s*:").expect("gemini web search title regex")
    })
    .is_match(title.trim())
}

struct FreeformRule {
    pattern: Regex,
    name: &'static str,
    /// Only where the match is not a segment of a path or a hyphenated name
    /// (the TS `(?<![-./\\])…(?![-./\\])`, which `regex` has no syntax for).
    outside_paths: bool,
}

/// `inferFromFreeformName`'s rules, in order. `(?-u:\b)` is the ASCII word
/// boundary JavaScript's `\b` is.
fn freeform_rules() -> &'static [FreeformRule] {
    static RULES: OnceLock<Vec<FreeformRule>> = OnceLock::new();
    RULES.get_or_init(|| {
        [
            (
                r"(?-u:\b)(?:shell|bash|exec(?:ute)?)\s*[_-]?(?:command|cmd)?(?-u:\b)",
                "bash",
                false,
            ),
            (r"apply\s*[_-]?patch", "apply_patch", false),
            (r"^change(?:$|[\s:/_-])", "edit", false),
            (r"^read(?:$|[\s:/-])", "read", false),
            (r"^edit(?:$|[\s:/-])", "edit", false),
            (r"^write(?:$|[\s:/-])", "write", false),
            (r"^grep(?:(?-u:\b)|[_\s:-])", "grep", false),
            (r"^glob(?:(?-u:\b)|[_\s:-])", "glob", false),
            (r"^webfetch(?:(?-u:\b)|[_\s:-])", "webfetch", false),
            (r"^websearch(?:(?-u:\b)|[_\s:-])", "websearch", false),
            (r"(?-u:\b)web[_\s-]?search(?-u:\b)", "websearch", false),
            (r"(?-u:\b)grep(?-u:\b)", "grep", false),
            (r"(?-u:\b)agent(?-u:\b)", "agent", true),
            (r"(?-u:\b)lsp(?-u:\b)", "lsp", false),
            (r"^todowrite(?:(?-u:\b)|[_\s:-])", "todowrite", false),
            (r"^taskupdate(?:(?-u:\b)|[_\s:-])", "taskupdate", false),
            (r"^taskcreate(?:(?-u:\b)|[_\s:-])", "taskcreate", false),
            (r"^tasklist(?:(?-u:\b)|[_\s:-])", "tasklist", false),
            (r"^task(?:(?-u:\b)|[_\s:-])", "task", false),
            (
                r"(?-u:\b)ask\s*(?:user)?\s*question(?-u:\b)",
                "question",
                false,
            ),
        ]
        .into_iter()
        .map(|(pattern, name, outside_paths)| FreeformRule {
            pattern: Regex::new(pattern).expect("freeform tool-name rule"),
            name,
            outside_paths,
        })
        .collect()
    })
}

fn infer_from_freeform_name(input: &str) -> Option<&'static str> {
    let normalized = input.trim().to_lowercase();
    if normalized.is_empty() {
        return None;
    }
    freeform_rules()
        .iter()
        .find(|rule| {
            if rule.outside_paths {
                matches_outside_paths(&rule.pattern, &normalized)
            } else {
                rule.pattern.is_match(&normalized)
            }
        })
        .map(|rule| rule.name)
}

/// Whether `pattern` matches somewhere not touching `-`, `.`, `/` or `\` on
/// either side.
fn matches_outside_paths(pattern: &Regex, text: &str) -> bool {
    const PATH_CHARS: [char; 4] = ['-', '.', '/', '\\'];
    pattern.find_iter(text).any(|found| {
        let before = text[..found.start()].chars().next_back();
        let after = text[found.end()..].chars().next();
        !before.is_some_and(|c| PATH_CHARS.contains(&c))
            && !after.is_some_and(|c| PATH_CHARS.contains(&c))
    })
}

/// Name → family tables, ported from the TS tests
/// (`src/lib/tool-call-normalization.test.ts`) and the per-agent spellings
/// the parsers store.
#[cfg(test)]
mod tests {
    use super::*;
    use codeg_protocol::agent::ToolCanonical as C;
    use serde_json::json;

    fn by_name(name: &str) -> ToolCanonical {
        canonical_tool(AgentType::ClaudeCode, name, None)
    }

    fn by_input(name: &str, input: Value) -> ToolCanonical {
        canonical_tool(AgentType::ClaudeCode, name, Some(&input))
    }

    fn assert_table(table: &[(&str, ToolCanonical)]) {
        for (name, family) in table {
            assert_eq!(by_name(name), *family, "{name:?}");
        }
    }

    #[test]
    fn claude_code_tools() {
        assert_table(&[
            ("Bash", C::Shell),
            ("PowerShell", C::Shell),
            ("BashOutput", C::Background),
            ("KillShell", C::Background),
            ("KillBash", C::Background),
            ("TaskOutput", C::Background),
            ("TaskStop", C::Background),
            ("Read", C::Read),
            ("Write", C::Write),
            ("Edit", C::Edit),
            ("MultiEdit", C::Edit),
            ("NotebookEdit", C::Edit),
            ("Grep", C::Search),
            ("Glob", C::Glob),
            ("LS", C::Glob),
            ("WebFetch", C::WebFetch),
            ("WebSearch", C::WebSearch),
            ("TodoWrite", C::Todo),
            ("TaskCreate", C::Todo),
            ("TaskUpdate", C::Todo),
            ("TaskList", C::Todo),
            ("TaskGet", C::Todo),
            ("Agent", C::Subagent),
            ("Task", C::Subagent),
            ("EnterPlanMode", C::PlanMode),
            ("ExitPlanMode", C::PlanMode),
            ("AskUserQuestion", C::Question),
            ("Skill", C::Skill),
            ("Monitor", C::Monitor),
            ("LSP", C::Lsp),
            ("SandboxNetworkAccess", C::Other),
            ("mcp__acp__read", C::Read),
            ("mcp__acp__edit", C::Edit),
            ("mcp__acp__write", C::Write),
        ]);
    }

    #[test]
    fn codex_tools() {
        assert_table(&[
            ("exec_command", C::Shell),
            ("functions.exec_command", C::Shell),
            ("shell_command", C::Shell),
            ("shell", C::Shell),
            ("apply_patch", C::Edit),
            ("functions.apply_patch", C::Edit),
            ("write_stdin", C::Background),
            ("wait", C::Background),
            ("update_plan", C::Todo),
            ("spawn_agent", C::Subagent),
            ("collab_agent", C::Subagent),
            ("view_image", C::ImageView),
            ("web_search", C::WebSearch),
            ("plan_review", C::PlanMode),
            ("codex_script", C::Other),
            ("request_user_input", C::Question),
            ("mcp__github__create_issue", C::Mcp),
        ]);
    }

    #[test]
    fn opencode_gemini_cline_grok_and_antigravity_tools() {
        assert_table(&[
            // OpenCode 2's renames.
            ("patch", C::Edit),
            ("subagent", C::Subagent),
            ("task", C::Subagent),
            ("delegate_task", C::Subagent),
            ("background_output", C::Background),
            ("lsp_diagnostics", C::Lsp),
            ("slashcommand", C::Skill),
            ("context7_query-docs", C::Mcp),
            // Gemini CLI.
            ("read_file", C::Read),
            ("write_file", C::Write),
            ("replace", C::Edit),
            ("search_text", C::Search),
            ("search_file_content", C::Search),
            ("run_shell_command", C::Shell),
            ("list_directory", C::Glob),
            ("google_web_search", C::WebSearch),
            ("web_fetch", C::WebFetch),
            ("write_todos", C::Todo),
            // Cline.
            ("execute_command", C::Shell),
            ("write_to_file", C::Write),
            ("replace_in_file", C::Edit),
            ("list_files", C::Glob),
            ("search_files", C::Search),
            ("list_code_definition_names", C::Search),
            ("ask_followup_question", C::Question),
            ("browser_action", C::WebFetch),
            ("attempt_completion", C::Other),
            // Grok.
            ("run_terminal_command", C::Shell),
            ("spawn_subagent", C::Subagent),
            ("search_replace", C::Edit),
            ("get_command_or_subagent_output", C::Background),
            ("enter_plan_mode", C::PlanMode),
            ("exit_plan_mode", C::PlanMode),
            // Antigravity.
            ("run_command", C::Shell),
            ("ask_question", C::Question),
        ]);
    }

    #[test]
    fn codeg_mcp_tools_are_codeg_under_every_host_spelling() {
        for tool in [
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
        ] {
            for spelling in [
                tool.to_owned(),
                format!("mcp__codeg-mcp__{tool}"),
                format!("mcp__codeg__{tool}"),
                format!("mcp__codeg-delegate__{tool}"),
                format!("codeg-mcp/{tool}"),
                format!("codeg-mcp.{tool}"),
                format!("codeg-mcp:{tool}"),
                format!("codeg_delegate__{tool}"),
                // Antigravity's `<server>_<tool>`.
                format!("codeg-mcp_{tool}"),
            ] {
                assert_eq!(by_name(&spelling), C::Codeg, "{spelling:?}");
            }
        }
        // A suffix without a separator is some other tool.
        for name in [
            "xdelegate_to_agent",
            "xget_delegation_status",
            "xcancel_delegation",
            "xcheck_user_feedback",
        ] {
            assert_ne!(by_name(name), C::Codeg, "{name:?}");
        }
        // An unknown tool on Codeg's own server is still Codeg's.
        assert_eq!(by_name("mcp__codeg-mcp__something_new"), C::Codeg);
    }

    /// Codex has a `list_agents` of its own, Cursor a `stop_agent`, and any
    /// server may have either.
    #[test]
    fn the_agent_tools_are_codegs_behind_its_server_only() {
        for tool in COMPANION_AGENT_TOOLS {
            for spelling in [
                format!("mcp__codeg-mcp__{tool}"),
                format!("mcp__codeg_mcp__{tool}"),
                format!("mcp_codeg-mcp_{tool}"),
                format!("codeg-mcp/{tool}"),
                format!("codeg-mcp: {tool}"),
                format!("codeg-mcp_{tool}"),
                format!("codeg-mcp__{tool}"),
                format!("codeg.{tool}"),
                format!("mcp.codeg-mcp.{tool}"),
                format!("Run mcp_codeg-mcp_{tool}"),
            ] {
                assert_eq!(by_name(&spelling), C::Codeg, "{spelling:?}");
                assert!(is_own_agent_tool(&spelling, tool), "{spelling:?}");
            }
            for spelling in [
                (*tool).to_owned(),
                format!("functions.{tool}"),
                format!("mcp__crew__{tool}"),
                format!("mcp__mycodeg__{tool}"),
                format!("mcp__other-codeg__{tool}"),
                format!("other_codeg-mcp__{tool}"),
                format!("mcp__codegen__{tool}"),
                format!("codegen_{tool}"),
                format!("codeg-other/{tool}"),
                format!("mcp__codeg-other__{tool}"),
                format!("mcp__other-mcp-codeg-mcp__{tool}"),
                format!("codeg-mcp__x{tool}"),
            ] {
                assert!(!is_own_agent_tool(&spelling, tool), "{spelling:?}");
                if !spelling.starts_with("codeg-mcp") {
                    assert_ne!(by_name(&spelling), C::Codeg, "{spelling:?}");
                }
            }
            let cursors = json!({"providerIdentifier": "codeg-other", "toolName": tool});
            assert_eq!(by_input("custom", cursors), C::Mcp);
            let groks = format!("codeg-other__{tool}");
            assert_eq!(canonical_tool(AgentType::Grok, &groks, None), C::Mcp);
            // Kiro leaves the server out.
            assert_eq!(canonical_tool(AgentType::Kiro, tool, None), C::Codeg);
        }
    }

    /// Hosts' own spellings, as their calls were seen to carry them.
    #[test]
    fn a_codeg_tool_is_known_in_a_hosts_own_spelling() {
        let by = |kind: AgentType, title: &str| codeg_tool_name(kind, title);
        let start = Some("mcp__codeg-mcp__start_agent".to_owned());
        for (kind, title) in [
            (AgentType::DeepSeek, "mcp__a1_codeg-mcp__start_agent"),
            (AgentType::DeepSeek, "mcp__a12_codeg-mcp__start_agent"),
            (AgentType::Hermes, "mcp__editor_codeg_mcp_a45ed086__start_agent"),
            (AgentType::Hermes, "mcp__editor_codeg_mcp_a45ed086__start_agent: ui"),
            (AgentType::Cline, "codeg-mcp__start_agent: {\"name\":\"ui\"}"),
            (AgentType::OpenClaw, "codeg-mcp__start_agent: name: ui, task: a (b)\nc"),
            (AgentType::Gemini, "start_agent(name: ui, task: build: all)"),
            (AgentType::Gemini, "start_agent (codeg-mcp MCP Server)"),
        ] {
            assert_eq!(by(kind, title), start, "{title}");
        }
        let asks = by(AgentType::Gemini, "ask_user_question (codeg-mcp MCP Server)");
        let asks = asks.expect("one of codeg's");
        assert_eq!(by_name(&asks), C::Question);

        for (kind, title) in [
            // Known as they are.
            (AgentType::ClaudeCode, "mcp__codeg-mcp__start_agent"),
            (AgentType::Copilot, "codeg-mcp-start_agent"),
            (AgentType::Kiro, "start_agent"),
            (AgentType::DeepSeek, "mcp__a1_codeg-mcp__get_session_info"),
            // Another server's, an agent's own, or no call at all.
            (AgentType::DeepSeek, "mcp__a1_crew__start_agent"),
            (AgentType::Hermes, "mcp__editor_crew_a45ed086__start_agent: ui"),
            (AgentType::Gemini, "start_agent (crew MCP Server)"),
            (AgentType::Copilot, "list_agents"),
            (AgentType::ClaudeCode, "start_agent(name: ui)"),
            (AgentType::Cline, "echo codeg-mcp__start_agent: ui"),
        ] {
            assert_eq!(by(kind, title), None, "{title}");
        }
    }

    #[test]
    fn ask_user_question_is_a_question_under_every_host_spelling() {
        for name in [
            "question",
            "ask_user_question",
            "askuserquestion",
            "mcp__codeg-mcp__ask_user_question",
            "codeg-mcp/ask_user_question",
            "codeg-mcp.ask_user_question",
            "codeg-mcp:ask_user_question",
            "codeg-mcp_ask_user_question",
        ] {
            assert_eq!(by_name(name), C::Question, "{name:?}");
        }
        assert_ne!(by_name("xask_user_question"), C::Question);
        // A host-prefixed `ask_question` is someone else's MCP tool.
        for name in [
            "mcp__deepwiki__ask_question",
            "deepwiki/ask_question",
            "deepwiki_ask_question",
            "deepwiki: ask_question",
        ] {
            assert_ne!(by_name(name), C::Question, "{name:?}");
        }
        assert_eq!(by_name("mcp__deepwiki__ask_question"), C::Mcp);
        assert_eq!(by_name("deepwiki/ask_question"), C::Mcp);
    }

    #[test]
    fn goal_tools_across_wrappers_and_titles() {
        assert_table(&[
            ("create_goal", C::Goal),
            ("functions.create_goal", C::Goal),
            ("mcp__codeg__create_goal", C::Goal),
            ("Goal updated (active): 分析 README 文件", C::Goal),
            ("update_goal", C::Goal),
            ("functions.update_goal", C::Goal),
            ("mcp__codeg__update_goal", C::Goal),
            ("Goal updated (complete): 分析 README 文件", C::Goal),
        ]);
        assert_eq!(goal_update_tool("Goal updated (active): x"), Some("create_goal"));
        assert_eq!(goal_update_tool("Goal updated (complete): x"), Some("update_goal"));
        assert_eq!(goal_update_tool("Goal updated (active):  "), None);
    }

    #[test]
    fn windows_shells_and_look_alikes() {
        assert_eq!(by_name("powershell"), C::Shell);
        assert_eq!(by_name("PowerShell"), C::Shell);
        assert_eq!(by_name("powershell_profile_lint"), C::Other);
    }

    #[test]
    fn the_freeform_agent_rule_skips_paths_and_hyphenated_names() {
        for name in [
            "File weiquan-agent/app/main.py",
            "Read /repo/agent/index.ts",
            "src/agent.ts",
            "C:\\work\\agent\\x.py",
        ] {
            assert_ne!(by_name(name), C::Subagent, "{name:?}");
        }
        for name in ["Agent", "Explore agent", "agent: review the diff"] {
            assert_eq!(by_name(name), C::Subagent, "{name:?}");
        }
    }

    #[test]
    fn codex_command_action_titles() {
        for title in [
            "Search for 'Tests run:' in com.forwayaudio.app",
            "Search for 'TODO'",
            "Search in 'src/lib'",
            "Search",
        ] {
            assert_eq!(by_name(title), C::Search, "{title:?}");
        }
        assert_eq!(by_name("List files in 'src/components'"), C::Glob);
        assert_eq!(by_name("List files"), C::Glob);
        assert_eq!(by_name("Read file 'src/lib/a.ts'"), C::Read);
        assert_eq!(by_name("Research 'x' in y"), C::Other);
        assert_eq!(by_name("Searching for 'x'"), C::Other);
    }

    #[test]
    fn the_task_tools_stay_apart() {
        assert_eq!(by_name("task"), C::Subagent);
        assert_eq!(by_name("task_update"), C::Todo);
        assert_eq!(by_name("task_progress"), C::Codeg);
        assert_eq!(by_name("task_complete"), C::Codeg);
        assert_eq!(by_name("task_output"), C::Background);
        // The generic "task" catch-alls the TS draws as a plain tool.
        assert_eq!(by_name("wait_agent"), C::Other);
        assert_eq!(by_name("think"), C::Other);
    }

    #[test]
    fn unknown_names_and_mcp_shapes() {
        assert_eq!(by_name(""), C::Other);
        assert_eq!(by_name("  ' "), C::Other);
        assert_eq!(by_name("frobnicate"), C::Other);
        assert_eq!(by_name("github/search"), C::Mcp);
        assert_eq!(by_name("github.search"), C::Mcp);
        // A function namespace is not an MCP server.
        assert_eq!(by_name("tools.frobnicate"), C::Other);
        // Cursor and Grok also spell MCP calls `<server>__<tool>`.
        assert_eq!(
            canonical_tool(AgentType::Cursor, "srv__custom_tool", None),
            C::Mcp
        );
        assert_eq!(
            canonical_tool(AgentType::Grok, "codeg-mcp__delegate_to_agent", None),
            C::Codeg
        );
        assert_eq!(by_name("srv__custom_tool"), C::Other);
    }

    #[test]
    fn the_input_decides_what_the_name_leaves_open() {
        assert_eq!(by_input("custom", json!({"command": "ls"})), C::Shell);
        assert_eq!(
            by_input("custom", json!({"CommandLine": "pnpm build", "Cwd": "/x"})),
            C::Shell
        );
        assert_eq!(
            by_input("custom", json!({"command_line": "pnpm build"})),
            C::Shell
        );
        assert_eq!(
            by_input(
                "custom",
                json!({"file_path": "a.ts", "old_string": "a", "new_string": "b"})
            ),
            C::Edit
        );
        assert_eq!(
            by_input("custom", json!({"filePath": "a.ts", "oldString": "a"})),
            C::Edit
        );
        assert_eq!(
            by_input("custom", json!({"file_path": "a.ts", "content": "x"})),
            C::Write
        );
        assert_eq!(by_input("custom", json!({"file_path": "a.ts"})), C::Read);
        assert_eq!(by_input("custom", json!({"pattern": "TODO"})), C::Search);
        assert_eq!(
            by_input("custom", json!({"pattern": "TODO", "glob": "*.rs"})),
            C::Glob
        );
        assert_eq!(by_input("custom", json!({"url": "https://x"})), C::WebFetch);
        assert_eq!(by_input("custom", json!({"todos": []})), C::Todo);
        assert_eq!(
            by_input("custom", json!({"subagent_type": "Explore"})),
            C::Subagent
        );
        assert_eq!(by_input("custom", json!({"questions": []})), C::Question);
        // `query` alone is not a web search…
        assert_eq!(by_input("custom", json!({"query": "x"})), C::Other);
        // …unless the call says so.
        assert_eq!(
            by_input("custom", json!({"query": "x", "type": "webSearch"})),
            C::WebSearch
        );
        assert_eq!(
            by_input("Web search: rust", json!({"query": "rust"})),
            C::WebSearch
        );
        assert_eq!(
            by_input("Searching the web for: \"rust\"", json!({"query": "rust"})),
            C::WebSearch
        );
        // The generic task shape stops before the path rule.
        assert_eq!(
            by_input("custom", json!({"task_id": "1", "path": "a.ts"})),
            C::Other
        );
        // A patch anywhere in the input is an edit.
        assert_eq!(
            by_input(
                "custom",
                Value::String("*** Begin Patch\n*** End Patch".into())
            ),
            C::Edit
        );
        // A name that already decided keeps its family whatever the input.
        assert_eq!(by_input("Read", json!({"command": "ls"})), C::Read);
    }

    #[test]
    fn cursor_shapes() {
        assert_eq!(
            by_input("Task: Subagent task", json!({"_toolName": "task"})),
            C::Subagent
        );
        assert_eq!(
            by_input(
                "custom",
                json!({"_toolName": "readFile", "path": "a.ts"})
            ),
            C::Read
        );
        assert_eq!(
            by_input(
                "custom",
                json!({
                    "providerIdentifier": "codeg-mcp",
                    "toolName": "delegate_to_agent",
                    "args": {"agent_type": "codex", "task": "run build"}
                })
            ),
            C::Codeg
        );
        assert_eq!(
            by_input(
                "custom",
                json!({
                    "providerIdentifier": "srv",
                    "toolName": "custom_tool",
                    "args": {"command": "echo hi"}
                })
            ),
            C::Mcp
        );
    }

    #[test]
    fn codex_and_cline_mcp_envelopes() {
        let envelope = |server: &str, tool: &str| {
            json!({"server": server, "tool": tool, "arguments": {"q": 1}})
        };
        assert_eq!(by_input("srv: tool", envelope("srv", "tool")), C::Mcp);
        assert_eq!(by_input("mcp.srv.tool", envelope("srv", "tool")), C::Mcp);
        assert_eq!(
            by_input(
                "codeg-mcp: delegate_to_agent",
                envelope("codeg-mcp", "delegate_to_agent")
            ),
            C::Codeg
        );
        // Another tool taking those keys as its own arguments.
        assert_eq!(by_input("gateway", envelope("srv", "tool")), C::Other);
        // Not the exact envelope.
        assert_eq!(
            by_input(
                "srv: tool",
                json!({"server": "srv", "tool": "tool", "extra": 1})
            ),
            C::Other
        );

        assert_eq!(
            by_input(
                "use_mcp_tool",
                json!({"server_name": "github", "tool_name": "create_issue"})
            ),
            C::Mcp
        );
        assert_eq!(
            by_input(
                "use_mcp_tool",
                json!({"server_name": "codeg-mcp", "tool_name": "delegate_to_agent"})
            ),
            C::Codeg
        );
        assert_eq!(by_name("use_mcp_tool"), C::Other);
    }

    #[test]
    fn code_mode_scripts_and_collab_ops() {
        assert_eq!(by_input("execute", json!({"code": "return 1 + 1"})), C::Other);
        assert_eq!(
            by_input(
                "execute",
                json!({"code": "await tools['codeg-mcp'].delegate_to_agent({agent_type:'codex',task:'x'})"})
            ),
            C::Codeg
        );
        assert_eq!(by_input("execute", json!({"command": "ls"})), C::Shell);
        assert_eq!(by_name("execute"), C::Shell);
        // Not a script: `code` beside a command, or not a string.
        assert_eq!(
            by_input("execute", json!({"code": "x", "command": "ls"})),
            C::Shell
        );
        assert_eq!(by_input("execute", json!({"code": 42})), C::Shell);

        let collab = json!({
            "prompt": "run pnpm build",
            "senderThreadId": "t1",
            "receiverThreadIds": ["t2"],
            "agentsStates": [],
        });
        for name in ["spawn_agent", "wait_agent", "close_agent"] {
            assert_eq!(by_input(name, collab.clone()), C::Subagent, "{name:?}");
        }
    }

    #[test]
    fn the_web_search_marker_beats_a_generic_name() {
        assert_eq!(
            by_input("Search", json!({"type": "webSearch", "query": "Codeg"})),
            C::WebSearch
        );
        assert_eq!(
            by_input("Search", json!({"type": "web_search", "query": "Codeg"})),
            C::WebSearch
        );
        // Without the marker, or without a query, the name decides.
        assert_eq!(by_input("Search", json!({"query": "Codeg"})), C::Search);
        assert_eq!(by_input("Search", json!({"type": "webSearch"})), C::Search);
    }

    #[test]
    fn a_delegation_only_counts_in_the_scripts_code() {
        let script = |code: &str| by_input("execute", json!({ "code": code }));
        for code in [
            "// delegate_to_agent({task: 'x'})\nreturn 1",
            "# delegate_to_agent(task)\nprint(1)",
            "  # delegate_to_agent(task)",
            "/* delegate_to_agent( */ return 2",
            "const hint = \"call delegate_to_agent(...) later\"; return hint",
            "const s = 'it\\'s delegate_to_agent('; return s",
            "const t = `delegate_to_agent(${x})`; return t",
            "xdelegate_to_agent(1)",
            "return delegate_to_agent_count",
        ] {
            assert_eq!(script(code), C::Other, "{code:?}");
        }
        for code in [
            "delegate_to_agent ({agent_type: 'codex', task: 'x'})",
            "// first a note\nawait tools.codeg_mcp.delegate_to_agent({})",
            "const a = '#'; # not a comment here\nawait tools['codeg-mcp'].delegate_to_agent({})",
        ] {
            assert_eq!(script(code), C::Codeg, "{code:?}");
        }
    }

    #[test]
    fn acp_tool_kinds() {
        for (kind, expected) in [
            ("read", ToolKind::Read),
            ("edit", ToolKind::Edit),
            ("delete", ToolKind::Delete),
            ("move", ToolKind::Move),
            ("search", ToolKind::Search),
            ("execute", ToolKind::Execute),
            ("think", ToolKind::Think),
            ("fetch", ToolKind::Fetch),
            ("switch_mode", ToolKind::SwitchMode),
            ("other", ToolKind::Other),
            (" Read ", ToolKind::Read),
            ("bogus", ToolKind::Other),
        ] {
            assert_eq!(tool_kind(kind), Some(expected), "{kind:?}");
        }
        assert_eq!(tool_kind(""), None);
        assert_eq!(tool_kind("   "), None);
    }

    #[test]
    fn name_helpers_match_the_ts() {
        assert_eq!(canonicalize_tool_name(" Read  File (x).y "), "read_file__x__y");
        assert_eq!(canonicalize_tool_name("codeg-mcp/tool"), "codeg_mcp/tool");
        assert_eq!(snake_case("createPlan"), "create_plan");
        assert_eq!(snake_case("a1B2C"), "a1_b2_c");
        assert_eq!(snake_case("aBC"), "a_bc");
        assert_eq!(strip_quotes(": 'Bash'  "), "Bash");
        assert_eq!(normalize_tool_name("Searching for 'x'"), "Searching for 'x");
        assert_eq!(normalize_tool_name("Research 'x' in y"), "Research 'x' in y");
    }
}
