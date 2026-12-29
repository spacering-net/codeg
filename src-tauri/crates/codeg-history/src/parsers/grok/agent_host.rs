//! Sessions of Grok 2.x.
//!
//! Since 2.0 Grok runs on Cursor's agent host. It writes no `updates.jsonl`
//! any more: a session is one flat directory under a root of its own,
//!
//! ```text
//! $GROK_HOME/agent-host/sessions/<session-uuid>/
//! ├── meta.json        # title, workspacePaths, createdAtMs, updatedAtMs, …
//! ├── usage.json       # the tokens spent, run by run
//! └── session.sqlite   # ItemTable(key, value) + cursorDiskKV(key, value)
//! ```
//!
//! whose `cursorDiskKV` holds the `agent.v1` blob DAG `parsers::cursor` decodes
//! (`agentKv:blob:<hex sha256>`), with its newest root named by `ItemTable`'s
//! `agentHost:sessionManifest`. The root is rewritten when a turn ends. This
//! module reads what Grok adds to that DAG and gives the turns the shape
//! [`super::GrokParser`] gives a 1.x session's. Fields read here beyond
//! Cursor's, as Grok 2.0.25 writes them:
//!
//! - a turn's record: 10 the prompt id the ACP session reports, 17 the run
//!   (1 its id, 2 its status), 1000 Grok's report on the prompt (2 model,
//!   3 the tokens spent, 5 the outcome). A turn Grok started itself has no
//!   report, and one that failed before it ran has no run;
//! - a sub-agent call's result: the child's session id. A child is a session
//!   directory like any other, whose prompt id is `subagent-task-<call id>`.
//!
//! A 1.x session opened by 2.x keeps its id and its `updates.jsonl`, which
//! stays as 1.x left it, and gets a session here that starts with a copy of
//! its turns (prompt ids `grok-legacy:…`). The copy has no clocks, no usage
//! and no sub-agents, so those turns are read from `updates.jsonl` as long as
//! it is there.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use super::{
    grok_background_subagent_marker, grok_catalog_context_window, nested_tool_calls, parse_rfc3339,
    prompt_usage, read_subdirs, GrokAgentTurn, GrokPromptEnd, GrokPrompts, GROK_AGENT_TURN_PREFIX,
    GROK_ASK_TOOL_NAME, GROK_SPAWN_SUBAGENT_TOOL_NAME, GROK_TOOL_OUTPUT_CAP,
};
use crate::models::{
    AgentExecutionStats, AgentType, ContentBlock, ConversationDetail, ConversationSummary,
    MessageTurn, TurnRole, TurnUsage,
};
use crate::parsers::cursor::{
    bounded_json_preview, build_turns, decode_state, hex_decode, ms_to_utc, read_blob,
    scan_turn_headers, wire, BlobStore, BuiltTurns, ChatMeta, CursorTurnKind, DecodedState,
    AGENT_HOST_LAYOUT,
};
use crate::parsers::{
    add_unplaced_usage_to_total, add_usage_to_turn_current_at, compute_session_stats,
    folder_name_from_path, infer_context_window_max_tokens, is_safe_subagent_id,
    merge_context_window_stats, message_turn_count, structurize_read_tool_output, sum_usage,
    title_from_user_text, truncate_str, ParseError,
};

/// What the prompt id of a sub-agent's session starts with.
const SUBAGENT_PROMPT_PREFIX: &str = "subagent-task-";
/// What the prompt id of a turn copied from a 1.x session starts with, and the
/// MCP server its tool calls are filed under.
const MIGRATED_PROMPT_PREFIX: &str = "grok-legacy:";
const MIGRATED_TOOL_PREFIX: &str = "grok-legacy__";

/// `agent.v1.ToolCall` variants whose calls say more here than
/// `parsers::cursor` reads.
const SHELL_CALL: u32 = 1;
const TASK_CALL: u32 = 19;
const ASK_CALL: u32 = 23;
const EXECUTE_CALL: u32 = 1000;

fn sessions_dir(home: &Path) -> PathBuf {
    home.join("agent-host").join("sessions")
}

/// The sessions under `home` that a person started and said something in, by
/// id.
pub(super) fn list(home: &Path) -> HashMap<String, ConversationSummary> {
    read_subdirs(&sessions_dir(home))
        .into_iter()
        .filter_map(|dir| {
            let id = dir.file_name()?.to_string_lossy().into_owned();
            let session = HostSession::open(home, &id)?;
            if session.is_subagent() {
                return None;
            }
            let summary = session.summary(&id);
            (summary.message_count > 0).then_some((id, summary))
        })
        .collect()
}

/// One open session.
pub(super) struct HostSession {
    dir: PathBuf,
    store: BlobStore,
    state: DecodedState,
    title: Option<String>,
    cwd: Option<String>,
    created_at_ms: Option<u64>,
    updated_at_ms: Option<u64>,
    /// The model it runs on now.
    model: Option<String>,
}

impl HostSession {
    pub(super) fn open(home: &Path, id: &str) -> Option<Self> {
        if !is_safe_subagent_id(id) {
            return None;
        }
        let dir = sessions_dir(home).join(id);
        let store = BlobStore::open(&dir.join("session.sqlite"), &AGENT_HOST_LAYOUT)?;
        let meta: Value = fs::read_to_string(dir.join("meta.json"))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let manifest = read_item(&store, "agentHost:sessionManifest");
        let state = [&manifest, &meta]
            .into_iter()
            .find_map(|v| v.get("latestRootBlobIdHex")?.as_str())
            .and_then(hex_decode)
            .and_then(|id| read_blob(&store, &id))
            .map(|root| decode_state(&root))
            .unwrap_or_default();
        let text = |v: Option<&Value>| {
            let text = v?.as_str()?.trim();
            (!text.is_empty()).then(|| text.to_string())
        };
        Some(Self {
            dir,
            title: text(meta.get("title")),
            cwd: text(meta.pointer("/workspacePaths/0")),
            created_at_ms: meta.get("createdAtMs").and_then(Value::as_u64),
            updated_at_ms: meta.get("updatedAtMs").and_then(Value::as_u64),
            model: text(read_item(&store, "agentHost:turnModel").get("modelId")),
            store,
            state,
        })
    }

