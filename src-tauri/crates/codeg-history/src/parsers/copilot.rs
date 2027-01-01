//! GitHub Copilot CLI session history.
//!
//! Every session, one started in a terminal or one of the `copilot --acp`
//! Codeg drives, is a directory `<COPILOT_HOME>/session-state/<id>/` (default
//! `~/.copilot/session-state/<id>/`) with, among others:
//!
//! * `events.jsonl`: the append-only log, one `{type, data, id, timestamp,
//!   parentId, agentId?}` per line. A record of a sub-agent carries that
//!   sub-agent's `agentId` and stands among the conversation's own.
//! * `workspace.yaml`: the folder, the branch and the name of the session.
//!
//! What is read of the log, as 1.0.129 writes it:
//!
//! | Record | Becomes |
//! |---|---|
//! | `user.message` | the prompt, or a steer by its `delivery`; with a `source`, neither |
//! | `assistant.message` | reasoning, text and tool calls of one model call |
//! | `session.usage_record` | what a model call spent, mostly that of the message right behind it |
//! | `tool.execution_complete` | the result of a call |
//! | `subagent.*` | how a sub-agent's run went |
//! | `system.notification` | behind a finished reply: background work ended, the agent goes on |
//! | `session.error` | the failure a turn ended with |
//! | `abort` | the user stopped the turn |
//!
//! Every other record, and a line that doesn't parse (the last one can be
//! half-written), is passed over.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use codeg_protocol::agent::{
    Failure, FailureClass, Item, ItemBody, StopReason, UserMessageSource,
};
use serde_json::Value;

use crate::history_events::{events_from_messages, AgentEvent, BlockCtx, ConvertHooks, TurnCtx};
use crate::item_ids::copilot::CopilotIds;
use crate::models::{
    AgentExecutionStats, AgentTimelineEntry, AgentToolCall, AgentType, ContentBlock,
    ConversationDetail, ConversationSummary, MessageRole, TurnUsage, UnifiedMessage,
};
use crate::parsers::claude::{
    background_task_marker, group_into_turns, BACKGROUND_RESULT_MAX_CHARS,
};
use crate::parsers::jsonl_file::JsonlFile;
use crate::parsers::{
    add_usage_to_turn_current_at, backfill_turn_durations, compute_session_stats,
    file_lines_contain, folder_name_from_path, infer_context_window_max_tokens,
    is_safe_subagent_id, latest_turn_prompt_usage_tokens, merge_context_window_stats,
    relocate_orphaned_tool_results, title_from_user_text, truncate_str, turn_error_message,
    AgentEnv, AgentParser, ParseError,
};

const EVENTS_FILE: &str = "events.jsonl";
const WORKSPACE_FILE: &str = "workspace.yaml";

/// `COPILOT_HOME` if set (and non-empty), else `~/.copilot`. The variable
/// names the directory itself.
pub fn resolve_copilot_home_dir() -> PathBuf {
    resolve_copilot_home_dir_for_env(&AgentEnv::inherited())
}

/// The `.copilot` directory of the Copilot launched with `env`.
pub fn resolve_copilot_home_dir_for_env(env: &AgentEnv) -> PathBuf {
    resolve_copilot_home_dir_from(env.var_os("COPILOT_HOME"), dirs::home_dir())
}

fn resolve_copilot_home_dir_from(copilot_home: Option<OsString>, home: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = copilot_home.filter(|value| !value.is_empty()) {
        return PathBuf::from(dir);
    }
    home.unwrap_or_default().join(".copilot")
}

/// `<COPILOT_HOME>/session-state`: a directory per session.
pub fn resolve_copilot_sessions_root() -> PathBuf {
    resolve_copilot_home_dir().join("session-state")
}

pub struct CopilotParser {
    sessions_dir: PathBuf,
}

impl CopilotParser {
    pub fn new() -> Self {
        Self::for_env(&AgentEnv::inherited())
    }

    /// The history of the Copilot launched with `env`.
    pub fn for_env(env: &AgentEnv) -> Self {
        Self {
            sessions_dir: resolve_copilot_home_dir_for_env(env).join("session-state"),
        }
    }

    /// Construct a parser pointed at an explicit `session-state` directory
    /// (test fixtures).
    #[cfg(any(test, feature = "test-utils"))]
    pub fn with_base_dir(sessions_dir: PathBuf) -> Self {
        Self { sessions_dir }
    }

    /// The directory of a conversation, or `ConversationNotFound` for an id
    /// that names no session (or would leave the sessions directory).
    fn session_dir(&self, conversation_id: &str) -> Result<PathBuf, ParseError> {
        if is_safe_subagent_id(conversation_id) {
            let dir = self.sessions_dir.join(conversation_id);
            if dir.join(EVENTS_FILE).is_file() {
                return Ok(dir);
            }
        }
        Err(ParseError::ConversationNotFound(
            conversation_id.to_string(),
        ))
    }
}