    fn is_subagent(&self) -> bool {
        self.state
            .turn_blob_ids
            .first()
            .is_some_and(|turn| prompt_id_starts_with(&self.store, turn, SUBAGENT_PROMPT_PREFIX))
    }

    fn summary(&self, id: &str) -> ConversationSummary {
        let header = scan_turn_headers(&self.store, &self.state);
        let folder_path = self.cwd.clone().or_else(|| self.state.workspace_path());
        ConversationSummary {
            id: id.to_string(),
            agent_type: AgentType::Grok,
            folder_name: folder_path.as_deref().map(folder_name_from_path),
            folder_path,
            title: self
                .title
                .clone()
                .or_else(|| header.first_user_text.as_deref().map(title_from_user_text)),
            started_at: self
                .created_at_ms
                .and_then(ms_to_utc)
                .unwrap_or_else(Utc::now),
            ended_at: self.updated_at_ms.and_then(ms_to_utc),
            message_count: header.message_count,
            model: self.model.clone(),
            git_branch: self.state.git_branch.clone(),
            parent_id: None,
            parent_tool_use_id: None,
            delegation_call_id: None,
        }
    }

    /// The conversation, and how its prompts ended, as `GrokParser::build_detail`
    /// gives them for a 1.x session. `legacy` is what that gave for the session
    /// this one continues, if it does: its turns come first, in place of the
    /// copy kept here. A turn that is there and can't be read is an error, as
    /// Cursor's is: the turns go by their numbers.
    pub(super) fn detail(
        mut self,
        home: &Path,
        id: &str,
        legacy: Option<(ConversationDetail, GrokPrompts)>,
    ) -> Result<(ConversationDetail, GrokPrompts), ParseError> {
        let mut summary = self.summary(id);
        let legacy = legacy.filter(|(detail, _)| !detail.turns.is_empty());
        let (mut turns, mut prompts) = match legacy {
            Some((mut earlier, prompts)) => {
                // Their numbers are 1.x's: 2.x has only a copy of these turns.
                for turn in &mut earlier.turns {
                    turn.agent_message_id = None;
                }
                let store = &self.store;
                self.state
                    .turn_blob_ids
                    .retain(|turn| !prompt_id_starts_with(store, turn, MIGRATED_PROMPT_PREFIX));
                summary.started_at = earlier.summary.started_at;
                summary.git_branch = summary.git_branch.or(earlier.summary.git_branch);
                (earlier.turns, prompts)
            }
            None => (Vec::new(), GrokPrompts::default()),
        };
        let first = next_turn_index(&turns);

        let BuiltTurns {
            turns: mut added,
            sources,
        } = self.turns(Some(home));
        for (i, turn) in added.iter_mut().enumerate() {
            turn.id = format!("grok-turn-{}", first + i);
        }
        let ledger = read_ledger(&self.dir);
        // Each run in the ledger that is a turn here, with when its reply began.
        let mut runs = HashMap::new();
        for source in &sources {
            let record = TurnRecord::read(&source.record);
            if let Some(reply) = source.assistant_idx {
                // The run is stamped up to 100 ms before the prompt that
                // started it.
                if let Some(user) = source.user_idx {
                    added[user].timestamp = added[user].timestamp.min(added[reply].timestamp);
                }
                if record.model.is_some() {
                    added[reply].model = record.model;
                }
                let mut in_ledger = false;
                for run_id in record.run_ids {
                    if ledger.iter().any(|spent| spent.run_id == run_id) {
                        in_ledger = true;
                        runs.insert(run_id, added[reply].timestamp);
                    }
                }
                if !in_ledger {
                    added[reply].usage = record.usage;
                }
            }
            let opener = match (source.user_idx, source.assistant_idx) {
                (Some(user), _) => added[user].id.clone(),
                // Grok's own prompt (a background task finished, a goal goes
                // on), which it does not show either.
                (None, Some(reply)) if source.kind == CursorTurnKind::BackgroundCompletion => {
                    let id = format!("{GROK_AGENT_TURN_PREFIX}{}", prompts.agent_turns.len());
                    prompts.agent_turns.push(GrokAgentTurn {
                        id: id.clone(),
                        before: first + reply,
                        at: added[reply].timestamp,
                    });
                    id
                }
                _ => continue,
            };
            prompts.ends.insert(
                opener,
                GrokPromptEnd {
                    prompt_id: record.prompt_id,
                    stop_reason: record.stop_reason.map(str::to_string),
                    error: record.error,
                },
            );
        }
        // A run that is no turn is a sub-agent's, placed by when it ended.
        let mut unplaced = TurnUsage::default();
        for spent in &ledger {
            let at = runs.get(&spent.run_id).copied().or(spent.ended_at);
            if let Some(usage) = &spent.usage {
                if !add_usage_to_turn_current_at(&mut added, at, usage) {
                    unplaced = sum_usage(&unplaced, usage);
                }
            }
        }
        structurize_read_tool_output(&mut added);
        turns.append(&mut added);

        let window = self.state.max_tokens.or_else(|| {
            let model = self.model.as_deref()?;
            grok_catalog_context_window(home, model)
                .or_else(|| infer_context_window_max_tokens(Some(model)))
        });
        let session_stats = merge_context_window_stats(
            add_unplaced_usage_to_total(compute_session_stats(&turns), &unplaced),
            self.state.used_tokens,
            window,
        );
        summary.message_count = message_turn_count(&turns);
        let detail = ConversationDetail {
            summary,
            turns,
            session_stats,
            transcript_watermark: None,
        };
        self.store.all_read()?;
        Ok((detail, prompts))
    }