impl Default for CopilotParser {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tool calls, as the log and the wire both tell them
// ---------------------------------------------------------------------------

/// The input of a sub-agent's launch (the `task` tool) with the sub-agent's
/// kind under the key the Agent card reads. `None`: the input of another call.
pub fn subagent_input(input: &Value) -> Option<Value> {
    let args = input.as_object()?;
    let kind = args.get("agent_type")?.as_str()?.trim();
    if kind.is_empty() || !args.get("prompt").is_some_and(Value::is_string) {
        return None;
    }
    let mut out = args.clone();
    let kind = out.remove("agent_type")?;
    out.insert("subagent_type".to_string(), kind);
    Some(Value::Object(out))
}

/// The input of a look at a background command's output (the `read_bash`
/// tool, on Windows `read_powershell`) with the command's id under the key the
/// card reads.
pub fn shell_read_input(input: &Value) -> Option<Value> {
    let mut out = input.as_object()?.clone();
    let shell = out.remove("shellId")?;
    out.insert("bash_id".to_string(), shell);
    Some(Value::Object(out))
}

/// The name [`shell_read_input`]'s calls go by.
pub const SHELL_READ_TOOL: &str = "BashOutput";

/// The shell a command was left running in, by the result it got: started in
/// the background, or moved there for a message of the user's. The agent hears
/// of its end, which it doesn't of a detached one's.
pub fn background_shell(result: &str) -> Option<&str> {
    let started = result
        .strip_prefix("<command started in background with shellId: ")
        .and_then(|rest| rest.split_once('>'));
    let moved = || {
        result
            .strip_prefix("<command with shellId: ")
            .and_then(|rest| rest.split_once(" moved to background "))
    };
    let (shell, _) = started.or_else(moved)?;
    Some(shell)
}

/// The sub-agent a launch left running in the background, by the result it got.
pub fn background_agent(result: &str) -> Option<&str> {
    let rest = result.strip_prefix("Agent started in background with agent_id: ")?;
    let (agent, _) = rest.split_once(". ")?;
    Some(agent)
}

/// The shell that ended and its exit code: the last line of a command's
/// output, `<shellId: 0 completed with exit code 0>`.
pub fn shell_exit(result: &str) -> Option<(&str, i64)> {
    let line = result.trim_end().lines().next_back()?;
    let (shell, code) = line
        .strip_prefix("<shellId: ")?
        .strip_suffix('>')?
        .split_once(" completed with exit code ")?;
    Some((shell, code.parse().ok()?))
}

/// What a background sub-agent's launch shows once the sub-agent is through:
/// its last words, no longer than any other agent's.
pub fn background_result(said: &str) -> String {
    truncate_str(said, BACKGROUND_RESULT_MAX_CHARS)
}

/// Whether Copilot's word on a failed model call is that a model provider of the
/// user's own didn't take its key.
pub fn is_refused_key(error: &str) -> bool {
    error.starts_with("Authentication failed with provider at ")
}

// ---------------------------------------------------------------------------
// The session
// ---------------------------------------------------------------------------

fn non_empty_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn parse_rfc3339(raw: &str) -> Option<DateTime<Utc>> {
    let time = DateTime::parse_from_rfc3339(raw).ok()?;
    Some(time.with_timezone(&Utc))
}

/// What `workspace.yaml` says.
#[derive(Debug, Default)]
struct Workspace {
    cwd: Option<String>,
    branch: Option<String>,
    name: Option<String>,
    created_at: Option<DateTime<Utc>>,
}

impl Workspace {
    fn parse(bytes: &[u8]) -> Self {
        let Ok(root) = serde_yaml::from_slice::<serde_yaml::Value>(bytes) else {
            return Self::default();
        };
        let text = |key: &str| {
            root.get(key)
                .and_then(serde_yaml::Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
        };
        Self {
            cwd: text("cwd"),
            branch: text("branch"),
            name: text("name"),
            created_at: text("created_at").as_deref().and_then(parse_rfc3339),
        }
    }
}

/// One sub-agent: what it said and did, and how its run went.
#[derive(Debug, Default)]
struct Subagent {
    messages: Vec<UnifiedMessage>,
    agent_type: Option<String>,
    /// Its id, when its launch left it running in the background.
    background: Option<String>,
    /// `completed` or `failed`, once it is through.
    status: Option<&'static str>,
    duration_ms: Option<u64>,
    tokens: Option<u64>,
    tool_calls: Option<u32>,
    /// Its last words, unless it went on with a tool call after them.
    answer: Option<String>,
}

impl Subagent {
    /// What its launch in the background shows for a result.
    fn background_marker(&self) -> Option<String> {
        let agent = self.background.as_deref()?;
        let result = self.answer.as_deref().filter(|_| self.status.is_some());
        Some(background_task_marker(
            agent,
            self.status,
            None,
            result.map(background_result).as_deref(),
            false,
        ))
    }

    fn stats(&self) -> AgentExecutionStats {
        let mut calls: Vec<AgentToolCall> = Vec::new();
        let mut timeline = Vec::new();
        let mut places: HashMap<&str, usize> = HashMap::new();
        let entry = |kind: &str, text: Option<&str>, child_index| AgentTimelineEntry {
            entry_type: kind.to_string(),
            text: text.map(str::to_string),
            child_index,
        };
        for block in self.messages.iter().flat_map(|message| &message.content) {
            match block {
                ContentBlock::Text { text } => timeline.push(entry("text", Some(text), None)),
                ContentBlock::Thinking { text } => {
                    timeline.push(entry("thinking", Some(text), None))
                }
                ContentBlock::ToolUse {
                    tool_use_id,
                    tool_name,
                    input_preview,
                    ..
                } => {
                    if let Some(id) = tool_use_id {
                        places.insert(id, calls.len());
                    }
                    timeline.push(entry("tool_call", None, Some(calls.len())));
                    calls.push(AgentToolCall {
                        tool_name: tool_name.clone(),
                        input_preview: input_preview.clone(),
                        output_preview: None,
                        is_error: false,
                    });
                }
                ContentBlock::ToolResult {
                    tool_use_id: Some(id),
                    output_preview,
                    is_error,
                    ..
                } => {
                    if let Some(place) = places.get(id.as_str()) {
                        calls[*place].output_preview.clone_from(output_preview);
                        calls[*place].is_error = *is_error;
                    }
                }
                _ => {}
            }
        }
        AgentExecutionStats {
            agent_type: self.agent_type.clone(),
            status: self.status.map(str::to_string),
            total_duration_ms: self.duration_ms,
            total_tokens: self.tokens,
            total_tool_use_count: self.tool_calls,
            tool_calls: calls,
            timeline,
            ..AgentExecutionStats::default()
        }
    }
}

/// What the log holds.
#[derive(Debug, Default)]
struct Transcript {
    /// The conversation's own messages, with an empty user message
    /// ([`WOKEN_PREFIX`]) opening each turn the agent started by itself.
    messages: Vec<UnifiedMessage>,
    /// The sub-agents, by the call that launched each.
    subagents: HashMap<String, Subagent>,
    /// The messages of sub-agents that went on after the turn of their launch.
    /// No card shows them live, so none does here.
    behind: HashSet<String>,
    /// The user messages the agent was handed in a running turn.
    steers: HashSet<String>,
    /// What opened the turns the user stopped.
    cancelled: HashSet<String>,
    /// What went on none of `messages`, and when: a sub-agent's model calls,
    /// and those that gave nothing to show.
    spent_unseen: Vec<(DateTime<Utc>, TurnUsage)>,
    first_prompt_text: Option<String>,
    started_at: Option<DateTime<Utc>>,
    cwd: Option<String>,
    branch: Option<String>,
    model: Option<String>,
    context_window: Option<u64>,
}

/// The id of the message that opens a turn of the agent's own starts with
/// this; the message it opens with follows.
const WOKEN_PREFIX: &str = "woken-";

fn is_woken_marker(message: &UnifiedMessage) -> bool {
    message.content.is_empty() && message.id.starts_with(WOKEN_PREFIX)
}

fn message(
    id: String,
    role: MessageRole,
    content: Vec<ContentBlock>,
    timestamp: DateTime<Utc>,
) -> UnifiedMessage {
    UnifiedMessage {
        id,
        role,
        content,
        timestamp,
        usage: None,
        duration_ms: None,
        model: None,
        completed_at: None,
        agent_message_id: None,
    }
}

/// Reads the log record by record.
#[derive(Debug, Default)]
struct Reader {
    transcript: Transcript,
    /// The call that launched each sub-agent, by the sub-agent's id.
    launches: HashMap<String, String>,
    /// What the conversation's own model call spent whose message is still to
    /// come, and when.
    spent: Option<(DateTime<Utc>, TurnUsage)>,
    /// The message that opened the turn being read.
    opener: Option<String>,
    /// The agent has given its answer. A prompt opens the next turn, or, with
    /// `woken`, the agent does.
    answered: bool,
    /// Background work ended after the answer.
    woken: bool,
    /// The user stopped the agent, and has said nothing since.
    stopped: bool,
    /// The conversation's own calls without a result.
    open_calls: HashSet<String>,
    /// The calls of the turn being read, with those in the cards of its
    /// sub-agents.
    turn_calls: HashSet<String>,
}

impl Reader {
    fn read(log: &mut JsonlFile) -> std::io::Result<Transcript> {
        let mut reader = Self::default();
        for line in log.lines()? {
            if let Ok(record) = serde_json::from_str::<Value>(&line?.text) {
                reader.record(&record);
            }
        }
        let mut transcript = reader.transcript;
        transcript.spent_unseen.extend(reader.spent);
        transcript.settle_background();
        Ok(transcript)
    }