    /// The turns, their tool calls named and filled in as the live session
    /// shows them. The children of its sub-agent calls are looked up in
    /// `children`, the Grok home they ran in; `None` leaves those calls as they
    /// are.
    fn turns(&self, children: Option<&Path>) -> BuiltTurns {
        let meta = ChatMeta {
            created_at_ms: self.created_at_ms,
            last_used_model: self.model.clone(),
            ..Default::default()
        };
        let mut built = build_turns(&self.store, &self.state, &meta);
        for block in built.turns.iter_mut().flat_map(|turn| &mut turn.blocks) {
            if let ContentBlock::ToolUse { tool_name, .. } = block {
                *tool_name = live_tool_name(tool_name).to_string();
            }
        }
        for source in &built.sources {
            let Some(reply) = source.assistant_idx else {
                continue;
            };
            for call in tool_calls(&self.store, &source.record) {
                let extra = match call.variant {
                    SHELL_CALL => shell_extra(&call.payload),
                    EXECUTE_CALL => execute_extra(&call.payload),
                    ASK_CALL => ask_extra(&call.payload),
                    TASK_CALL => children
                        .and_then(|home| task_extra(home, &call.payload))
                        .unwrap_or_default(),
                    _ => CallExtra::default(),
                };
                extra.apply(&mut built.turns[reply], &call.id);
            }
        }
        built
    }
}

/// A JSON value of `ItemTable`; `Null` when it is missing or unreadable.
fn read_item(store: &BlobStore, key: &str) -> Value {
    store
        .db
        .query_row("SELECT value FROM ItemTable WHERE key = ?1", [key], |row| {
            Ok(row
                .get_ref(0)?
                .as_bytes()
                .map(<[u8]>::to_vec)
                .unwrap_or_default())
        })
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

fn prompt_id_starts_with(store: &BlobStore, turn_id: &[u8], prefix: &str) -> bool {
    read_blob(store, turn_id)
        .and_then(|turn| wire::first_message(&turn, 1))
        .and_then(|record| wire::first_str(&record, 10))
        .is_some_and(|prompt_id| prompt_id.starts_with(prefix))
}

/// The number after the last `grok-turn-<n>` of `turns`.
fn next_turn_index(turns: &[MessageTurn]) -> usize {
    turns
        .last()
        .and_then(|turn| turn.id.strip_prefix("grok-turn-")?.parse::<usize>().ok())
        .map_or(turns.len(), |last| last + 1)
}

fn first_u64(buf: &[u8], field: u32) -> Option<u64> {
    wire::Fields::new(buf)
        .find(|(no, _)| *no == field)
        .and_then(|(_, v)| v.u64())
}

/// What one run spent, as `usage.json` says.
struct Spent {
    run_id: String,
    ended_at: Option<DateTime<Utc>>,
    usage: Option<TurnUsage>,
}

/// `usage.json`: every run of the session, those of its sub-agents (which keep
/// no such file) and of the turns Grok started itself included. A cancelled
/// run is there twice, empty and as `usage:<run id>` with what it had spent.
fn read_ledger(dir: &Path) -> Vec<Spent> {
    let ledger: Value = fs::read_to_string(dir.join("usage.json"))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let Some(runs) = ledger.get("turns").and_then(Value::as_array) else {
        return Vec::new();
    };
    runs.iter()
        .filter_map(|run| {
            let id = run.get("turnId")?.as_str()?;
            Some(Spent {
                run_id: id.strip_prefix("usage:").unwrap_or(id).to_string(),
                ended_at: run
                    .get("endedAt")
                    .and_then(Value::as_str)
                    .and_then(parse_rfc3339),
                usage: prompt_usage(run),
            })
        })
        .collect()
}

/// What Grok's host writes into a turn's record beyond its messages.
struct TurnRecord {
    prompt_id: Option<String>,
    /// The run in the record and the one Grok reported on: the same one, but
    /// for a prompt it had to send again (without an image it could not take).
    run_ids: Vec<String>,
    /// How the run ended, in the words `grok_turn_end` reads; `None` for one
    /// that ran to its end, or says nothing.
    stop_reason: Option<&'static str>,
    /// What a failed one failed with.
    error: Option<String>,
    model: Option<String>,
    /// What it spent, for a run the ledger does not have.
    usage: Option<TurnUsage>,
}

impl TurnRecord {
    fn read(record: &[u8]) -> Self {
        let report = wire::first_message(record, 1000).unwrap_or_default();
        let spent = wire::first_message(&report, 3).unwrap_or_default();
        let tokens = |field| first_u64(&spent, field).unwrap_or(0);
        let status = run_status(record);
        Self {
            prompt_id: wire::first_str(record, 10).filter(|id| !id.is_empty()),
            run_ids: [
                wire::first_message(record, 17),
                wire::first_message(&report, 5),
            ]
            .into_iter()
            .flatten()
            .filter_map(|run| wire::first_str(&run, 1))
            .collect(),
            stop_reason: match status {
                Some("failed") => Some("error"),
                Some("cancelled") => Some("cancelled"),
                _ => None,
            },
            error: (status == Some("failed"))
                .then(|| wire::first_message(&report, 5))
                .flatten()
                .and_then(|outcome| wire::first_str(&outcome, 3))
                .filter(|message| !message.trim().is_empty()),
            model: wire::first_str(&report, 2).filter(|model| !model.is_empty()),
            // The input counts the cached tokens in, as on the 1.x wire.
            usage: prompt_usage(&json!({
                "inputTokens": tokens(1),
                "outputTokens": tokens(2),
                "cachedReadTokens": tokens(3),
                "cacheCreationTokens": tokens(4),
            })),
        }
    }
}

/// How a turn ended, in the words a sub-agent card reads: its run
/// (`TurnRunRecord.status`), else the outcome Grok reported (1000.5 `{2: 1
/// done, 2 cancelled, 3 failed; 3: message}`), which is all a prompt the API
/// refused has.
fn run_status(record: &[u8]) -> Option<&'static str> {
    if let Some(run) = wire::first_message(record, 17) {
        return match first_u64(&run, 2)? {
            2 => Some("completed"),
            3 => Some("failed"),
            4 => Some("cancelled"),
            _ => None,
        };
    }
    let outcome = wire::first_message(&wire::first_message(record, 1000)?, 5)?;
    match first_u64(&outcome, 2)? {
        1 => Some("completed"),
        2 => Some("cancelled"),
        3 => Some("failed"),
        _ => None,
    }
}

/// The name the live session, or 1.x, gives the tool the store calls `name`.
fn live_tool_name(name: &str) -> &str {
    match name.strip_prefix(MIGRATED_TOOL_PREFIX).unwrap_or(name) {
        // See `GROK_SPAWN_SUBAGENT_TOOL_NAME`.
        "task" | GROK_SPAWN_SUBAGENT_TOOL_NAME => "Agent",
        "ask_question" => GROK_ASK_TOOL_NAME,
        "shell" => "run_terminal_command",
        "read" => "read_file",
        "update_todos" => "todo_write",
        name => name,
    }
}