    /// `None`: a record there is nothing to take from.
    fn record(&mut self, record: &Value) -> Option<()> {
        let kind = record.get("type")?.as_str()?;
        let data = record.get("data")?;
        let at = parse_rfc3339(record.get("timestamp")?.as_str()?)?;
        let record_id = || non_empty_str(record.get("id"));
        let thread = match non_empty_str(record.get("agentId")) {
            None => None,
            Some(agent) => {
                let launch = match kind {
                    "subagent.started" => non_empty_str(data.get("toolCallId")),
                    "assistant.turn_start" => non_empty_str(data.get("parentToolCallId")),
                    _ => None,
                };
                if let Some(launch) = launch {
                    self.launches.insert(agent.clone(), launch);
                }
                Some(self.launches.get(&agent)?.clone())
            }
        };
        match (kind, thread) {
            ("session.start" | "session.resume", None) => {
                let context = data.get("context");
                let field = |key: &str| non_empty_str(context.and_then(|it| it.get(key)));
                let transcript = &mut self.transcript;
                transcript.started_at.get_or_insert(at);
                transcript.cwd = transcript.cwd.take().or_else(|| field("cwd"));
                transcript.branch = transcript.branch.take().or_else(|| field("branch"));
            }
            ("session.model_change", None) => {
                self.transcript.model = Some(non_empty_str(data.get("newModel"))?);
            }
            ("user.message", None) => {
                let id = non_empty_str(data.get("messageId")).or_else(record_id)?;
                self.user_message(id, data, at);
            }
            ("session.usage_record", thread) => {
                let usage = data.get("usage")?;
                if thread.is_none() {
                    let window = usage.get("maxPromptTokens").and_then(Value::as_u64);
                    let window = window.filter(|window| *window > 0);
                    self.transcript.context_window = window.or(self.transcript.context_window);
                }
                let spent = (at, turn_usage(usage)?);
                let unseen = match thread {
                    Some(_) => Some(spent),
                    None => self.spent.replace(spent),
                };
                self.transcript.spent_unseen.extend(unseen);
            }
            ("assistant.message", thread) => {
                let id = non_empty_str(data.get("messageId")).or_else(record_id)?;
                self.assistant_message(id, data, at, thread);
            }
            ("tool.execution_complete", thread) => {
                self.tool_result(data, at, thread)?;
            }
            ("subagent.started", Some(launch)) => {
                let kind = non_empty_str(data.get("agentType"));
                self.transcript.subagent(launch).agent_type =
                    kind.or_else(|| non_empty_str(data.get("agentName")));
            }
            ("subagent.completed" | "subagent.failed", Some(launch)) => {
                let count = |key: &str| data.get(key).and_then(Value::as_u64);
                let subagent = self.transcript.subagent(launch);
                subagent.status = Some(match kind {
                    "subagent.completed" => "completed",
                    _ => "failed",
                });
                subagent.duration_ms = count("durationMs");
                subagent.tokens = count("totalTokens");
                subagent.tool_calls =
                    count("totalToolCalls").and_then(|calls| u32::try_from(calls).ok());
                if let Some(error) = non_empty_str(data.get("error")) {
                    subagent.answer = Some(error);
                }
            }
            ("system.notification", None) => self.woken |= self.answered,
            ("session.error", None) => {
                let error = non_empty_str(data.get("message"))?;
                let failed = turn_error_message(record_id()?, &error, at)?;
                self.transcript.messages.push(failed);
                self.answered = true;
            }
            ("abort", None) => {
                self.stopped = true;
                // With only background work left there is no turn to stop.
                if !std::mem::replace(&mut self.answered, true) {
                    self.transcript.cancel_calls(&self.open_calls);
                    self.transcript.cancelled.insert(self.opener.clone()?);
                }
            }
            _ => {}
        }
        Some(())
    }

    fn user_message(&mut self, id: String, data: &Value, at: DateTime<Utc>) {
        if non_empty_str(data.get("source")).is_some() {
            return;
        }
        let mut content = Vec::new();
        if let Some(text) = data.get("content").and_then(Value::as_str) {
            if !text.trim().is_empty() {
                self.transcript
                    .first_prompt_text
                    .get_or_insert_with(|| text.to_string());
                content.push(ContentBlock::Text {
                    text: text.to_string(),
                });
            }
        }
        let attachments = data.get("attachments").and_then(Value::as_array);
        content.extend(attachments.into_iter().flatten().filter_map(pasted_image));
        if content.is_empty() {
            return;
        }
        // A steer that comes while the agent gives its answer is read behind
        // it, `queued` like a prompt that stopped the agent.
        let steers = match data.get("delivery").and_then(Value::as_str) {
            Some("steering") => true,
            Some("queued") => !self.stopped,
            _ => false,
        };
        if steers && self.opener.is_some() {
            self.transcript.steers.insert(id.clone());
        } else {
            self.opener = Some(id.clone());
            self.woken = false;
            self.open_calls.clear();
            self.turn_calls.clear();
        }
        self.answered = false;
        self.stopped = false;
        self.transcript
            .messages
            .push(message(id, MessageRole::User, content, at));
    }

    fn assistant_message(
        &mut self,
        id: String,
        data: &Value,
        at: DateTime<Utc>,
        thread: Option<String>,
    ) {
        let text = |key: &str| {
            let text = data.get(key).and_then(Value::as_str)?;
            (!text.trim().is_empty()).then(|| text.to_string())
        };
        let reply = text("content");
        let calls: Vec<ContentBlock> = data
            .get("toolRequests")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(tool_call)
            .collect();
        let calls_tools = !calls.is_empty();
        let call_ids = || {
            calls.iter().filter_map(|call| match call {
                ContentBlock::ToolUse { tool_use_id, .. } => tool_use_id.clone(),
                _ => None,
            })
        };
        match &thread {
            None => {
                if std::mem::take(&mut self.woken) {
                    let marker = format!("{WOKEN_PREFIX}{id}");
                    self.opener = Some(marker.clone());
                    self.open_calls.clear();
                    self.turn_calls.clear();
                    self.transcript
                        .messages
                        .push(message(marker, MessageRole::User, Vec::new(), at));
                }
                self.answered = !calls_tools;
                self.open_calls.extend(call_ids());
                self.turn_calls.extend(call_ids());
            }
            Some(launch) => {
                if !self.answered && self.turn_calls.contains(launch) {
                    self.turn_calls.extend(call_ids());
                } else {
                    self.transcript.behind.insert(id.clone());
                }
                let subagent = self.transcript.subagent(launch.clone());
                if calls_tools {
                    subagent.answer = None;
                } else if reply.is_some() {
                    subagent.answer.clone_from(&reply);
                }
            }
        }
        let thinking = text("reasoningText").map(|text| ContentBlock::Thinking { text });
        let reply = reply.map(|text| ContentBlock::Text { text });
        let content: Vec<ContentBlock> = thinking.into_iter().chain(reply).chain(calls).collect();
        if content.is_empty() {
            return;
        }
        let spent = match &thread {
            None => self.spent.take(),
            Some(_) => None,
        };
        let said = UnifiedMessage {
            usage: spent.map(|(_, usage)| usage),
            model: non_empty_str(data.get("model")),
            completed_at: Some(at),
            ..message(id, MessageRole::Assistant, content, at)
        };
        self.transcript.thread(thread).push(said);
    }