/// A tool call of a variant with something to add.
struct HostCall {
    id: String,
    variant: u32,
    /// `{1: args, 2: result}`.
    payload: Vec<u8>,
}

fn tool_calls(store: &BlobStore, record: &[u8]) -> Vec<HostCall> {
    wire::Fields::new(record)
        .filter(|(no, _)| *no == 2)
        .filter_map(|(_, step)| {
            let step_ref = step.bytes()?;
            let step = read_blob(store, step_ref).unwrap_or_else(|| step_ref.to_vec());
            let call = wire::first_message(&step, 2)?;
            let (variant, payload) = wire::Fields::new(&call)
                .filter(|(no, _)| matches!(*no, SHELL_CALL | TASK_CALL | ASK_CALL | EXECUTE_CALL))
                .find_map(|(no, v)| Some((no, v.bytes()?.to_vec())))?;
            Some(HostCall {
                id: wire::first_str(&call, 57)?,
                variant,
                payload,
            })
        })
        .collect()
}

/// What to put on a call in place of what `parsers::cursor` gave it.
#[derive(Default)]
struct CallExtra {
    input: Option<String>,
    output: Option<String>,
    stats: Option<AgentExecutionStats>,
}

impl CallExtra {
    fn apply(mut self, turn: &mut MessageTurn, call_id: &str) {
        for block in &mut turn.blocks {
            match block {
                ContentBlock::ToolUse {
                    tool_use_id: Some(id),
                    input_preview,
                    ..
                } if id.as_str() == call_id => {
                    if let Some(input) = self.input.take() {
                        *input_preview = Some(input);
                    }
                }
                ContentBlock::ToolResult {
                    tool_use_id: Some(id),
                    output_preview,
                    agent_stats,
                    ..
                } if id.as_str() == call_id => {
                    if let Some(output) = self.output.take() {
                        *output_preview = Some(truncate_str(&output, GROK_TOOL_OUTPUT_CAP));
                    }
                    if let Some(stats) = self.stats.take() {
                        *agent_stats = Some(stats);
                    }
                }
                _ => {}
            }
        }
    }
}

/// Why a command did not run ("Aborted"): `result.spawn_error` (5) is
/// `{1: command, 2: cwd, 3: reason}`.
fn shell_extra(payload: &[u8]) -> CallExtra {
    CallExtra {
        output: wire::first_message(payload, 2)
            .and_then(|result| wire::first_message(&result, 5))
            .and_then(|error| wire::first_str(&error, 3))
            .filter(|reason| !reason.trim().is_empty()),
        ..Default::default()
    }
}

/// Code the model wrote and ran: args `{1: code}`, success `{1: output}`.
fn execute_extra(payload: &[u8]) -> CallExtra {
    CallExtra {
        input: wire::first_message(payload, 1)
            .and_then(|args| wire::first_str(&args, 1))
            .and_then(|code| bounded_json_preview(&json!({ "code": code }))),
        output: wire::first_message(payload, 2)
            .and_then(|result| wire::first_message(&result, 1))
            .and_then(|success| wire::first_str(&success, 1)),
        ..Default::default()
    }
}

/// The questions and the answers, as `AskQuestionResultCard` reads them (see
/// `grok_history_answer_to_envelope`).
///
/// Args `{2: question {1 id, 2 text, 3: option {1 id, 2 label}, 4 many}}`;
/// result `{1: {1: answer {1 question id, 2 option id, 3 free text}}}`, or 3
/// when the user declined to answer.
fn ask_extra(payload: &[u8]) -> CallExtra {
    /// The messages at `field`, which repeats.
    fn each(buf: &[u8], field: u32) -> Vec<&[u8]> {
        wire::Fields::new(buf)
            .filter(|(no, _)| *no == field)
            .filter_map(|(_, v)| v.bytes())
            .collect()
    }
    let text = |buf: &[u8], field| wire::first_str(buf, field).unwrap_or_default();

    let args = wire::first_message(payload, 1).unwrap_or_default();
    let mut questions = Vec::new();
    // Question id → its text, and its options' labels by id.
    let mut asked: HashMap<String, (String, HashMap<String, String>)> = HashMap::new();
    for question in each(&args, 2) {
        let options: Vec<(String, String)> = each(question, 3)
            .into_iter()
            .map(|option| (text(option, 1), text(option, 2)))
            .collect();
        questions.push(json!({
            "question": text(question, 2),
            "multiSelect": first_u64(question, 4) == Some(1),
            "options": options
                .iter()
                .map(|(_, label)| json!({ "label": label }))
                .collect::<Vec<_>>(),
        }));
        asked.insert(
            text(question, 1),
            (text(question, 2), options.into_iter().collect()),
        );
    }

    let result = wire::first_message(payload, 2).unwrap_or_default();
    let outcome = if let Some(success) = wire::first_message(&result, 1) {
        let answers: Vec<Value> = each(&success, 1)
            .into_iter()
            .filter_map(|answer| {
                let (question, labels) = asked.get(&text(answer, 1))?;
                let mut selected: Vec<String> = each(answer, 2)
                    .into_iter()
                    .map(|id| String::from_utf8_lossy(id).into_owned())
                    .map(|id| labels.get(&id).cloned().unwrap_or(id))
                    .collect();
                selected.extend(wire::first_str(answer, 3).filter(|own| !own.is_empty()));
                Some(json!({ "header": "", "question": question, "selected": selected }))
            })
            .collect();
        Some(json!({ "answers": answers, "declined": false }))
    } else {
        wire::first_message(&result, 3).map(|_| json!({ "answers": [], "declined": true }))
    };
    CallExtra {
        input: bounded_json_preview(&json!({ "questions": questions })),
        output: outcome.map(|outcome| outcome.to_string()),
        ..Default::default()
    }
}