    fn tool_result(
        &mut self,
        data: &Value,
        at: DateTime<Utc>,
        thread: Option<String>,
    ) -> Option<()> {
        let call = non_empty_str(data.get("toolCallId"))?;
        let output = ["/result/content", "/error/message"]
            .into_iter()
            .find_map(|part| data.pointer(part)?.as_str())
            .map(str::to_string);
        let said = output.as_deref().unwrap_or_default();
        if thread.is_none() {
            self.open_calls.remove(&call);
            if let Some(agent) = background_agent(said) {
                self.transcript.subagent(call.clone()).background = Some(agent.to_string());
            }
        }
        let exit_code = shell_exit(said).map(|(_, code)| code);
        let result = ContentBlock::ToolResult {
            tool_use_id: Some(call.clone()),
            output_preview: output,
            is_error: data.get("success").and_then(Value::as_bool) == Some(false),
            agent_stats: None,
            images: Vec::new(),
            exit_code,
        };
        let result = UnifiedMessage {
            completed_at: Some(at),
            ..message(format!("result-{call}"), MessageRole::User, vec![result], at)
        };
        self.transcript.thread(thread).push(result);
        Some(())
    }
}

/// One entry of `assistant.message`'s `toolRequests`.
fn tool_call(request: &Value) -> Option<ContentBlock> {
    let name = non_empty_str(request.get("name"))?;
    let input = request.get("arguments");
    let canonical = match name.as_str() {
        "task" => input.and_then(subagent_input).map(|input| ("Agent", input)),
        "read_bash" | "read_powershell" => input
            .and_then(shell_read_input)
            .map(|input| (SHELL_READ_TOOL, input)),
        _ => None,
    };
    let preview = |input: &Value| match input {
        Value::String(text) => text.clone(),
        input => serde_json::to_string_pretty(input).unwrap_or_else(|_| input.to_string()),
    };
    let input_preview = match &canonical {
        Some((_, input)) => Some(preview(input)),
        None => input.filter(|input| !input.is_null()).map(preview),
    };
    Some(ContentBlock::ToolUse {
        tool_use_id: non_empty_str(request.get("toolCallId")),
        tool_name: canonical.map_or(name, |(name, _)| name.to_string()),
        input_preview,
        status: None,
        meta: None,
    })
}

/// An image pasted into a prompt: `{type: "blob", mimeType, data}`.
fn pasted_image(attachment: &Value) -> Option<ContentBlock> {
    let mime_type = non_empty_str(attachment.get("mimeType"))?;
    if !mime_type.starts_with("image/") {
        return None;
    }
    Some(ContentBlock::Image {
        data: non_empty_str(attachment.get("data"))?,
        mime_type,
        uri: None,
    })
}

/// Copilot counts the cached input into `inputTokens`.
fn turn_usage(usage: &Value) -> Option<TurnUsage> {
    let count = |key: &str| usage.get(key).and_then(Value::as_u64);
    let input = count("inputTokens")?;
    let read = count("cacheReadTokens").unwrap_or(0);
    let written = count("cacheWriteTokens").unwrap_or(0);
    let cached = read.saturating_add(written);
    Some(TurnUsage {
        input_tokens: input.checked_sub(cached).unwrap_or(input),
        output_tokens: count("outputTokens").unwrap_or(0),
        cache_creation_input_tokens: written,
        cache_read_input_tokens: read,
    })
}

impl Transcript {
    fn subagent(&mut self, launch: String) -> &mut Subagent {
        self.subagents.entry(launch).or_default()
    }

    /// Where the messages of a sub-agent go, or of the conversation (`None`).
    fn thread(&mut self, launch: Option<String>) -> &mut Vec<UnifiedMessage> {
        match launch {
            Some(launch) => &mut self.subagent(launch).messages,
            None => &mut self.messages,
        }
    }

    /// The calls a stopped turn never got a result for.
    fn cancel_calls(&mut self, open: &HashSet<String>) {
        let blocks = self.messages.iter_mut().flat_map(|it| &mut it.content);
        for block in blocks {
            if let ContentBlock::ToolUse {
                tool_use_id: Some(id),
                status,
                ..
            } = block
            {
                if open.contains(id.as_str()) {
                    *status = Some("cancelled".to_string());
                }
            }
        }
    }

    /// Put how a background sub-agent's run went in place of the note its
    /// launch returned.
    fn settle_background(&mut self) {
        for block in self.messages.iter_mut().flat_map(|it| &mut it.content) {
            let ContentBlock::ToolResult {
                tool_use_id: Some(id),
                output_preview,
                ..
            } = block
            else {
                continue;
            };
            let marker = self
                .subagents
                .get(id.as_str())
                .and_then(Subagent::background_marker);
            if marker.is_some() {
                *output_preview = marker;
            }
        }
    }

    /// Give each launch's result what its sub-agent did.
    fn attach_subagents(&mut self) {
        for block in self.messages.iter_mut().flat_map(|it| &mut it.content) {
            if let ContentBlock::ToolResult {
                tool_use_id: Some(id),
                agent_stats,
                ..
            } = block
            {
                *agent_stats = self.subagents.get(id.as_str()).map(Subagent::stats);
            }
        }
    }

    /// The messages with what each sub-agent's card shows behind the one that
    /// launched it, and the launch each of those belongs to, by its id.
    fn nested(&mut self) -> (Vec<UnifiedMessage>, HashMap<String, String>) {
        fn nest(
            messages: Vec<UnifiedMessage>,
            launch: Option<&str>,
            subagents: &mut HashMap<String, Subagent>,
            out: &mut Vec<UnifiedMessage>,
            launches: &mut HashMap<String, String>,
        ) {
            for message in messages {
                let calls: Vec<String> = message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::ToolUse { tool_use_id, .. } => tool_use_id.clone(),
                        _ => None,
                    })
                    .collect();
                if let Some(launch) = launch {
                    launches.insert(message.id.clone(), launch.to_string());
                }
                out.push(message);
                for call in calls {
                    if let Some(subagent) = subagents.remove(&call) {
                        nest(subagent.messages, Some(&call), subagents, out, launches);
                    }
                }
            }
        }
        for subagent in self.subagents.values_mut() {
            subagent.messages.retain(|it| !self.behind.contains(&it.id));
        }
        let mut out = Vec::new();
        let mut launches = HashMap::new();
        let messages = std::mem::take(&mut self.messages);
        nest(messages, None, &mut self.subagents, &mut out, &mut launches);
        (out, launches)
    }

    /// Prompts, answers and failures: the results fold into the answer that
    /// asked for them.
    fn message_count(&self) -> u32 {
        let shown = self.messages.iter().filter(|message| {
            !message
                .content
                .iter()
                .all(|block| matches!(block, ContentBlock::ToolResult { .. }))
        });
        shown.count() as u32
    }
}

/// Everything both the summary and the detail need, read once so the two can
/// never disagree.
struct Session {
    workspace: Workspace,
    transcript: Transcript,
}

impl Session {
    /// The session in `dir`, and how many bytes of its log were read.
    fn read(dir: &Path) -> std::io::Result<(Self, u64)> {
        let mut log = JsonlFile::open(&dir.join(EVENTS_FILE))?;
        let workspace = fs::read(dir.join(WORKSPACE_FILE)).ok();
        let session = Self {
            workspace: workspace.as_deref().map(Workspace::parse).unwrap_or_default(),
            transcript: Reader::read(&mut log)?,
        };
        Ok((session, log.size()))
    }

    fn summary(&self, id: String) -> ConversationSummary {
        let Self {
            workspace,
            transcript,
        } = self;
        let cwd = workspace.cwd.clone().or_else(|| transcript.cwd.clone());
        let name = workspace.name.as_ref();
        let mut models = transcript.messages.iter().rev().map(|it| &it.model);
        let first = transcript.messages.first().map(|it| it.timestamp);
        let started_at = first.or(workspace.created_at).or(transcript.started_at);
        ConversationSummary {
            id,
            agent_type: AgentType::Copilot,
            folder_name: cwd.as_deref().map(folder_name_from_path),
            folder_path: cwd,
            title: name
                .or(transcript.first_prompt_text.as_ref())
                .map(|text| title_from_user_text(text)),
            started_at: started_at.unwrap_or_else(Utc::now),
            ended_at: transcript.messages.iter().map(|it| it.timestamp).max(),
            message_count: transcript.message_count(),
            model: transcript
                .model
                .clone()
                .or_else(|| models.find_map(Clone::clone)),
            git_branch: workspace.branch.clone().or_else(|| transcript.branch.clone()),
            parent_id: None,
            parent_tool_use_id: None,
            delegation_call_id: None,
        }
    }
}

/// The summary of the session in `dir`; `None` while nobody has said anything
/// in it.
fn parse_summary(dir: &Path) -> Option<ConversationSummary> {
    let id = dir.file_name()?.to_string_lossy().into_owned();
    let (session, _) = Session::read(dir).ok()?;
    let spoken = !session.transcript.messages.is_empty();
    spoken.then(|| session.summary(id))
}

impl AgentParser for CopilotParser {
    fn own_record_contains(&self, conversation_id: &str, needle: &str) -> Option<bool> {
        let dir = self.session_dir(conversation_id).ok()?;
        file_lines_contain(&dir.join(EVENTS_FILE), needle)
    }

    fn list_conversations(&self) -> Result<Vec<ConversationSummary>, ParseError> {
        let mut conversations = Vec::new();
        let Ok(entries) = fs::read_dir(&self.sessions_dir) else {
            return Ok(conversations);
        };
        for dir in entries.filter_map(|entry| entry.ok()).map(|it| it.path()) {
            let events = dir.join(EVENTS_FILE);
            if !events.is_file() {
                continue;
            }
            let workspace = dir.join(WORKSPACE_FILE);
            if let Ok(Some(summary)) = super::summary_cache::get_or_parse_with_companions(
                AgentType::Copilot,
                &events,
                &[workspace.as_path()],
                || Ok(parse_summary(&dir)),
            ) {
                conversations.push(summary);
            }
        }
        conversations.sort_by_key(|c| std::cmp::Reverse(c.started_at));
        Ok(conversations)
    }

    fn get_conversation(&self, conversation_id: &str) -> Result<ConversationDetail, ParseError> {
        let dir = self.session_dir(conversation_id)?;
        // The watermark is exactly the byte length this parse consumed.
        let (mut session, transcript_watermark) = Session::read(&dir)?;
        let summary = session.summary(conversation_id.to_string());
        session.transcript.attach_subagents();
        let transcript = session.transcript;

        // The wait for background work is nobody's time.
        let (woken, messages): (Vec<_>, Vec<_>) =
            transcript.messages.into_iter().partition(is_woken_marker);
        let woken: Vec<DateTime<Utc>> = woken.iter().map(|marker| marker.timestamp).collect();
        let mut turns = group_into_turns(messages);
        relocate_orphaned_tool_results(&mut turns);
        backfill_turn_durations(&mut turns, &woken);

        let used_tokens = latest_turn_prompt_usage_tokens(&turns);
        for (at, spent) in &transcript.spent_unseen {
            add_usage_to_turn_current_at(&mut turns, Some(*at), spent);
        }
        let max_tokens = transcript
            .context_window
            .or_else(|| infer_context_window_max_tokens(summary.model.as_deref()));
        let session_stats =
            merge_context_window_stats(compute_session_stats(&turns), used_tokens, max_tokens);

        Ok(ConversationDetail {
            summary,
            turns,
            session_stats,
            transcript_watermark: Some(transcript_watermark),
        })
    }

    /// The messages `get_conversation` groups into turns, as items. A
    /// sub-agent's own nest under its launch, as they do live: up to the end
    /// of the launch's turn.
    fn read_events(
        &self,
        conversation_id: &str,
        segment: &str,
    ) -> Result<Vec<AgentEvent>, ParseError> {
        let (mut session, _) = Session::read(&self.session_dir(conversation_id)?)?;
        let (messages, launches) = session.transcript.nested();
        Ok(events_from_messages(
            AgentType::Copilot,
            segment,
            conversation_id,
            &messages,
            &CopilotIds,
            &CopilotHooks {
                transcript: &session.transcript,
                launches,
            },
        ))
    }
}

struct CopilotHooks<'a> {
    transcript: &'a Transcript,
    /// The launch a sub-agent's message belongs to, by the message's id.
    launches: HashMap<String, String>,
}