/// The run of the sub-agent a call started, from the child's own session.
///
/// Result `{1: success {1 report, 2 child session id, 3 in the background,
/// 4 duration}}`. A call that left the child in the background has no report
/// and took no longer than the launch: its card shows how the child stands now.
fn task_extra(home: &Path, payload: &[u8]) -> Option<CallExtra> {
    let result = wire::first_message(payload, 2)?;
    let success = wire::first_message(&result, 1)?;
    let child_id = wire::first_str(&success, 2).filter(|id| is_safe_subagent_id(id))?;
    let child = HostSession::open(home, &child_id).map(|session| session.turns(None));
    let turns: &[MessageTurn] = match &child {
        Some(child) => &child.turns,
        None => &[],
    };
    let tool_calls = nested_tool_calls(turns);

    let in_background =
        first_u64(&success, 3) == Some(1) && wire::first_bytes(&success, 1).is_none();
    let (status, duration_ms) = if in_background {
        let status = child
            .as_ref()
            .and_then(|child| run_status(&child.sources.last()?.record));
        let duration = turns.iter().filter_map(|t| t.duration_ms).sum::<u64>();
        (status, duration)
    } else {
        (Some("completed"), first_u64(&success, 4).unwrap_or(0))
    };
    let output = in_background
        .then(|| grok_background_subagent_marker(&child_id, status, last_reply(turns)));
    Some(CallExtra {
        input: None,
        output,
        stats: Some(AgentExecutionStats {
            agent_type: None,
            status: status.map(str::to_string),
            total_duration_ms: (duration_ms > 0).then_some(duration_ms),
            total_tokens: None,
            total_tool_use_count: u32::try_from(tool_calls.len()).ok().filter(|n| *n > 0),
            read_count: None,
            search_count: None,
            bash_count: None,
            edit_file_count: None,
            lines_added: None,
            lines_removed: None,
            other_tool_count: None,
            tool_calls,
            timeline: Vec::new(),
            recovered_result: None,
            child_session_id: Some(child_id),
        }),
    })
}

fn last_reply(turns: &[MessageTurn]) -> Option<&str> {
    turns
        .iter()
        .rev()
        .filter(|turn| matches!(turn.role, TurnRole::Assistant))
        .flat_map(|turn| turn.blocks.iter().rev())
        .find_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use super::super::GrokParser;
    use super::*;
    use crate::history_events::AgentEvent;
    use crate::parsers::claude::BACKGROUND_TASK_MARKER;
    use crate::parsers::AgentParser;
    use codeg_protocol::agent::{StopReason, TurnOrigin};
    use rusqlite::{params, Connection};

    enum Field<'a> {
        N(u64),
        B(&'a [u8]),
        S(&'a str),
    }
    use Field::{B, N, S};

    /// A protobuf message of `fields`.
    fn msg(fields: &[(u32, Field)]) -> Vec<u8> {
        fn varint(mut v: u64, out: &mut Vec<u8>) {
            while v >= 0x80 {
                out.push(v as u8 | 0x80);
                v >>= 7;
            }
            out.push(v as u8);
        }
        let mut out = Vec::new();
        for (no, field) in fields {
            let bytes = match field {
                N(v) => {
                    varint(u64::from(*no) << 3, &mut out);
                    varint(*v, &mut out);
                    continue;
                }
                B(bytes) => *bytes,
                S(text) => text.as_bytes(),
            };
            varint((u64::from(*no) << 3) | 2, &mut out);
            varint(bytes.len() as u64, &mut out);
            out.extend_from_slice(bytes);
        }
        out
    }

    /// A session as Grok 2.x writes it, left open as a running Grok has it.
    struct Fixture {
        db: Connection,
        turns: Vec<Vec<u8>>,
        blobs: u8,
    }

    const T0: u64 = 1_798_000_000_000;

    impl Fixture {
        fn new(home: &Path, id: &str) -> Self {
            let dir = sessions_dir(home).join(id);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("meta.json"),
                json!({
                    "sessionId": id,
                    "createdAtMs": T0,
                    "updatedAtMs": T0 + 60_000,
                    "title": format!("Title of {id}"),
                    "workspacePaths": ["/work/proj"],
                })
                .to_string(),
            )
            .unwrap();
            let db = Connection::open(dir.join("session.sqlite")).unwrap();
            db.execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);
                 CREATE TABLE cursorDiskKV (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);",
            )
            .unwrap();
            let fixture = Self {
                db,
                turns: Vec::new(),
                blobs: 0,
            };
            fixture.item("agentHost:turnModel", &json!({ "modelId": "grok-now" }));
            fixture
        }

        fn item(&self, key: &str, value: &Value) {
            self.db
                .execute(
                    "INSERT INTO ItemTable VALUES (?1, ?2)",
                    params![key, value.to_string()],
                )
                .unwrap();
        }

        fn blob(&mut self, data: &[u8]) -> Vec<u8> {
            self.blobs += 1;
            self.db
                .execute(
                    "INSERT INTO cursorDiskKV VALUES (?1, ?2)",
                    params![format!("agentKv:blob:{:02x}", self.blobs), data],
                )
                .unwrap();
            vec![self.blobs]
        }

        /// A turn: its user message, its steps, and what else its record says.
        fn turn(&mut self, user: &[(u32, Field)], steps: &[Vec<u8>], rest: &[(u32, Field)]) {
            self.turn_with(user, steps, &msg(rest));
        }

        fn turn_with(&mut self, user: &[(u32, Field)], steps: &[Vec<u8>], rest: &[u8]) {
            let user = self.blob(&msg(user));
            let mut record = msg(&[(1, B(&user))]);
            for step in steps {
                let step = self.blob(step);
                record.extend(msg(&[(2, B(&step))]));
            }
            record.extend_from_slice(rest);
            let turn = self.blob(&msg(&[(1, B(&record))]));
            self.turns.push(turn);
        }

        /// What Grok writes when a turn ends: the new root, named by the
        /// manifest.
        fn save(&mut self) {
            let mut root = msg(&[(5, B(&msg(&[(1, N(1_000)), (2, N(128_000))])))]);
            for turn in &self.turns {
                root.extend(msg(&[(8, B(turn))]));
            }
            let id = self.blob(&root);
            self.item(
                "agentHost:sessionManifest",
                &json!({ "latestRootBlobIdHex": format!("{:02x}", id[0]) }),
            );
        }
    }

    fn says(text: &str) -> Vec<u8> {
        msg(&[(1, B(&msg(&[(1, S(text))])))])
    }

    fn calls(id: &str, variant: u32, args: &[u8], result: &[u8]) -> Vec<u8> {
        let call = msg(&[(1, B(args)), (2, B(result))]);
        msg(&[(2, B(&msg(&[(variant, B(&call)), (57, S(id))])))])
    }

    /// Field 17 of a turn: a run that ended with `status` after two seconds.
    fn run(status: u64, start: u64) -> Vec<u8> {
        msg(&[(2, N(status)), (3, N(start)), (4, N(start + 2_000))])
    }

    fn parser(home: &Path) -> GrokParser {
        GrokParser::with_base_dir(home.join("sessions"))
    }

    fn texts(detail: &ConversationDetail) -> Vec<(&str, &str)> {
        detail
            .turns
            .iter()
            .map(|turn| {
                let text = turn.blocks.iter().find_map(|block| match block {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                });
                (turn.id.as_str(), text.unwrap_or_default())
            })
            .collect()
    }

    /// `(name, input, output, stats)` of the call `id`.
    fn call<'a>(
        detail: &'a ConversationDetail,
        id: &str,
    ) -> (&'a str, Value, String, Option<&'a AgentExecutionStats>) {
        let (mut name, mut input, mut output, mut stats) = ("", Value::Null, String::new(), None);
        for block in detail.turns.iter().flat_map(|turn| &turn.blocks) {
            match block {
                ContentBlock::ToolUse {
                    tool_use_id: Some(of),
                    tool_name,
                    input_preview,
                    ..
                } if of.as_str() == id => {
                    name = tool_name;
                    input = serde_json::from_str(input_preview.as_deref().unwrap()).unwrap();
                }
                ContentBlock::ToolResult {
                    tool_use_id: Some(of),
                    output_preview,
                    agent_stats,
                    ..
                } if of.as_str() == id => {
                    output = output_preview.clone().unwrap_or_default();
                    stats = agent_stats.as_ref();
                }
                _ => {}
            }
        }
        (name, input, output, stats)
    }

    /// Its turns go by their numbers: one left out would give the ones after it
    /// the ids of others.
    #[test]
    fn a_session_is_not_read_without_a_turn_it_has() {
        let home = tempfile::tempdir().unwrap();
        let mut session = Fixture::new(home.path(), "s1");
        for text in ["first", "second"] {
            session.turn(&[(1, S(text)), (25, N(T0))], &[says("done")], &[]);
        }
        session.save();
        let parser = parser(home.path());
        assert_eq!(parser.get_conversation("s1").unwrap().turns.len(), 4);

        // The first turn fails to read (`abs` of the smallest integer
        // overflows).
        session
            .db
            .execute_batch(&format!(
                "ALTER TABLE cursorDiskKV RENAME TO kept;
                 CREATE VIEW cursorDiskKV AS SELECT key,
                     CASE WHEN key = 'agentKv:blob:{:02x}'
                     THEN abs(-9223372036854775807 - length(key) / length(key))
                     ELSE value END AS value FROM kept;",
                session.turns[0][0]
            ))
            .unwrap();
        let read = parser.get_conversation("s1").map(|_| ());
        assert!(matches!(read, Err(ParseError::Db(_))), "{read:?}");
    }

    #[test]
    fn reads_a_session_grok_2_has_open() {
        let home = tempfile::tempdir().unwrap();
        let mut session = Fixture::new(home.path(), "s1");
        let spent = msg(&[(1, N(1_000)), (2, N(50)), (3, N(300)), (4, N(100))]);
        let report = msg(&[(2, S("grok-then")), (3, B(&spent))]);
        session.turn(
            &[(1, S("hello")), (25, N(T0 + 1_100))],
            &[says("hi there")],
            &[
                (10, S("p0")),
                (17, B(&run(2, T0 + 1_000))),
                (1000, B(&report)),
            ],
        );
        // Grok's own prompts: a goal it goes on with.
        session.turn(
            &[(1, S("<system_notification>")), (5, N(1)), (9, N(31))],
            &[says("still on it")],
            &[(10, S("p1")), (17, B(&run(2, T0 + 10_000)))],
        );
        session.turn(
            &[(1, S("stop")), (25, N(T0 + 20_000))],
            &[says("I was")],
            &[(10, S("p2")), (17, B(&run(4, T0 + 20_000)))],
        );
        session.save();

        let parser = parser(home.path());
        let detail = parser.get_conversation("s1").unwrap();
        assert_eq!(
            texts(&detail),
            [
                ("grok-turn-0", "hello"),
                ("grok-turn-1", "hi there"),
                ("grok-turn-2", "still on it"),
                ("grok-turn-3", "stop"),
                ("grok-turn-4", "I was"),
            ]
        );
        let reply = &detail.turns[1];
        assert_eq!(reply.model.as_deref(), Some("grok-then"));
        assert_eq!(reply.duration_ms, Some(2_000));
        assert_eq!(
            reply.usage,
            Some(TurnUsage {
                input_tokens: 600,
                output_tokens: 50,
                cache_creation_input_tokens: 100,
                cache_read_input_tokens: 300,
            })
        );
        assert_eq!(detail.turns[0].timestamp, reply.timestamp);
        let stats = detail.session_stats.unwrap();
        assert_eq!(stats.context_window_used_tokens, Some(1_000));
        assert_eq!(stats.context_window_max_tokens, Some(128_000));

        let listed = parser.list_conversations().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "s1");
        assert_eq!(listed[0].agent_type, AgentType::Grok);
        assert_eq!(listed[0].title.as_deref(), Some("Title of s1"));
        assert_eq!(listed[0].folder_path.as_deref(), Some("/work/proj"));
        assert_eq!(listed[0].model.as_deref(), Some("grok-now"));
        assert_eq!(listed[0].message_count, 5);
        assert_eq!(detail.summary.message_count, 5);

        let events = parser.read_events("s1", "seg").unwrap();
        let ended: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TurnCompleted {
                    turn_id,
                    origin,
                    stop_reason,
                    ..
                } => Some((turn_id.to_string(), *origin, *stop_reason)),
                _ => None,
            })
            .collect();
        assert_eq!(
            ended,
            [
                ("p0".to_string(), TurnOrigin::Prompt, StopReason::EndTurn),
                ("p1".to_string(), TurnOrigin::Agent, StopReason::EndTurn),
                ("p2".to_string(), TurnOrigin::Prompt, StopReason::Cancelled),
            ]
        );
    }

    #[test]
    fn a_refused_prompt_keeps_its_error() {
        let home = tempfile::tempdir().unwrap();
        let mut session = Fixture::new(home.path(), "s1");
        let outcome = msg(&[(1, S("run")), (2, N(3)), (3, S("API error (status 400)"))]);
        let report = msg(&[(2, S("grok-then")), (5, B(&outcome))]);
        session.turn(
            &[(1, S("hello"))],
            &[],
            &[(10, S("p0")), (1000, B(&report))],
        );
        session.save();

        let events = parser(home.path()).read_events("s1", "seg").unwrap();
        let failure = events.iter().find_map(|event| match event {
            AgentEvent::TurnCompleted {
                stop_reason: StopReason::Error,
                failure,
                ..
            } => failure.as_ref(),
            _ => None,
        });
        assert_eq!(failure.unwrap().message, "API error (status 400)");
    }

    /// The turns' own reports leave out a sub-agent's run and one Grok started
    /// itself, and repeat the others.
    #[test]
    fn usage_is_what_the_ledger_says() {
        let home = tempfile::tempdir().unwrap();
        let mut session = Fixture::new(home.path(), "s1");
        let report = |input| msg(&[(3, B(&msg(&[(1, N(input)), (2, N(1))])))]);
        for (n, status, reported) in [(0, 2, Some(10)), (1, 4, Some(20)), (2, 2, None)] {
            let id = format!("run-{n}");
            let mut ran = msg(&[(1, S(&id))]);
            ran.extend(run(status, T0 + n * 10_000));
            let mut rest = msg(&[(17, B(&ran))]);
            if let Some(input) = reported {
                // The run reported on is another than the one recorded.
                let mut report = report(input);
                report.extend(msg(&[(5, B(&msg(&[(1, S(&format!("sent-{n}")))])))]));
                rest.extend(msg(&[(1000, B(&report))]));
            }
            session.turn_with(&[(1, S("go"))], &[says("ok")], &rest);
        }
        // One the ledger does not have.
        let rest = msg(&[(1000, B(&report(5_000)))]);
        let user = [(1, S("go")), (25, N(T0 + 40_000))];
        session.turn_with(&user, &[says("ok")], &rest);
        session.save();
        let entry = |id: &str, after_ms: u64, input: u64| {
            json!({
                "turnId": id,
                "endedAt": ms_to_utc(T0 + after_ms).unwrap().to_rfc3339(),
                "inputTokens": input,
                "outputTokens": u64::from(input > 0),
            })
        };
        fs::write(
            sessions_dir(home.path()).join("s1").join("usage.json"),
            json!({ "turns": [
                entry("usage:child:18:0:1", 1_000, 300),
                entry("run-0", 2_100, 0),
                entry("sent-1", 9_900, 7),
                entry("sent-0", 2_100, 10),
                entry("run-1", 12_100, 0),
                entry("usage:run-1", 12_100, 20),
                entry("run-2", 22_100, 40),
            ] })
            .to_string(),
        )
        .unwrap();

        let detail = parser(home.path()).get_conversation("s1").unwrap();
        let input: Vec<u64> = detail
            .turns
            .iter()
            .filter_map(|turn| turn.usage.as_ref())
            .map(|usage| usage.input_tokens)
            .collect();
        assert_eq!(input, [310, 27, 40, 5_000]);
    }

    #[test]
    fn a_session_nobody_has_is_not_found_and_an_unused_one_is_not_listed() {
        let home = tempfile::tempdir().unwrap();
        let parser = parser(home.path());
        assert!(parser.list_conversations().unwrap().is_empty());
        assert!(parser.get_conversation("s1").is_err());
        let _session = Fixture::new(home.path(), "s1");
        assert!(parser.list_conversations().unwrap().is_empty());
        assert!(parser.get_conversation("s1").unwrap().turns.is_empty());
    }

    #[test]
    fn reads_the_calls_grok_words_differently() {
        let home = tempfile::tempdir().unwrap();
        let mut session = Fixture::new(home.path(), "s1");
        let aborted = msg(&[(1, S("sleep 60")), (2, S("/work")), (3, S("Aborted"))]);
        let option = |id, label| msg(&[(1, S(id)), (2, S(label))]);
        let colors = msg(&[
            (1, S("q1")),
            (2, S("Colors?")),
            (3, B(&option("r", "Red"))),
            (3, B(&option("b", "Blue"))),
            (4, N(1)),
        ]);
        let size = msg(&[(1, S("q2")), (2, S("Size?")), (3, B(&option("s", "S")))]);
        let asked = msg(&[(2, B(&colors)), (2, B(&size))]);
        let picked = msg(&[(1, S("q1")), (2, S("r")), (2, S("b"))]);
        let typed = msg(&[(1, S("q2")), (3, S("my own size"))]);
        let answered = msg(&[(1, B(&msg(&[(1, B(&picked)), (1, B(&typed))])))]);
        let declined = msg(&[(3, B(&msg(&[(1, S("Stop asking"))])))]);
        session.turn(
            &[(1, S("go"))],
            &[
                calls(
                    "sh",
                    1,
                    &msg(&[(1, S("sleep 60"))]),
                    &msg(&[(5, B(&aborted))]),
                ),
                calls("ask", 23, &asked, &answered),
                calls("no", 23, &asked, &declined),
                calls(
                    "run",
                    1000,
                    &msg(&[(1, S("print(1)"))]),
                    &msg(&[(1, B(&msg(&[(1, S("1"))])))]),
                ),
            ],
            &[],
        );
        session.save();

        let detail = parser(home.path()).get_conversation("s1").unwrap();
        let (name, input, output, _) = call(&detail, "sh");
        assert_eq!(name, "run_terminal_command");
        assert_eq!(input["command"], "sleep 60");
        assert_eq!(output, "Aborted");

        let (name, input, output, _) = call(&detail, "ask");
        assert_eq!(name, GROK_ASK_TOOL_NAME);
        assert_eq!(
            input["questions"][0],
            json!({
                "question": "Colors?",
                "multiSelect": true,
                "options": [{ "label": "Red" }, { "label": "Blue" }],
            })
        );
        assert_eq!(
            serde_json::from_str::<Value>(&output).unwrap(),
            json!({
                "answers": [
                    { "header": "", "question": "Colors?", "selected": ["Red", "Blue"] },
                    { "header": "", "question": "Size?", "selected": ["my own size"] },
                ],
                "declined": false,
            })
        );
        let (_, _, output, _) = call(&detail, "no");
        assert_eq!(
            serde_json::from_str::<Value>(&output).unwrap(),
            json!({ "answers": [], "declined": true })
        );

        let (_, input, output, _) = call(&detail, "run");
        assert_eq!(input, json!({ "code": "print(1)" }));
        assert_eq!(output, "1");
    }

    #[test]
    fn a_sub_agent_is_shown_on_its_call_and_not_listed() {
        let home = tempfile::tempdir().unwrap();
        for (child, call_id) in [("c1", "call_1"), ("c2", "call_2")] {
            let mut session = Fixture::new(home.path(), child);
            let ok = msg(&[(1, B(&msg(&[(5, S("done"))])))]);
            let prompt_id = format!("subagent-task-{call_id}");
            session.turn(
                &[(1, S("work"))],
                &[
                    calls("inner", 1, &msg(&[(1, S("ls"))]), &ok),
                    says("child is done"),
                ],
                &[(10, S(&prompt_id)), (17, B(&run(2, T0)))],
            );
            session.save();
        }
        let mut session = Fixture::new(home.path(), "s1");
        let args = msg(&[(1, S("probe")), (2, S("work"))]);
        let words = msg(&[(1, S("child is done"))]);
        let report = msg(&[(1, B(&words))]);
        let waited = msg(&[(1, B(&report)), (2, S("c1")), (4, N(1_500))]);
        let left = msg(&[(2, S("c2")), (3, N(1)), (4, N(20))]);
        session.turn(
            &[(1, S("go"))],
            &[
                calls("call_1", 19, &args, &msg(&[(1, B(&waited))])),
                calls("call_2", 19, &args, &msg(&[(1, B(&left))])),
            ],
            &[],
        );
        session.save();

        let parser = parser(home.path());
        let listed = parser.list_conversations().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "s1");

        let detail = parser.get_conversation("s1").unwrap();
        let (name, input, output, stats) = call(&detail, "call_1");
        assert_eq!(name, "Agent");
        assert_eq!(input["prompt"], "work");
        assert!(output.ends_with("child is done"), "{output:?}");
        let stats = stats.unwrap();
        assert_eq!(stats.child_session_id.as_deref(), Some("c1"));
        assert_eq!(stats.total_duration_ms, Some(1_500));
        assert_eq!(stats.tool_calls.len(), 1);
        assert_eq!(stats.tool_calls[0].tool_name, "run_terminal_command");
        assert_eq!(stats.tool_calls[0].output_preview.as_deref(), Some("done"));

        let (_, _, output, stats) = call(&detail, "call_2");
        let marker: Value =
            serde_json::from_str(output.strip_prefix(BACKGROUND_TASK_MARKER).unwrap()).unwrap();
        assert_eq!(marker["task_id"], "c2");
        assert_eq!(marker["status"], "completed");
        assert_eq!(marker["result"], "child is done");
        assert_eq!(stats.unwrap().total_duration_ms, Some(2_000));

        // The card's link opens the child.
        assert_eq!(parser.get_conversation("c1").unwrap().turns.len(), 2);
    }

    #[test]
    fn a_session_begun_by_1_x_goes_on() {
        let home = tempfile::tempdir().unwrap();
        let mut session = Fixture::new(home.path(), "s1");
        let args = msg(&[
            (
                2,
                B(&msg(&[(1, S("command")), (2, B(&msg(&[(3, S("ls"))])))])),
            ),
            (5, S("run_terminal_command")),
            (9, S("grok-legacy")),
        ]);
        session.turn(
            &[(1, S("old one"))],
            &[says("old reply"), calls("old-call", 15, &args, &[])],
            &[(10, S("grok-legacy:s1:visible-user:0"))],
        );
        session.turn(
            &[(1, S("new one"))],
            &[says("new reply")],
            &[(10, S("p9")), (17, B(&run(2, T0 + 5_000)))],
        );
        session.save();

        // Without what 1.x wrote, the copy is what there is.
        let parser = parser(home.path());
        let detail = parser.get_conversation("s1").unwrap();
        assert_eq!(texts(&detail).len(), 4);
        let (name, input, ..) = call(&detail, "old-call");
        assert_eq!(name, "run_terminal_command");
        assert_eq!(input["command"], "ls");

        let legacy = home.path().join("sessions").join("%2Fwork").join("s1");
        fs::create_dir_all(&legacy).unwrap();
        let update = |update: Value| {
            json!({
                "method": "session/update",
                "params": { "sessionId": "s1", "update": update },
                "timestamp": T0 / 1_000,
            })
            .to_string()
        };
        fs::write(
            legacy.join("updates.jsonl"),
            [
                update(json!({
                    "sessionUpdate": "user_message_chunk",
                    "content": { "type": "text", "text": "old one" },
                })),
                update(json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "old reply as 1.x has it" },
                })),
                update(json!({
                    "sessionUpdate": "turn_completed",
                    "prompt_id": "p1",
                    "stop_reason": "end_turn",
                })),
            ]
            .join("\n"),
        )
        .unwrap();

        let detail = parser.get_conversation("s1").unwrap();
        assert_eq!(
            texts(&detail),
            [
                ("grok-turn-0", "old one"),
                ("grok-turn-1", "old reply as 1.x has it"),
                ("grok-turn-2", "new one"),
                ("grok-turn-3", "new reply"),
            ]
        );
        let listed = parser.list_conversations().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].title.as_deref(), Some("Title of s1"));
        assert_eq!(listed[0].message_count, 4);
        let turns: Vec<String> = parser
            .read_events("s1", "seg")
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TurnStarted { turn_id, .. } => Some(turn_id.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(turns, ["p1", "p9"]);
    }
}