impl ConvertHooks for CopilotHooks<'_> {
    fn refine(&self, cx: &BlockCtx<'_>, mut item: Item) -> Option<Item> {
        // What is derived from a call is under that call already.
        if item.parent_id.is_none() {
            item.parent_id = self
                .launches
                .get(&cx.message.id)
                .map(|launch| CopilotIds::call(cx.segment, cx.session, launch));
        }
        if let ItemBody::UserMessage { source, .. } = &mut item.body {
            if self.transcript.steers.contains(&cx.message.id) {
                *source = UserMessageSource::Steer;
            }
        }
        Some(item)
    }

    /// Stopped by the user, or failed when a failure is the last thing the
    /// turn has: after one the agent recovered from comes more.
    fn turn_end(
        &self,
        cx: &TurnCtx<'_>,
        messages: &[UnifiedMessage],
    ) -> Option<(StopReason, Option<Failure>)> {
        if cx
            .opener
            .is_some_and(|opener| self.transcript.cancelled.contains(&opener.id))
        {
            return Some((StopReason::Cancelled, None));
        }
        match messages.last()?.content.last()? {
            ContentBlock::TurnError { message } => {
                let class = if is_refused_key(message) {
                    FailureClass::Auth
                } else {
                    FailureClass::Other
                };
                Some((StopReason::Error, Some(Failure::new(class, message.clone()))))
            }
            _ => None,
        }
    }

    fn agent_turn(&self, message: &UnifiedMessage) -> bool {
        is_woken_marker(message)
    }

    fn joins_turn(&self, message: &UnifiedMessage) -> bool {
        self.transcript.steers.contains(&message.id)
    }
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::{ItemStatus, ToolCall, TurnOrigin};
    use serde_json::json;

    use super::*;

    const SEG: &str = "seg-1";
    const SID: &str = "11111111-2222-4333-8444-555555555555";

    /// The sessions of a case 1.0.129 was recorded in, and the id of its one.
    fn recording(case: &str) -> (CopilotParser, String) {
        let sessions = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../codeg-acp/tests/recordings/copilot/1.0.129")
            .join(case)
            .join("transcript");
        let session = fs::read_dir(&sessions).unwrap().next().unwrap().unwrap();
        let id = session.file_name().to_string_lossy().into_owned();
        (CopilotParser::with_base_dir(sessions), id)
    }

    /// One session whose log holds `lines`.
    fn written(lines: &[String]) -> (tempfile::TempDir, CopilotParser) {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join(SID)).unwrap();
        fs::write(home.path().join(SID).join(EVENTS_FILE), lines.join("\n")).unwrap();
        let parser = CopilotParser::with_base_dir(home.path().to_path_buf());
        (home, parser)
    }

    fn line(kind: &str, data: Value) -> String {
        let timestamp = "2026-12-28T05:03:52.099Z";
        json!({"type": kind, "data": data, "id": "r", "timestamp": timestamp}).to_string()
    }

    /// The same of the sub-agent `agent`.
    fn line_of(agent: &str, kind: &str, data: Value) -> String {
        let mut record: Value = serde_json::from_str(&line(kind, data)).unwrap();
        record["agentId"] = json!(agent);
        record.to_string()
    }

    fn items(events: &[AgentEvent]) -> Vec<&Item> {
        events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => Some(item),
                _ => None,
            })
            .collect()
    }

    /// How each turn of the conversation started and ended.
    fn turns(events: &[AgentEvent]) -> Vec<(TurnOrigin, StopReason)> {
        events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TurnCompleted {
                    origin,
                    stop_reason,
                    ..
                } => Some((*origin, *stop_reason)),
                _ => None,
            })
            .collect()
    }

    fn call<'a>(events: &'a [AgentEvent], id: &str) -> (&'a Item, &'a ToolCall) {
        let end = format!(":tool:{id}");
        items(events)
            .into_iter()
            .find_map(|item| match &item.body {
                ItemBody::ToolCall(call) if item.id.as_str().ends_with(&end) => {
                    Some((item, call.as_ref()))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("no call {id}"))
    }

    /// What each result in the conversation says.
    fn results(detail: &ConversationDetail) -> Vec<&ContentBlock> {
        detail
            .turns
            .iter()
            .flat_map(|turn| &turn.blocks)
            .filter(|block| matches!(block, ContentBlock::ToolResult { .. }))
            .collect()
    }

    #[test]
    fn the_home_directory_is_copilot_home_or_the_default() {
        let home = Some(PathBuf::from("/home/me"));
        let named = resolve_copilot_home_dir_from(Some("/elsewhere".into()), home.clone());
        assert_eq!(named, PathBuf::from("/elsewhere"));
        for unset in [None, Some(OsString::new())] {
            let dir = resolve_copilot_home_dir_from(unset, home.clone());
            assert_eq!(dir, Path::new("/home/me").join(".copilot"));
        }
    }

    #[test]
    fn a_session_is_listed_with_its_name_folder_branch_and_model() {
        let (parser, id) = recording("provider-chat");
        let listed = parser.list_conversations().unwrap();
        let [summary] = listed.as_slice() else {
            panic!("{listed:?}");
        };
        assert_eq!(summary.id, id);
        assert_eq!(summary.agent_type, AgentType::Copilot);
        assert_eq!(summary.title.as_deref(), Some("SAY hello"));
        let folder = summary.folder_path.as_deref();
        assert_eq!(folder, Some("/NDLIVE/ws/provider-chat"));
        assert_eq!(summary.folder_name.as_deref(), Some("provider-chat"));
        assert_eq!(summary.git_branch.as_deref(), Some("master"));
        assert_eq!(summary.model.as_deref(), Some("fake-1"));
        // Four prompts, four answers and a failure.
        assert_eq!(summary.message_count, 9);
        let detail = parser.get_conversation(&id).unwrap();
        assert_eq!(detail.summary.message_count, 9);
        let stats = detail.session_stats.unwrap();
        assert_eq!(stats.context_window_used_tokens, Some(10));
        assert_eq!(stats.context_window_max_tokens, Some(123_000));
    }

    #[test]
    fn a_failed_model_call_ends_its_turn_with_the_error() {
        let (parser, id) = recording("provider-chat");
        let events = parser.read_events(&id, SEG).unwrap();
        let ended: Vec<StopReason> = turns(&events).into_iter().map(|(_, stop)| stop).collect();
        assert_eq!(
            ended,
            [
                StopReason::EndTurn,
                StopReason::EndTurn,
                StopReason::Error,
                StopReason::EndTurn,
            ]
        );
        let failures: Vec<&Failure> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TurnCompleted { failure, .. } => failure.as_ref(),
                _ => None,
            })
            .collect();
        assert_eq!(failures.len(), 1);
        let said = &failures[0].message;
        assert!(said.starts_with("Authentication failed with"), "{said}");
        assert_eq!(failures[0].class, FailureClass::Auth);
    }

    #[test]
    fn a_command_has_its_output_and_exit_code() {
        let (parser, id) = recording("provider-chat");
        let events = parser.read_events(&id, SEG).unwrap();
        let (item, bash) = call(&events, "call_2");
        assert_eq!(item.status, ItemStatus::Completed);
        assert_eq!(bash.name, "bash");
        assert_eq!(bash.input.as_ref().unwrap()["command"], "echo hi");
        assert_eq!(bash.exit_code, Some(0));
        let output = bash.output.as_deref();
        assert_eq!(output, Some("hi\n<shellId: 0 completed with exit code 0>"));
    }

    #[test]
    fn a_stopped_turn_ends_cancelled_with_the_call_it_left() {
        let (parser, id) = recording("second-prompt");
        let events = parser.read_events(&id, SEG).unwrap();
        assert_eq!(
            turns(&events),
            [
                (TurnOrigin::Prompt, StopReason::Cancelled),
                (TurnOrigin::Prompt, StopReason::EndTurn),
            ]
        );
        assert_eq!(call(&events, "call_1").0.status, ItemStatus::Cancelled);
    }

    #[test]
    fn a_steer_stays_in_the_turn_it_joined() {
        let (parser, id) = recording("steering");
        let events = parser.read_events(&id, SEG).unwrap();
        let origins: Vec<TurnOrigin> = turns(&events).into_iter().map(|(it, _)| it).collect();
        assert_eq!(
            origins,
            [
                TurnOrigin::Prompt,
                TurnOrigin::Agent,
                TurnOrigin::Prompt,
                TurnOrigin::Prompt,
            ]
        );
        let steers: Vec<bool> = items(&events)
            .into_iter()
            .filter_map(|item| match &item.body {
                ItemBody::UserMessage { source, .. } => Some(*source == UserMessageSource::Steer),
                _ => None,
            })
            .collect();
        assert_eq!(steers, [false, true, false, true, true, false, true]);
    }

    /// Whoever stops the agent stops the turn, not the steer that joined it,
    /// and what is said next is a prompt.
    #[test]
    fn a_stop_after_a_steer_ends_the_turn_both_are_of() {
        let said = |id: &str, delivery: &str| {
            let data = json!({"messageId": id, "content": id, "delivery": delivery});
            line("user.message", data)
        };
        let answer = |id: &str| {
            let data = json!({"messageId": id, "content": id});
            line("assistant.message", data)
        };
        let (_home, parser) = written(&[
            said("u1", "idle"),
            said("u2", "steering"),
            line("abort", json!({"reason": "user_abort"})),
            said("u3", "queued"),
            answer("a3"),
            said("u4", "queued"),
            answer("a4"),
        ]);
        let events = parser.read_events(SID, SEG).unwrap();
        assert_eq!(
            turns(&events),
            [
                (TurnOrigin::Prompt, StopReason::Cancelled),
                (TurnOrigin::Prompt, StopReason::EndTurn),
            ]
        );
        let turn_of: Vec<Option<&str>> = items(&events)
            .into_iter()
            .map(|item| item.turn_id.as_ref().map(|turn| turn.as_str()))
            .collect();
        let expected = ["u1", "u1", "u3", "u3", "u3", "u3"];
        assert_eq!(turn_of, expected.map(Some));
    }

    #[test]
    fn background_work_that_ends_opens_a_turn_of_the_agents_own() {
        const PROMPT: (TurnOrigin, StopReason) = (TurnOrigin::Prompt, StopReason::EndTurn);
        const OWN: (TurnOrigin, StopReason) = (TurnOrigin::Agent, StopReason::EndTurn);
        for (case, expected) in [
            ("background-shell", vec![PROMPT, OWN]),
            ("background-cancel", vec![PROMPT, OWN]),
            ("background-prompt", vec![PROMPT, PROMPT, OWN]),
            // Nobody hears of the end of a detached command.
            ("background-detached", vec![PROMPT]),
        ] {
            let (parser, id) = recording(case);
            let events = parser.read_events(&id, SEG).unwrap();
            assert_eq!(turns(&events), expected, "{case}");
        }
        let (parser, id) = recording("background-shell");
        let events = parser.read_events(&id, SEG).unwrap();
        let look = items(&events)
            .into_iter()
            .find_map(|item| match &item.body {
                ItemBody::ToolCall(call) if call.name == SHELL_READ_TOOL => Some(call),
                _ => None,
            })
            .unwrap();
        assert_eq!(look.input.as_ref().unwrap()["bash_id"], "0");
        assert_eq!(look.exit_code, Some(0));
    }

    /// The lines of a prompt and the launch `c1` of the sub-agent `a1`, and
    /// those of the sub-agent: it runs a command and answers.
    fn with_a_sub_agent() -> ([String; 3], [String; 3]) {
        let calls = |id: &str, call: &str, name: &str, arguments: Value| {
            let request = json!({"toolCallId": call, "name": name, "arguments": arguments});
            json!({"messageId": id, "content": "", "toolRequests": [request]})
        };
        let look = json!({"agent_type": "explore", "prompt": "look"});
        let own = [
            line("user.message", json!({"messageId": "u1", "content": "go"})),
            line("assistant.message", calls("m1", "c1", "task", look)),
            line_of("a1", "subagent.started", json!({"toolCallId": "c1"})),
        ];
        let command = calls("s1", "c2", "bash", json!({"command": "ls"}));
        let ran = json!({"toolCallId": "c2", "success": true, "result": {"content": "found"}});
        let said = json!({"messageId": "s2", "content": "there"});
        let sub_agents = [
            line_of("a1", "assistant.message", command),
            line_of("a1", "tool.execution_complete", ran),
            line_of("a1", "assistant.message", said),
        ];
        (own, sub_agents)
    }

    /// The items in the card of the launch `c1`.
    fn in_its_card(events: &[AgentEvent]) -> Vec<&Item> {
        let (launch, _) = call(events, "c1");
        items(events)
            .into_iter()
            .filter(|item| item.parent_id.as_ref() == Some(&launch.id))
            .collect()
    }

    #[test]
    fn a_sub_agent_nests_under_its_launch() {
        let (lines, sub_agents) = with_a_sub_agent();
        let answer = line("assistant.message", json!({"messageId": "m2", "content": "done"}));
        let lines = [&lines[..], &sub_agents, &[answer]].concat();
        let (_home, parser) = written(&lines);
        let events = parser.read_events(SID, SEG).unwrap();
        let (launch, agent) = call(&events, "c1");
        assert_eq!(agent.name, "Agent");
        assert_eq!(agent.input.as_ref().unwrap()["subagent_type"], "explore");
        assert_eq!(launch.parent_id, None);
        let nested = in_its_card(&events);
        let [command, said] = nested.as_slice() else {
            panic!("{nested:?}");
        };
        let ItemBody::ToolCall(command) = &command.body else {
            panic!("{command:?}");
        };
        assert_eq!(command.output.as_deref(), Some("found"));
        let ItemBody::AssistantText { text } = &said.body else {
            panic!("{said:?}");
        };
        assert_eq!(text, "there");
        assert!(nested.iter().all(|item| item.turn_id == launch.turn_id));
        assert_eq!(turns(&events).len(), 1);
    }

    /// Live, nobody sees what a sub-agent does once the turn that launched it
    /// is over: its card says how it went.
    #[test]
    fn a_sub_agent_that_goes_on_after_the_turn_adds_nothing_to_its_card() {
        let (parser, id) = recording("background-agent");
        let events = parser.read_events(&id, SEG).unwrap();
        let (launch, agent) = call(&events, "call_1");
        let input = agent.input.as_ref().unwrap();
        assert_eq!(input["subagent_type"], "general-purpose");
        assert!(agent.output.as_ref().unwrap().contains("ran it"));
        assert_eq!(launch.parent_id, None);
        assert!(items(&events).iter().all(|item| item.parent_id.is_none()));
        assert_eq!(turns(&events).len(), 2);

        // What it does in the turn is there, with the result that came later.
        let (lines, [command, result, said]) = with_a_sub_agent();
        let answer = line("assistant.message", json!({"messageId": "m2", "content": "wait"}));
        let next = line("user.message", json!({"messageId": "u2", "content": "and?"}));
        let lines = [&lines[..], &[command, answer, result, next, said]].concat();
        let (_home, parser) = written(&lines);
        let events = parser.read_events(SID, SEG).unwrap();
        let nested = in_its_card(&events);
        let [command] = nested.as_slice() else {
            panic!("{nested:?}");
        };
        let ItemBody::ToolCall(command) = &command.body else {
            panic!("{command:?}");
        };
        assert_eq!(command.output.as_deref(), Some("found"));
    }

    #[test]
    fn what_a_sub_agent_spends_counts_once() {
        let (parser, id) = recording("background-agent");
        let stats = parser.get_conversation(&id).unwrap().session_stats.unwrap();
        // Five model calls of 15, two of them the sub-agent's.
        assert_eq!(stats.total_tokens, Some(75));
        // Its context is not the conversation's.
        assert_eq!(stats.context_window_used_tokens, Some(10));
    }

    #[test]
    fn a_model_call_that_gave_nothing_to_show_was_paid_for() {
        let spent = |tokens: u64| {
            let usage = json!({"inputTokens": tokens, "outputTokens": 1});
            line("session.usage_record", json!({"usage": usage}))
        };
        let answer = |id: &str, content: &str| {
            let data = json!({"messageId": id, "content": content});
            line("assistant.message", data)
        };
        let (_home, parser) = written(&[
            line("user.message", json!({"messageId": "u1", "content": "go"})),
            spent(100),
            answer("m1", ""),
            spent(20),
            answer("m2", "done"),
            spent(3),
        ]);
        let stats = parser.get_conversation(SID).unwrap().session_stats.unwrap();
        assert_eq!(stats.total_tokens, Some(126));
        assert_eq!(stats.context_window_used_tokens, Some(20));
    }

    #[test]
    fn a_background_sub_agents_card_says_how_it_went() {
        let (parser, id) = recording("background-agent");
        let detail = parser.get_conversation(&id).unwrap();
        let results = results(&detail);
        let ContentBlock::ToolResult {
            output_preview,
            agent_stats: Some(stats),
            ..
        } = results[0]
        else {
            panic!("{results:?}");
        };
        let agent = "f0e5baa2-ca10-40a8-92e0-4cb0547b3341";
        let marker = background_task_marker(agent, Some("completed"), None, Some("ran it"), false);
        assert_eq!(output_preview.as_deref(), Some(marker.as_str()));
        assert_eq!(stats.agent_type.as_deref(), Some("general-purpose"));
        assert_eq!(stats.status.as_deref(), Some("completed"));
        assert_eq!(stats.total_duration_ms, Some(6120));
        assert_eq!(stats.total_tokens, Some(30));
        assert_eq!(stats.total_tool_use_count, Some(1));
        let kinds: Vec<&str> = stats.timeline.iter().map(|it| it.entry_type.as_str()).collect();
        assert_eq!(kinds, ["tool_call", "text"]);
        assert_eq!(stats.tool_calls[0].tool_name, "bash");
        let output = stats.tool_calls[0].output_preview.as_deref();
        assert_eq!(output, Some("sub\n<shellId: 0 completed with exit code 0>"));
    }

    #[test]
    fn a_background_sub_agent_that_is_still_at_it_or_failed_says_so() {
        let launch = json!({
            "messageId": "m1",
            "content": "",
            "toolRequests": [{
                "toolCallId": "c1",
                "name": "task",
                "arguments": {"agent_type": "explore", "prompt": "look"},
            }],
        });
        let started = "Agent started in background with agent_id: a1. You'll be notified";
        let mut lines = vec![
            line("user.message", json!({"messageId": "u1", "content": "go"})),
            line("assistant.message", launch),
            line_of("a1", "subagent.started", json!({"toolCallId": "c1"})),
            line(
                "tool.execution_complete",
                json!({"toolCallId": "c1", "success": true, "result": {"content": started}}),
            ),
        ];
        let output = |lines: &[String]| {
            let (_home, parser) = written(lines);
            let detail = parser.get_conversation(SID).unwrap();
            let results = results(&detail);
            match results[0] {
                ContentBlock::ToolResult { output_preview, .. } => output_preview.clone(),
                _ => None,
            }
        };
        let running = background_task_marker("a1", None, None, None, false);
        assert_eq!(output(&lines), Some(running));
        let failed = json!({"toolCallId": "c1", "error": "out of quota"});
        lines.push(line_of("a1", "subagent.failed", failed));
        let said = Some("out of quota");
        let failed = background_task_marker("a1", Some("failed"), None, said, false);
        assert_eq!(output(&lines), Some(failed));
    }

    #[test]
    fn what_it_does_not_know_is_passed_over() {
        let context = json!({"cwd": "/work/app", "branch": "main"});
        let mut lines = vec![
            line("session.start", json!({"context": context})),
            line("session.something_new", json!({"content": "?"})),
        ];
        let (_home, parser) = written(&lines);
        assert!(parser.list_conversations().unwrap().is_empty());

        lines.extend([
            line("user.message", json!({"messageId": "u1", "content": "hi"})),
            line_of("nobody", "assistant.message", json!({"messageId": "x", "content": "?"})),
            "[]".to_string(),
            "not a record".to_string(),
            line("assistant.message", json!({"messageId": "a1", "content": "hello"})),
            r#"{"type":"assistant.message","data":{"messageId":"a2","con"#.to_string(),
        ]);
        let (_home, parser) = written(&lines);
        let listed = parser.list_conversations().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].title.as_deref(), Some("hi"));
        assert_eq!(listed[0].folder_path.as_deref(), Some("/work/app"));
        assert_eq!(listed[0].git_branch.as_deref(), Some("main"));
        assert_eq!(listed[0].message_count, 2);

        for unknown in ["22222222-2222-4333-8444-555555555555", "..", ""] {
            assert!(matches!(
                parser.get_conversation(unknown),
                Err(ParseError::ConversationNotFound(_))
            ));
        }
    }

    /// Copilot names its shell's tools after the shell.
    #[test]
    fn a_look_at_a_commands_output_reads_the_same_on_every_system() {
        for name in ["read_bash", "read_powershell"] {
            let request = json!({
                "toolCallId": "look",
                "name": name,
                "arguments": {"shellId": "7", "delay": 5},
            });
            let Some(ContentBlock::ToolUse {
                tool_name,
                input_preview: Some(input),
                ..
            }) = tool_call(&request)
            else {
                panic!("no call of {name}");
            };
            assert_eq!(tool_name, SHELL_READ_TOOL);
            let input: Value = serde_json::from_str(&input).unwrap();
            assert_eq!(input, json!({"bash_id": "7", "delay": 5}));
        }
    }

    #[test]
    fn a_command_left_running_is_told_from_one_nobody_waits_for() {
        let started = "<command started in background with shellId: 0>";
        assert_eq!(background_shell(started), Some("0"));
        let moved = "<command with shellId: 3 moved to background for a new user message. It is>";
        assert_eq!(background_shell(moved), Some("3"));
        let detached = "<command started in detached background with shellId: 0>";
        assert_eq!(background_shell(detached), None);
        assert_eq!(shell_exit(started), None);
        assert_eq!(
            shell_exit("woke\n<shellId: 0 completed with exit code 127>"),
            Some(("0", 127))
        );
    }

    #[test]
    fn cached_input_is_not_counted_twice() {
        let usage = json!({
            "inputTokens": 100, "outputTokens": 7, "cacheReadTokens": 60, "cacheWriteTokens": 30,
        });
        let expected = TurnUsage {
            input_tokens: 10,
            output_tokens: 7,
            cache_creation_input_tokens: 30,
            cache_read_input_tokens: 60,
        };
        assert_eq!(turn_usage(&usage), Some(expected));
    }
}
