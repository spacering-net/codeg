//! Creating and loading conversations, and telling clients about them: the
//! `_core` pieces the agent runtime, the board, the personal agent and the
//! token-usage report share. Split out of `commands::conversations` (which
//! re-exports all of it) for the crate layering.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use chrono::{DateTime, Utc};
use codeg_history::segments::{opening_seq, segment_label, SegmentAt, SegmentReader, Stretch};
use codeg_protocol::agent::AgentInstanceId;

use crate::acp::types::ToolApprovalInfo;
use crate::app_error::AppCommandError;
use crate::commands::token_usage::facts_from_turns;
use crate::db::entities::conversation;
use crate::db::error::DbError;
use crate::db::service::conversation_service::ReadFrom;
use crate::db::service::token_usage_service::TimeSpan;
use crate::db::service::{
    agent_setting_service, conversation_service, folder_service, tool_approval_service,
};
use crate::models::*;
use crate::parsers::{
    compute_session_stats, path_eq_for_matching, AgentEnv, AgentParser, ParseError,
};
use crate::web::event_bridge::{
    emit_event, ConversationChange, EventEmitter, CONVERSATION_CHANGED_EVENT,
};

/// Build the `meta["codeg.delegation"]` value for a delegation child loaded
/// from the DB. Mirrors the shape produced at runtime by
/// `acp::delegation::meta_writer::build_delegation_meta`, but only includes
/// the fields the DB can vouch for: `status`, `child_conversation_id`,
/// `task_id`, `task_preview` and `agent_type`. `child_connection_id` is
/// omitted (no live connection for a historical view; the frontend's parser
/// treats it as optional).
///
/// The last three are pure FALLBACKS on the frontend
/// (`use-delegation-card-model.ts` prefers the parsed `raw_input` and the live
/// binding), so supplying them can't override a better source. They exist for
/// the cards that have no better source: a `resume_delegation` call — whose
/// arguments are only `{task_id, reason}` — and a `delegate_to_agent` call on a
/// host whose announcements never carry arguments (Cursor).
///
/// Status mapping:
///  - `in_progress` → `running` (still streaming or about to)
///  - `pending_review` → `completed` (set by `TurnComplete { stop_reason:
///    "end_turn" }` — the success path; the live broker writes `completed`
///    for this same outcome, see `acp/delegation/broker.rs` Ok arm).
///  - `completed` → `completed`
///  - `cancelled` → `failed` with NO `error_code`. The DB's `Cancelled`
///    variant covers both user-cancel and turn-failure modes (refusal,
///    max_tokens, max_turn_requests, empty, unknown — see
///    `acp/lifecycle.rs` TurnComplete branch), and the broker writes a
///    distinct `error_code` per failure mode at runtime. Since the DB
///    persists only the bucket and not the specific code, we cannot
///    truthfully label the failure here — emit `failed` without a code
///    rather than mislabel non-cancel failures as `"canceled"`.
///  - other (defensive) → `running`
fn build_historical_delegation_meta(child: &DbConversationSummary) -> serde_json::Value {
    let status: &str = match child.status.as_str() {
        "in_progress" => "running",
        "pending_review" | "completed" => "completed",
        "cancelled" => "failed",
        _ => "running",
    };
    let mut obj = serde_json::Map::new();
    obj.insert("status".into(), serde_json::Value::String(status.into()));
    obj.insert(
        "child_conversation_id".into(),
        serde_json::Value::Number(child.id.into()),
    );
    obj.insert(
        "agent_type".into(),
        serde_json::Value::String(child.agent_type.as_wire().into_owned()),
    );
    if let Some(task_id) = child.delegation_call_id.as_deref() {
        obj.insert("task_id".into(), serde_json::Value::String(task_id.into()));
    }
    // The child row's title was seeded from the original task text — the same
    // substitute the broker uses for `task_preview` when it resumes a task.
    if let Some(title) = child.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        obj.insert(
            "task_preview".into(),
            serde_json::Value::String(title.into()),
        );
    }
    // The assistant the child ran as, off its row: the reloaded card draws it
    // even when no live binding or tool result remains — the owner's
    // assistant by its uid, else the collaboration settings' by its id.
    if let Some(assistant_id) = child.assistant_id {
        obj.insert(
            "assistant_id".into(),
            serde_json::Value::Number(assistant_id.into()),
        );
    }
    if let Some(uid) = child.bot_uid.as_deref() {
        obj.insert("bot_uid".into(), serde_json::Value::String(uid.into()));
    }
    if child.assistant_id.is_some() || child.bot_uid.is_some() {
        if let Some(name) = child.assistant_name.as_deref() {
            obj.insert(
                "assistant_name".into(),
                serde_json::Value::String(name.into()),
            );
        }
    }
    serde_json::Value::Object(obj)
}

/// The broker-minted task id a `delegate_to_agent` result announces. Codex
/// persists the ack as prose (`Delegation successful. task_id=<id>. Call
/// get_delegation_status …`); other hosts return `{"task_id":"<id>"}` — both
/// are covered by reading `task_id` followed by `=` or `:`. Mirrors the
/// frontend's `parseDelegateTaskId` (`lib/delegation-card.ts`).
pub fn parse_delegate_task_id(output: &str) -> Option<String> {
    let at = output.find("task_id")? + "task_id".len();
    let rest = output[at..].trim_start();
    // Closing quote of a JSON key, then the separator, then the value's quote.
    let rest = rest.strip_prefix('"').unwrap_or(rest).trim_start();
    let rest = rest.strip_prefix(['=', ':'])?.trim_start();
    let rest = rest.strip_prefix('"').unwrap_or(rest);
    let id: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if id.is_empty() {
        None
    } else {
        Some(id)
    }
}

/// Descend through wrapper envelopes looking for a `task_id` string. A wrapper
/// value may itself be a JSON *string* (hosts that stringify nested arguments),
/// so re-parse those. Depth-capped like the frontend walker.
///
/// Shares `acp::lifecycle`'s key list rather than restating it: that list, its
/// frontend twins in `delegation-card.ts` / `codeg-mcp-tool.ts`, and this
/// walker must peel the same envelopes, or a card and the meta injected beneath
/// it disagree about which task a call names.
fn find_task_id_in_value(value: &serde_json::Value, depth: u8) -> Option<String> {
    use crate::acp::delegation_shape::ARGS_WRAPPER_KEYS;

    if depth > 4 {
        return None;
    }
    if let Some(s) = value.as_str() {
        let nested: serde_json::Value = serde_json::from_str(s).ok()?;
        return find_task_id_in_value(&nested, depth + 1);
    }
    let obj = value.as_object()?;
    for key in ARGS_WRAPPER_KEYS {
        if let Some(inner) = obj.get(key) {
            if let Some(found) = find_task_id_in_value(inner, depth + 1) {
                return Some(found);
            }
        }
    }
    let id = obj.get("task_id")?.as_str()?.trim();
    (!id.is_empty()).then(|| id.to_string())
}

/// The `task_id` argument of a `resume_delegation` call, read off the tool
/// use's serialized arguments (`{"task_id": "...", "reason": "..."}`). Unlike
/// `delegate_to_agent` — whose id only exists on the RESULT — resume names its
/// task in the request, so this needs no cross-block correlation.
///
/// Two host realities stop a plain `from_str(input)["task_id"]` from finding
/// it, and both end the same way: no binding, so the reloaded card is stuck on
/// the `running` its own ack froze and shows no task text — the exact history
/// gap the resume card exists to close.
///   * NESTING. CodeBuddy routes MCP calls through `DeferExecuteTool` and
///     persists `{"toolName": …, "params": {…}}`, deliberately leaving the
///     wrapper on `input_preview` for readers to peel (see
///     `parsers::codebuddy::deferred_tool_name`); Antigravity wraps in
///     `{"arguments": {…}}`.
///   * TRUNCATION. `input_preview` is a *preview*: parsers cap it (500 chars
///     for OpenClaw, 2000 for Cline), so a long `reason` leaves the JSON
///     unparseable even though `task_id` — written first in practice — is
///     intact in what survived.
///
/// So: peel wrappers off well-formed JSON, else fall back to the same tolerant
/// scan `parse_delegate_task_id` already uses on this file's sibling path. A
/// scan that guesses wrong is harmless — the id simply matches no child in
/// `by_task_id` and nothing is injected.
pub fn parse_resume_task_id(input: &str) -> Option<String> {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(input) {
        if let Some(id) = find_task_id_in_value(&value, 0) {
            return Some(id);
        }
    }
    parse_delegate_task_id(input)
}

/// Walk every `delegate_to_agent` / `resume_delegation` ToolUse block in
/// `turns` and, when it can be matched to a child conversation in `children`,
/// set `meta["codeg.delegation"]` to the DB-derived snapshot. Skips blocks
/// whose meta is already populated so the live-broker write (when present)
/// always wins. Tool-name match is by substring to cover the MCP-prefixed
/// (`mcp__codeg-mcp__delegate_to_agent`) and bare forms the host may have
/// emitted.
///
/// For `delegate_to_agent`, matching is by `parent_tool_use_id` first, then by
/// the broker's task id. The fallback is what covers codex: its rollout names
/// the call `call_<id>`, while the broker — which sees the call over the ACP
/// wire, where code mode renames every inner call — recorded `exec-<uuid>`. The
/// two never meet, so every codex delegation card lost its
/// `child_conversation_id` and with it the "查看会话" affordance. The task id
/// round-trips: the broker mirrors it into `delegation_call_id`, and the ack the
/// model received carries it verbatim.
///
/// For `resume_delegation` the ONLY key is the task id, taken from the call's
/// own arguments: a resume never owns a `parent_tool_use_id` (it re-binds to the
/// ORIGINAL delegate call's id, which belongs to a different block, usually in
/// an earlier turn). Without this the resumed card would be frozen at the
/// `running` its ack reported, forever — the child's real outcome landed on the
/// DB row, not on the resume result.
///
/// Any OTHER tool block whose title+args pass `crate::acp::delegation_shape::is_delegation_invocation`
/// binds by `tool_use_id` exactly like `delegate_to_agent`. This is what covers
/// opencode 2.x code mode: the host wraps the MCP call in its `execute` tool, so
/// the persisted block's title is `execute` and the real invocation lives inside
/// a JS `code` string. The live path registers those calls through the same
/// predicate, so replay recognition cannot drift from it.
fn inject_delegation_meta(turns: &mut [MessageTurn], children: &[DbConversationSummary]) {
    if children.is_empty() {
        return;
    }
    let by_parent_tool_use_id: HashMap<&str, &DbConversationSummary> = children
        .iter()
        .filter_map(|c| c.parent_tool_use_id.as_deref().map(|tu| (tu, c)))
        .collect();
    let by_task_id: HashMap<&str, &DbConversationSummary> = children
        .iter()
        .filter_map(|c| c.delegation_call_id.as_deref().map(|id| (id, c)))
        .collect();

    // The task id lives on the call's RESULT, which the parsers emit as a
    // separate block (usually a later turn), so collect it up front.
    let mut task_id_by_call: HashMap<String, String> = HashMap::new();
    if !by_task_id.is_empty() {
        for turn in turns.iter() {
            for block in turn.blocks.iter() {
                if let ContentBlock::ToolResult {
                    tool_use_id: Some(tu),
                    output_preview: Some(output),
                    ..
                } = block
                {
                    if let Some(task_id) = parse_delegate_task_id(output) {
                        task_id_by_call.insert(tu.clone(), task_id);
                    }
                }
            }
        }
    }

    for turn in turns.iter_mut() {
        for block in turn.blocks.iter_mut() {
            let ContentBlock::ToolUse {
                tool_use_id,
                tool_name,
                input_preview,
                meta,
                ..
            } = block
            else {
                continue;
            };
            if meta.is_some() {
                continue;
            }
            let child: Option<&DbConversationSummary> =
                if tool_name.contains("delegate_to_agent") {
                    tool_use_id.as_deref().and_then(|tu| {
                        by_parent_tool_use_id
                            .get(tu)
                            .or_else(|| {
                                task_id_by_call
                                    .get(tu)
                                    .and_then(|task_id| by_task_id.get(task_id.as_str()))
                            })
                            .copied()
                    })
                } else if tool_name.contains("resume_delegation") {
                    input_preview
                        .as_deref()
                        .and_then(parse_resume_task_id)
                        .and_then(|task_id| by_task_id.get(task_id.as_str()).copied())
                } else if crate::acp::delegation_shape::is_delegation_invocation(
                    tool_name,
                    input_preview.as_deref(),
                ) {
                    tool_use_id.as_deref().and_then(|tu| {
                        by_parent_tool_use_id
                            .get(tu)
                            .or_else(|| {
                                task_id_by_call
                                    .get(tu)
                                    .and_then(|task_id| by_task_id.get(task_id.as_str()))
                            })
                            .copied()
                    })
                } else {
                    continue;
                };
            if let Some(child) = child {
                *meta = Some(serde_json::json!({
                    "codeg.delegation": build_historical_delegation_meta(child),
                }));
            }
        }
    }
}

/// Where a tool call's approval record rides on its `ToolUse` block, beside
/// whatever metadata the agent or [`inject_delegation_meta`] put there.
const APPROVAL_META_KEY: &str = "codeg.approval";

/// Stamp each kept approval onto the tool call it was about, as
/// `meta["codeg.approval"]`. Transcripts record the call but never how its
/// permission request was answered, so this is what lets a reopened
/// conversation draw the same "approved" chip the live one did. Merges into an
/// existing meta object; a non-object meta (no parser writes one) is left
/// alone rather than replaced. Records whose call is not in these turns — an id
/// the transcript spells differently, a call in a sub-agent's own transcript —
/// simply match nothing.
fn inject_tool_approvals(turns: &mut [MessageTurn], approvals: &[ToolApprovalInfo]) {
    if approvals.is_empty() {
        return;
    }
    let by_call: HashMap<&str, &ToolApprovalInfo> = approvals
        .iter()
        .map(|a| (a.tool_call_id.as_str(), a))
        .collect();
    for turn in turns.iter_mut() {
        for block in turn.blocks.iter_mut() {
            let ContentBlock::ToolUse {
                tool_use_id: Some(tool_use_id),
                meta,
                ..
            } = block
            else {
                continue;
            };
            let Some(approval) = by_call.get(tool_use_id.as_str()) else {
                continue;
            };
            let stamp = serde_json::json!({
                "option_kind": approval.option_kind,
                "option_name": approval.option_name,
                "origin": approval.origin,
                "decided_at": approval.decided_at,
            });
            match meta {
                None => {
                    *meta = Some(serde_json::json!({ APPROVAL_META_KEY: stamp }));
                }
                Some(serde_json::Value::Object(map)) => {
                    map.insert(APPROVAL_META_KEY.to_string(), stamp);
                }
                Some(_) => {}
            }
        }
    }
}

/// Where to look for a conversation's session when its `external_id` matches
/// no session in its agent's store: e.g. an ACP session UUID (OpenClaw,
/// Cline) or a stale id after a `session/new` fallback overwrote the original
/// (Gemini CLI). Those three kinds fall back to the session that ran in the
/// conversation's folder and started closest to the row's creation, within
/// 300 seconds. In a segment a move opened it is the one started there within
/// 300 seconds of the move: one from before is another's, and of two that
/// started since none can be told to be it. Shared by the conversation detail
/// and the history transcript (`codeg_acp::commands::history_transcript`).
#[derive(Debug, Clone)]
pub struct SessionFallback {
    folder_path: Option<String>,
    created_at: DateTime<Utc>,
}

impl SessionFallback {
    /// The fallback of `summary`'s row. Prefers the recorded origin cwd (set
    /// when a removed task worktree's conversations were re-parented, or the
    /// user moved the conversation to another project) over the current
    /// folder's path — the session file still carries the ORIGINAL cwd, so
    /// matching on the new parent folder would never find it.
    pub async fn for_summary(
        conn: &sea_orm::DatabaseConnection,
        summary: &DbConversationSummary,
    ) -> Self {
        let folder_path = match summary.origin_cwd.clone() {
            Some(cwd) => Some(cwd),
            None => folder_service::get_folder_by_id(conn, summary.folder_id)
                .await
                .ok()
                .flatten()
                .map(|f| f.path),
        };
        Self {
            folder_path,
            created_at: summary.created_at,
        }
    }

    /// The session `parser`, of the agent `kind`, keeps the conversation's
    /// current segment under, for the kinds that fall back (see the type
    /// docs); `None` for every other kind or when nothing matches. `opened_at`:
    /// when a move opened the segment. Blocking: it lists the agent's store.
    pub fn find(
        &self,
        parser: &dyn AgentParser,
        kind: AgentType,
        opened_at: Option<DateTime<Utc>>,
    ) -> Option<String> {
        if !matches!(
            kind,
            AgentType::OpenClaw | AgentType::Cline | AgentType::Gemini
        ) {
            return None;
        }
        let all = parser.list_conversations().ok()?;
        let here = all.into_iter().filter(|c| {
            c.folder_path
                .as_ref()
                .zip(self.folder_path.as_ref())
                .is_some_and(|(a, b)| path_eq_for_matching(a, b))
        });
        let Some(opened_at) = opened_at else {
            return here
                .min_by_key(|c| (c.started_at - self.created_at).num_seconds().unsigned_abs())
                .filter(|c| (c.started_at - self.created_at).num_seconds().unsigned_abs() < 300)
                .map(|c| c.id);
        };
        let window = opened_at..opened_at + chrono::Duration::seconds(300);
        let mut since = here.filter(|c| window.contains(&c.started_at));
        let found = since.next()?;
        since.next().is_none().then_some(found.id)
    }
}

/// The parse found `summary`'s session, in the segment the move `segment`
/// opened (0: the original one), under another id than the row's (e.g. ACP
/// UUID → parser branch ID, or a Claude `/clear` transcript rollover): update
/// the database so future lookups are direct, and patch `summary` so the caller
/// reconnects with the id that actually has the turns.
///
/// The summary keeps the id its row holds when that wasn't changed: another
/// row can hold the found one (the rollover's own file imported as its own
/// conversation), or the conversation went on elsewhere while it was read.
/// Handing the caller an id the row does not hold is what sends the next prompt
/// into the HOLDER's transcript while every event names this row (see
/// `conversation_service::bind_external_id`).
pub async fn adopt_resolved_external_id(
    conn: &sea_orm::DatabaseConnection,
    summary: &mut DbConversationSummary,
    segment: i32,
    new_ext_id: String,
) {
    let Some(read) = ReadFrom::new(summary, segment) else {
        return;
    };
    match conversation_service::follow_session_id(conn, &read, &new_ext_id).await {
        Ok(true) => summary.external_id = Some(new_ext_id),
        Ok(false) => {}
        Err(e) => {
            tracing::warn!(
                target: "codeg_lib::commands::conversations",
                conversation_id = summary.id,
                to_session = %new_ext_id,
                error = %e,
                "[conversations] could not follow the session to its new id; \
                 keeping the id this row holds"
            );
        }
    }
}

/// One stretch of a conversation in one native session: it has one per move
/// that opened a segment, and one before them (`codeg_history::segments`).
#[derive(Debug, Clone)]
pub struct HistorySegment {
    /// `codeg_history::segments::segment_label`.
    pub label: String,
    /// The agent whose session it is.
    pub kind: AgentType,
    /// `None`: no session was started in it.
    pub external_id: Option<String>,
    /// The environment its store is found with; `None` when its account's
    /// folder can't be resolved.
    pub env: Option<AgentEnv>,
    /// What of the session is its.
    pub stretch: Stretch,
    /// When a move opened it; `None` for the original one.
    pub opened_at: Option<DateTime<Utc>>,
    /// The one the conversation is in now, always the last.
    pub is_current: bool,
}

impl HistorySegment {
    /// Where it is read; `None` when that can't be told.
    fn at(&self) -> Option<SegmentAt<'_>> {
        Some(SegmentAt {
            label: &self.label,
            kind: self.kind,
            env: self.env.as_ref()?,
            external_id: self.external_id.as_deref()?,
            stretch: &self.stretch,
            is_current: self.is_current,
        })
    }
}

/// A conversation's row and the segments of its history.
pub struct ConversationSegments {
    pub summary: DbConversationSummary,
    pub segments: Vec<HistorySegment>,
}

impl ConversationSegments {
    /// Only what the agent's current session holds, for a caller that looks a
    /// turn up in that session or measures its context.
    pub fn current_only(mut self) -> Self {
        self.segments.retain(|segment| segment.is_current);
        self
    }
}

/// Where the segments of a conversation are kept. Resolving an account's
/// folder is the agent runtime's (`codeg_acp::commands::history_transcript`),
/// installed at startup by the desktop app and the server.
#[async_trait::async_trait]
pub trait HistorySegments: Send + Sync {
    /// The conversation's row and the moves its segments come from, read in
    /// one transaction ([`conversation_service::get_with_moves`]).
    async fn of(
        &self,
        conn: &sea_orm::DatabaseConnection,
        conversation_id: i32,
    ) -> Result<ConversationSegments, AppCommandError>;
}

static HISTORY_SOURCE: OnceLock<Arc<dyn HistorySegments>> = OnceLock::new();

/// Install the [`HistorySegments`]. Only the first install takes.
pub fn install_history_source(source: Arc<dyn HistorySegments>) {
    let _ = HISTORY_SOURCE.set(source);
}

/// The segments of `conversation_id`. Without an installed source, its current
/// session alone, in its agent's own folder.
#[codeg_macros::boxed_async]
pub async fn conversation_segments(
    conn: &sea_orm::DatabaseConnection,
    conversation_id: i32,
) -> Result<ConversationSegments, AppCommandError> {
    if let Some(source) = HISTORY_SOURCE.get() {
        return source.of(conn, conversation_id).await;
    }
    let summary = conversation_service::get_by_id(conn, conversation_id)
        .await
        .map_err(AppCommandError::from)?;
    // The session file is wherever the agent's launch environment put it:
    // a `CLAUDE_CONFIG_DIR`/`CODEX_HOME`/… in its settings moves it out of
    // the default directory codeg's own environment names.
    let env = agent_setting_service::load_agent_env(conn, summary.agent_type).await;
    let segments = vec![HistorySegment {
        label: segment_label(None),
        kind: summary.agent_type,
        external_id: summary.external_id.clone(),
        env: Some(env),
        stretch: Stretch::default(),
        opened_at: None,
        is_current: true,
    }];
    Ok(ConversationSegments { summary, segments })
}

/// A conversation as it was read from its agents' sessions.
pub struct ReadConversation {
    pub detail: DbConversationDetail,
    /// The title its session names itself by, as long as the conversation is in
    /// the first one: a later one is named after what it was handed over. The
    /// live wrapper uses it to backfill the DB row's title when the user hasn't
    /// locked it, reusing this already-happening parse rather than reading the
    /// file again.
    pub title: Option<String>,
    /// The agent of each of `detail.turns`.
    pub agents: Vec<AgentType>,
    /// What the current session was read from, for a write of what it told;
    /// `None` when it couldn't be read.
    pub current: Option<ReadFrom>,
    /// When the conversation was in the segments that couldn't be read.
    pub unread: Vec<TimeSpan>,
}

/// Core logic for loading a folder conversation with full OpenClaw fallback.
/// Shared by both the Tauri command and the web handler.
///
/// The whole conversation, every segment in order; see [`conversation_detail`]
/// for how they are joined.
#[codeg_macros::boxed_async]
pub async fn read_conversation(
    conn: &sea_orm::DatabaseConnection,
    conversation_id: i32,
) -> Result<ReadConversation, AppCommandError> {
    let read = conversation_segments(conn, conversation_id).await?;
    conversation_detail(conn, read).await
}

/// [`read_conversation`]'s detail and title.
#[codeg_macros::boxed_async]
pub async fn get_folder_conversation_core(
    conn: &sea_orm::DatabaseConnection,
    conversation_id: i32,
) -> Result<(DbConversationDetail, Option<String>), AppCommandError> {
    let read = read_conversation(conn, conversation_id).await?;
    Ok((read.detail, read.title))
}

/// [`get_folder_conversation_core`] over the agent's current session only.
#[codeg_macros::boxed_async]
pub async fn get_current_session_conversation_core(
    conn: &sea_orm::DatabaseConnection,
    conversation_id: i32,
) -> Result<(DbConversationDetail, Option<String>), AppCommandError> {
    let read = conversation_segments(conn, conversation_id).await?;
    let read = conversation_detail(conn, read.current_only()).await?;
    Ok((read.detail, read.title))
}

/// `read`'s segments as one conversation: their turns in order and their usage
/// added up, each segment with its own part of its session and no more; the
/// model, the context window and the watermark are the current one's. A segment
/// whose session can't be read leaves the detail `incomplete`; a current
/// session that is there and doesn't parse fails the load.
#[codeg_macros::boxed_async]
pub async fn conversation_detail(
    conn: &sea_orm::DatabaseConnection,
    read: ConversationSegments,
) -> Result<ReadConversation, AppCommandError> {
    let ConversationSegments {
        mut summary,
        segments,
    } = read;
    let conversation_id = summary.id;
    let fallback = SessionFallback::for_summary(conn, &summary).await;
    let SegmentsRead {
        mut turns,
        agents,
        session_stats,
        agent_stats,
        current,
        resolved_external_id,
        title,
        model: parsed_model,
        transcript_watermark,
        unread,
    } = tokio::task::spawn_blocking(move || read_segments(segments, &fallback))
        .await
        .map_err(|e| {
            AppCommandError::task_execution_failed(
                "Failed to read conversation turns from session file",
            )
            .with_detail(e.to_string())
        })??;

    if let (Some(segment), Some(new_ext_id)) = (current, resolved_external_id) {
        adopt_resolved_external_id(conn, &mut summary, segment, new_ext_id).await;
    }
    let current = current.and_then(|segment| ReadFrom::new(&summary, segment));
    summary.message_count = crate::parsers::message_turn_count(&turns);
    // The transcript is the richer source for the session's model. Codex is
    // the concrete case: an ACP-driven row is created before any
    // `turn_context` names a model, so the DB column can stay NULL forever
    // while the rollout file knows the answer.
    //
    // The parse WINS over the column rather than merely filling a hole in it.
    // `seed_model_if_empty` now persists the first model a session is seen
    // using, so "fill only when NULL" would pin this summary — and with it the
    // details dialog, which reads `summary.model` ahead of the turns — to that
    // first value for the life of the conversation, and a mid-session `/model`
    // switch would never show. The stored value stays as the fallback for a
    // transcript that names no model at all.
    if let Some(parsed) = parsed_model.filter(|m| !m.trim().is_empty()) {
        summary.model = Some(parsed);
    }

    // Historical recovery for the read-only sub-agent viewer: JSONL parsers
    // don't carry `meta["codeg.delegation"]`, so a reloaded conversation
    // can't drive the parent UI's child-conversation lookup. Join on
    // `parent_id = summary.id` to repopulate it from the DB. Failure to
    // fetch children silently degrades to "no button on the card" (the
    // pre-fix behavior), never to a failed detail load.
    let children = conversation_service::list_children(conn, conversation_id)
        .await
        .unwrap_or_default();
    inject_delegation_meta(&mut turns, &children);
    // Same best-effort contract: a failed read costs the approval chips, never
    // the detail load.
    let approvals = tool_approval_service::list_by_conversation(conn, conversation_id)
        .await
        .unwrap_or_default();
    inject_tool_approvals(&mut turns, &approvals);

    let its_own = agents.iter().all(|agent| *agent == summary.agent_type);
    let turn_agents = if its_own && agent_stats.is_empty() {
        Vec::new()
    } else {
        agents.clone()
    };

    Ok(ReadConversation {
        detail: DbConversationDetail {
            summary,
            turns,
            session_stats,
            agent_stats,
            turn_agents,
            transcript_watermark,
            in_flight_user_turn_id: None,
            turns_offset: None,
            turns_total: None,
            assistant_turns_before_offset: None,
            user_turns_before_offset: None,
            prefix_hash: None,
            uncovered_prefix_max_ts: None,
            incomplete: !unread.is_empty(),
        },
        title,
        agents,
        current,
        unread,
    })
}

/// What the segments of a conversation gave, joined ([`conversation_detail`]).
#[derive(Default)]
struct SegmentsRead {
    turns: Vec<MessageTurn>,
    /// The agent of each of `turns`.
    agents: Vec<AgentType>,
    session_stats: Option<SessionStats>,
    /// `session_stats` by agent, once there have been several.
    agent_stats: Vec<AgentSessionStats>,
    /// The move that opened the current segment (0: the original one), when its
    /// session was read.
    current: Option<i32>,
    /// The id the current session was found under, when it isn't the row's.
    resolved_external_id: Option<String>,
    title: Option<String>,
    model: Option<String>,
    transcript_watermark: Option<u64>,
    /// When the segments that couldn't be read were the current one.
    unread: Vec<TimeSpan>,
}

/// Blocking: it parses every segment's session.
fn read_segments(
    segments: Vec<HistorySegment>,
    fallback: &SessionFallback,
) -> Result<SegmentsRead, AppCommandError> {
    let mut out = SegmentsRead::default();
    let mut reader = SegmentReader::default();
    let joined = segments.len() > 1;
    let mut used_turns: HashSet<String> = HashSet::new();
    for (index, segment) in segments.iter().enumerate() {
        if segment.external_id.is_none() {
            continue;
        }
        // The segments on its session, itself among them.
        let on_session: Vec<&Stretch> = segments
            .iter()
            .filter(|on| on.kind == segment.kind && on.external_id == segment.external_id)
            .map(|on| &on.stretch)
            .collect();
        let read = read_segment(&mut reader, segment, &on_session, joined, fallback)?;
        let Some((mut detail, resolved)) = read else {
            out.unread.push(TimeSpan {
                from: segment.opened_at,
                until: segments.get(index + 1).and_then(|next| next.opened_at),
            });
            continue;
        };
        if joined {
            // An agent that numbers its turns starts over in a new session.
            for turn in &mut detail.turns {
                if used_turns.contains(&turn.id) {
                    turn.id = format!("{}:{}", segment.label, turn.id);
                }
            }
            used_turns.extend(
                detail
                    .turns
                    .iter()
                    .map(|turn| turn.id.clone())
                    .filter(|id| !id.is_empty()),
            );
        }
        if segment.is_current {
            let opened_by = opening_seq(&segment.label);
            out.current = Some(opened_by);
            out.resolved_external_id = resolved;
            out.title = detail.summary.title.filter(|_| opened_by == 0);
            out.model = detail.summary.model;
            out.transcript_watermark = detail.transcript_watermark;
        } else if let Some(stats) = &mut detail.session_stats {
            // The context window is the current session's.
            stats.context_window_used_tokens = None;
            stats.context_window_max_tokens = None;
            stats.context_window_usage_percent = None;
        }
        // One without a turn to show may have used something all the same.
        if !detail.turns.is_empty() || detail.session_stats.as_ref().is_some_and(has_usage) {
            let used = &mut stats_of(&mut out.agent_stats, segment.kind).stats;
            *used = add_stats(used.take(), detail.session_stats.clone());
        }
        out.session_stats = add_stats(out.session_stats.take(), detail.session_stats);
        out.agents.extend(detail.turns.iter().map(|_| segment.kind));
        out.turns.extend(detail.turns);
    }
    if out.agent_stats.len() == 1 {
        out.agent_stats.clear();
    }
    Ok(out)
}

/// Whether `stats` count anything, beside the size of a context window.
fn has_usage(stats: &SessionStats) -> bool {
    stats.total_usage.is_some() || stats.total_tokens.is_some() || stats.total_duration_ms > 0
}

/// `agent`'s entry among `stats`, made when it is the first of it.
fn stats_of(stats: &mut Vec<AgentSessionStats>, agent: AgentType) -> &mut AgentSessionStats {
    let at = stats.iter().position(|of| of.agent_type == agent);
    let at = at.unwrap_or_else(|| {
        stats.push(AgentSessionStats {
            agent_type: agent,
            stats: None,
        });
        stats.len() - 1
    });
    &mut stats[at]
}

/// `segment`'s part of its session, which the segments with the stretches
/// `on_session` are on, and the id that was found under when it isn't the
/// segment's; `None` when it can't be read.
fn read_segment(
    reader: &mut SegmentReader,
    segment: &HistorySegment,
    on_session: &[&Stretch],
    joined: bool,
    fallback: &SessionFallback,
) -> Result<Option<(ConversationDetail, Option<String>)>, AppCommandError> {
    let Some(at) = segment.at() else {
        return Ok(None);
    };
    let error = match own_detail(reader, at, on_session, joined) {
        Ok(detail) => {
            // Claude `/clear` (and similar on-disk id changes) make the parser
            // resolve a different uuid than we asked for. Persist that so
            // reopen/reconnect follow the live file.
            let found = &detail.summary.id;
            let resolved = (found != at.external_id).then(|| found.clone());
            return Ok(Some((detail, resolved)));
        }
        Err(error) => error,
    };
    if segment.is_current {
        if !matches!(error, ParseError::ConversationNotFound(_)) {
            return Err(parse_error_to_app_error(error));
        }
        if let Some(found) = fallback.find(&*at.parser(), segment.kind, segment.opened_at) {
            let at = SegmentAt {
                external_id: &found,
                ..at
            };
            if let Ok(detail) = own_detail(reader, at, on_session, joined) {
                return Ok(Some((detail, Some(found))));
            }
        }
    } else {
        tracing::warn!(
            target: "codeg_lib::commands::conversations",
            segment = %segment.label,
            session = %at.external_id,
            %error,
            "an earlier session of the conversation can't be read; its history is incomplete"
        );
    }
    Ok(None)
}

/// What the segment has of its session: its own turns, and what they used. What
/// the session only knows as a whole is put on its turns first, when the
/// segment has but a part of it, or is `joined` to others: the usage on the last
/// turn that any of the segments `on_session` shows, so that it counts once.
/// That is the session's own counter as it is now, as for an imported session:
/// what a terminal used after the conversation left it is in there too.
fn own_detail(
    reader: &mut SegmentReader,
    at: SegmentAt<'_>,
    on_session: &[&Stretch],
    joined: bool,
) -> Result<ConversationDetail, ParseError> {
    let mut detail = reader.session(at)?;
    let whole = at.stretch.is_whole();
    if joined || !whole {
        if let Some(total) = total_only(&detail) {
            let shown = reader.shown(at, on_session, &detail.turns)?;
            if let Some(last) = detail.turns[..shown].last_mut() {
                last.usage = Some(total);
            }
        }
        name_model(&mut detail.turns, detail.summary.model.as_deref());
    }
    if !whole {
        let all = detail.turns.len();
        detail.turns = reader.cut(at, detail.turns)?;
        if detail.turns.len() < all {
            detail.session_stats = own_stats(&detail.turns, detail.session_stats);
        }
    }
    Ok(detail)
}

/// The stats of `turns`, a part of a session with `session`'s: the context
/// window is of the whole session all the same.
fn own_stats(turns: &[MessageTurn], session: Option<SessionStats>) -> Option<SessionStats> {
    let own = compute_session_stats(turns);
    let Some(session) = session else {
        return own;
    };
    Some(SessionStats {
        total_usage: own.as_ref().and_then(|own| own.total_usage.clone()),
        total_tokens: own.as_ref().and_then(|own| own.total_tokens),
        total_duration_ms: own.map_or(0, |own| own.total_duration_ms),
        ..session
    })
}

/// The usage of a session that knows it only as a whole (Hermes, or one turn
/// cut off before the reply). It has to be on a turn: joined, those of the
/// others hide a total (`token_usage::facts_from_detail`).
fn total_only(session: &ConversationDetail) -> Option<TurnUsage> {
    let stats = session.session_stats.as_ref()?;
    facts_from_turns(&session.turns, &[], None)
        .is_empty()
        .then(|| stats.total_usage.clone())
        .flatten()
}

/// Give the counted turns that name no model their own session's: joined, the
/// conversation's model is the last session's.
fn name_model(turns: &mut [MessageTurn], model: Option<&str>) {
    let Some(model) = model.map(str::trim).filter(|model| !model.is_empty()) else {
        return;
    };
    for turn in turns {
        let named = turn.model.as_deref().is_some_and(|m| !m.trim().is_empty());
        if turn.usage.is_some() && !named {
            turn.model = Some(model.to_string());
        }
    }
}

/// The usage of two segments, the context window being the later one's.
fn add_stats(earlier: Option<SessionStats>, later: Option<SessionStats>) -> Option<SessionStats> {
    let (earlier, later) = match (earlier, later) {
        (Some(earlier), Some(later)) => (earlier, later),
        (one, other) => return one.or(other),
    };
    let total_usage = match (earlier.total_usage, later.total_usage) {
        (Some(a), Some(b)) => Some(TurnUsage {
            input_tokens: a.input_tokens.saturating_add(b.input_tokens),
            output_tokens: a.output_tokens.saturating_add(b.output_tokens),
            cache_creation_input_tokens: a
                .cache_creation_input_tokens
                .saturating_add(b.cache_creation_input_tokens),
            cache_read_input_tokens: a
                .cache_read_input_tokens
                .saturating_add(b.cache_read_input_tokens),
        }),
        (a, b) => a.or(b),
    };
    let total_tokens = match (earlier.total_tokens, later.total_tokens) {
        (Some(a), Some(b)) => Some(a.saturating_add(b)),
        (a, b) => a.or(b),
    };
    Some(SessionStats {
        total_usage,
        total_tokens,
        total_duration_ms: earlier
            .total_duration_ms
            .saturating_add(later.total_duration_ms),
        ..later
    })
}

/// Emit a `conversation://changed` Upsert for `conversation_id` so every
/// client's sidebar inserts-or-replaces the row in real time. Re-fetches the
/// fresh summary via `get_by_id`, which filters out soft-deleted rows — so an
/// upsert racing a delete is silently dropped (no row resurrection).
/// Best-effort: the DB write already succeeded; on fetch failure clients
/// reconcile on the next refresh / WS reconnect.
///
/// Lives at the wrapper layer (not inside the `_core` fns) so the many
/// internal/test callers of `create_conversation_core` don't fire sidebar
/// events, and so `_core` stays a pure DB primitive.
pub async fn emit_conversation_upsert(
    emitter: &EventEmitter,
    conn: &sea_orm::DatabaseConnection,
    conversation_id: i32,
) {
    match conversation_service::get_by_id(conn, conversation_id).await {
        Ok(summary) => {
            // Broadcast EVERY conversation, root or delegation child. The
            // sidebar's root list still drops children (the frontend keeps
            // `parent_id != null` out of its root array via `applyConversationUpsert`);
            // a separate subscriber routes child upserts into the expanded
            // sub-session subtree by `parent_id`. The summary carries `parent_id`
            // (serialized for children only) and a fresh `child_count`, so a
            // newly-spawned child can appear live and bump its parent's chevron.
            codeg_extension::events::emit_backend_event(
                codeg_extension::events::BackendEvent::ConversationChanged {
                    conversation_id,
                    change: codeg_extension::events::ConversationChangeKind::Updated,
                    status: Some(summary.status.clone()),
                },
            );
            emit_event(
                emitter,
                CONVERSATION_CHANGED_EVENT,
                ConversationChange::Upsert {
                    summary: Box::new(summary),
                },
            )
        }
        Err(e) => tracing::warn!(
            target: "codeg_lib::commands::conversations",
            "[conversations] upsert emit skipped (get_by_id {conversation_id} failed): {e}"
        ),
    }
}

/// Install the [`conversation_service::TurnEndSink`] that broadcasts a
/// conversation whose turn just ended, so every client sees it turn unread
/// (and its `turn_ended_at`, which it reports back once seen). Some callers
/// of the status service write a turn's end and broadcast nothing; this
/// covers them all. Called once at startup by the desktop app and the
/// server. The upsert may repeat an ACP status event; upserts are idempotent.
pub fn install_turn_end_broadcast(emitter: EventEmitter, conn: sea_orm::DatabaseConnection) {
    conversation_service::install_turn_end_sink(std::sync::Arc::new(move |conversation_id| {
        // Called from inside the status write, always on the runtime; a
        // caller off it (none today) just goes unbroadcast.
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            tracing::warn!(
                target: "codeg_lib::commands::conversations",
                "[conversations] turn end of {conversation_id} not broadcast: no runtime"
            );
            return;
        };
        let emitter = emitter.clone();
        let conn = conn.clone();
        handle.spawn(async move {
            emit_conversation_upsert(&emitter, &conn, conversation_id).await;
        });
    }));
}

/// At startup: settle the conversations a runtime that is gone left running
/// ([`conversation_service::cancel_left_running`]) and tell clients of each.
/// `alone_since` is what `runtime_lock::alone_since` answered; `None`: another
/// runtime may be running them, and nothing is touched.
#[codeg_macros::boxed_async]
pub async fn repair_left_running(
    emitter: &EventEmitter,
    conn: &sea_orm::DatabaseConnection,
    alone_since: Option<chrono::DateTime<chrono::Utc>>,
) {
    let Some(started) = alone_since else {
        return;
    };
    match conversation_service::cancel_left_running(conn, started).await {
        Ok(ids) => {
            if !ids.is_empty() {
                tracing::info!(
                    target: "codeg_lib::commands::conversations",
                    "[conversations] settled {} left running by a runtime that is gone",
                    ids.len()
                );
            }
            for id in ids {
                emit_conversation_upsert(emitter, conn, id).await;
            }
        }
        Err(e) => tracing::warn!(
            target: "codeg_lib::commands::conversations",
            "[conversations] what an earlier runtime left running was not settled: {e}"
        ),
    }
}

/// Broadcast the row [`conversation_service::bind_external_id`] created to
/// preserve a session that was about to be orphaned.
///
/// Every caller of `bind_external_id` MUST route its `Some(..)` through this
/// (or emit an equivalent upsert itself). Creating the row is only half the
/// fix: the sidebar learns about a conversation it has never seen ONLY from a
/// `conversation://changed` upsert — otherwise not until a full reload. A
/// preserved row that is never broadcast therefore still looks, to the user,
/// exactly like the conversation vanishing, which is the bug being fixed.
///
/// `None` is the common case (an ordinary bind) and is a no-op.
pub async fn emit_preserved_conversation(
    emitter: &EventEmitter,
    conn: &sea_orm::DatabaseConnection,
    preserved: Option<i32>,
) {
    if let Some(preserved_id) = preserved {
        emit_conversation_upsert(emitter, conn, preserved_id).await;
    }
}

/// Take back the conversation row a caller created for a first prompt that an
/// extension's `prompt.before` then refused (plan §7.3, admission step 4: a
/// refused send changes nothing, so it must not leave an empty conversation
/// behind). Call it only with the row the caller itself created for that
/// send: it is soft-deleted only while no agent session other than
/// `own_session` (the caller's own connection's, which never got a prompt)
/// was ever bound to it ([`conversation_service::discard_unbound`]), and every
/// client is told. A
/// nested row's parent is re-announced (its child count dropped), and a
/// hidden chat folder that now backs nothing is retired, as a user's delete
/// does. Best effort; `true` when the row was dropped.
///
/// Never reached while extensions are off: only an extension refuses a send.
pub async fn discard_refused_conversation(
    emitter: &EventEmitter,
    conn: &sea_orm::DatabaseConnection,
    conversation_id: i32,
    own_session: Option<&str>,
) -> bool {
    let (folder_id, parent_id) =
        match conversation_service::discard_unbound(conn, conversation_id, own_session).await {
            Ok(Some(dropped)) => dropped,
            Ok(None) => return false,
            Err(e) => {
                tracing::warn!(
                    target: "codeg_lib::commands::conversations",
                    "[conversations] could not drop the row of a refused prompt \
                     (conversation {conversation_id}): {e}"
                );
                return false;
            }
        };
    codeg_extension::events::emit_backend_event(
        codeg_extension::events::BackendEvent::ConversationChanged {
            conversation_id,
            change: codeg_extension::events::ConversationChangeKind::Deleted,
            status: None,
        },
    );
    emit_event(
        emitter,
        CONVERSATION_CHANGED_EVENT,
        ConversationChange::Deleted {
            id: conversation_id,
        },
    );
    if let Some(parent_id) = parent_id {
        emit_conversation_upsert(emitter, conn, parent_id).await;
    }
    if let Ok(Some(folder)) = folder_service::get_folder_by_id(conn, folder_id).await {
        if folder.kind == crate::db::entities::folder::FolderKind::Chat {
            if let Err(e) = folder_service::retire_folder_if_unused(conn, folder.id).await {
                tracing::warn!(
                    target: "codeg_lib::commands::conversations",
                    "[conversations] chat folder cleanup failed (folder {folder_id}): {e}"
                );
            }
        }
    }
    true
}

/// Core logic for creating a conversation with git branch detection.
/// Shared by both the Tauri command and the web handler.
pub async fn create_conversation_core(
    conn: &sea_orm::DatabaseConnection,
    folder_id: i32,
    agent_type: AgentType,
    title: Option<String>,
) -> Result<i32, AppCommandError> {
    create_conversation_core_from(conn, folder_id, agent_type, title, None).await
}

/// [`create_conversation_core`] for a caller that knows who creates the
/// conversation (an automation run, `codeg-cli`, an extension): the
/// extensions' `conversation.created` carries `origin` (plan §6.4, §7.6).
/// Pass it here rather than relying on what the caller writes to the row
/// afterwards (`source`, an extension's origin row): the event is projected
/// asynchronously and may read the row before that write.
pub async fn create_conversation_core_from(
    conn: &sea_orm::DatabaseConnection,
    folder_id: i32,
    agent_type: AgentType,
    title: Option<String>,
    origin: Option<codeg_extension::hooks::Origin>,
) -> Result<i32, AppCommandError> {
    create_conversation_core_on(conn, folder_id, agent_type, None, title, origin).await
}

/// [`create_conversation_core_from`] for a conversation whose connection runs
/// on a known account: `agent_instance` (one of `agent_type`'s; `None` is the
/// default one) is written in the same insert as the row, before any client
/// is told of it. A later connect or first prompt only checks it. An account
/// of another agent is refused before anything is written.
#[codeg_macros::boxed_async]
pub async fn create_conversation_core_on(
    conn: &sea_orm::DatabaseConnection,
    folder_id: i32,
    agent_type: AgentType,
    agent_instance: Option<&AgentInstanceId>,
    title: Option<String>,
    origin: Option<codeg_extension::hooks::Origin>,
) -> Result<i32, AppCommandError> {
    ensure_instance_of(agent_type, agent_instance)?;
    let git_branch = if let Some(folder) = folder_service::get_folder_by_id(conn, folder_id)
        .await
        .map_err(AppCommandError::from)?
    {
        detect_git_branch(&folder.path).await
    } else {
        None
    };

    // Extensions' `conversation.create.before` (plan §7.6): no lock is held
    // here. The title as given while extensions are off. The committed title
    // is held (its in-flight guard alive) until the row is written.
    let ext_title = super::ext_workspace::new_conversation_title(
        agent_type,
        Some(folder_id),
        title.as_deref(),
        origin.clone(),
    )
    .await;
    let title = super::ext_workspace::title_to_write(ext_title.as_ref(), title);
    let model = conversation_service::create_on_instance(
        conn,
        folder_id,
        agent_type,
        agent_instance,
        title,
        git_branch,
        None,
    )
    .await
    .map_err(AppCommandError::from)?;
    drop(ext_title);
    emit_conversation_created(model.id, origin);
    Ok(model.id)
}

/// `conversation.created` (plan §6.4, §7.6) for a row just written, with
/// who created it when the caller said; otherwise the projection reads what
/// the row says (its `source`, an extension's origin row).
///
/// For every path that saves a new conversation of its own: the UI, a prompt
/// sent without one, automations, board tasks, `codeg-cli run`, extensions,
/// an IM channel ([`create_chat_channel_conversation_core`]), an ask
/// (`create_ask_conversation_core`) and a personal assistant's session
/// segment ([`create_personal_conversation_core`]). Not for a row
/// `conversation_service::bind_external_id` splits off to keep an older
/// conversation, nor for imported history: neither is a new conversation.
/// Cheap when no extension wants events. The same paths ask extensions'
/// `conversation.create.before` for the title before writing the row
/// (`ext_workspace::new_conversation_title`; the manager's prompt send asks
/// before `prompt_lock`).
pub fn emit_conversation_created(
    conversation_id: i32,
    origin: Option<codeg_extension::hooks::Origin>,
) {
    if codeg_extension::events::backend_events_enabled() {
        codeg_extension::events::emit_backend_event(
            codeg_extension::events::BackendEvent::ConversationCreated {
                conversation_id,
                origin,
            },
        );
    }
}

/// Refuse `agent_instance` when it is not an account of `agent_type`: what a
/// creator checks before it makes anything (a row, a chat's hidden folder).
pub fn ensure_instance_of(
    agent_type: AgentType,
    agent_instance: Option<&AgentInstanceId>,
) -> Result<(), AppCommandError> {
    if let Some(instance) = agent_instance.filter(|instance| instance.kind() != agent_type) {
        return Err(AppCommandError::invalid_input(format!(
            "{instance} is not an instance of {agent_type}"
        )));
    }
    Ok(())
}

/// The conversation an IM chat channel starts for a task sent from a chat
/// (`/new` and the like): [`conversation_service::create`] with the folder's
/// recorded branch, titled through extensions' `conversation.create.before`
/// and announced to them as `conversation.created` from
/// [`Origin::ChatChannel`](codeg_extension::hooks::Origin::ChatChannel).
/// Written on the account `agent_instance` its session starts on
/// ([`conversation_service::create_on_instance`]).
#[codeg_macros::boxed_async]
pub async fn create_chat_channel_conversation_core(
    conn: &sea_orm::DatabaseConnection,
    folder_id: i32,
    agent_type: AgentType,
    agent_instance: Option<&AgentInstanceId>,
    title: Option<String>,
    git_branch: Option<String>,
) -> Result<conversation::Model, DbError> {
    let ext_title = super::ext_workspace::new_conversation_title(
        agent_type,
        Some(folder_id),
        title.as_deref(),
        Some(codeg_extension::hooks::Origin::ChatChannel),
    )
    .await;
    let title = super::ext_workspace::title_to_write(ext_title.as_ref(), title);
    let model = conversation_service::create_on_instance(
        conn,
        folder_id,
        agent_type,
        agent_instance,
        title,
        git_branch,
        None,
    )
    .await?;
    drop(ext_title);
    emit_conversation_created(model.id, Some(codeg_extension::hooks::Origin::ChatChannel));
    Ok(model)
}

/// One session segment of a personal assistant
/// ([`conversation_service::create_personal`]), titled through extensions'
/// `conversation.create.before` and announced to them as
/// `conversation.created` from
/// [`Origin::Assistant`](codeg_extension::hooks::Origin::Assistant): each
/// segment is a conversation of its own. Written on the account
/// `agent_instance` the assistant runs on.
pub async fn create_personal_conversation_core(
    conn: &sea_orm::DatabaseConnection,
    folder_id: i32,
    agent_type: AgentType,
    agent_instance: Option<&AgentInstanceId>,
    title: Option<String>,
) -> Result<conversation::Model, DbError> {
    let ext_title = super::ext_workspace::new_conversation_title(
        agent_type,
        Some(folder_id),
        title.as_deref(),
        Some(codeg_extension::hooks::Origin::Assistant),
    )
    .await;
    let title = super::ext_workspace::title_to_write(ext_title.as_ref(), title);
    let model =
        conversation_service::create_personal(conn, folder_id, agent_type, agent_instance, title)
            .await?;
    drop(ext_title);
    emit_conversation_created(model.id, Some(codeg_extension::hooks::Origin::Assistant));
    Ok(model)
}

/// [`create_conversation_core`] for the conversation a check of a message
/// ("is this right?") runs in: the row is created nested under
/// `checked_conversation_id` (see [`conversation_service::create_check`]),
/// on the account `agent_instance` its connection runs on (`None`: the
/// default one), written in the insert.
pub async fn create_check_conversation_core(
    conn: &sea_orm::DatabaseConnection,
    checked_conversation_id: i32,
    folder_id: i32,
    agent_type: AgentType,
    agent_instance: Option<&AgentInstanceId>,
    title: Option<String>,
) -> Result<conversation::Model, AppCommandError> {
    ensure_instance_of(agent_type, agent_instance)?;
    let git_branch = match folder_service::get_folder_by_id(conn, folder_id)
        .await
        .map_err(AppCommandError::from)?
    {
        Some(folder) => detect_git_branch(&folder.path).await,
        None => None,
    };
    // Extensions' `conversation.create.before`, as for any conversation of
    // its own (plan §7.6): no lock a host API call could need is held here
    // (the assistant's dispatch calls it under its own `dispatch_lock`).
    // No origin: its `conversation.created` reads none from the row either.
    let ext_title = super::ext_workspace::new_conversation_title(
        agent_type,
        Some(folder_id),
        title.as_deref(),
        None,
    )
    .await;
    let title = super::ext_workspace::title_to_write(ext_title.as_ref(), title);
    let model = conversation_service::create_check(
        conn,
        checked_conversation_id,
        folder_id,
        agent_type,
        agent_instance,
        title,
        git_branch,
    )
    .await
    .map_err(AppCommandError::from)?;
    drop(ext_title);
    emit_conversation_created(model.id, None);
    Ok(model)
}

/// Result of [`create_chat_conversation_core`]: the new conversation id plus the
/// hidden chat folder backing it, so the frontend can drop the folder straight
/// into `allFolders` (resolving cwd / active-folder) without a refetch.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateChatConversationResult {
    pub conversation_id: i32,
    pub folder_id: i32,
    pub folder: FolderDetail,
}

/// Create a fresh dated scratch directory for a chat-mode conversation and
/// return its absolute path. Mirrors Codex's date-grouped session dirs:
/// `<data_dir>/chat-sessions/<YYYY-MM-DD>/<uuid>/`.
///
/// This is a pure filesystem operation — it writes NO database rows — so it can
/// run eagerly the moment the user picks "no-folder mode" (giving the ACP
/// connection a cwd to spawn in) without breaching the lazy-conversation
/// invariant. The row-creating [`create_chat_conversation_core`] later reuses
/// this directory via its `existing_dir` parameter, so the connection's cwd
/// never moves across the first send.
pub fn create_chat_dir_core(data_dir: &std::path::Path) -> Result<String, AppCommandError> {
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let unique = uuid::Uuid::new_v4().simple().to_string();
    let dir = data_dir.join("chat-sessions").join(date).join(unique);
    std::fs::create_dir_all(&dir).map_err(AppCommandError::io)?;
    Ok(dir.to_string_lossy().to_string())
}

/// Core logic for creating a folderless "chat mode" conversation. Mirrors
/// Codex's date-grouped session dirs: each chat conversation gets its own
/// scratch directory under `<data_dir>/chat-sessions/<YYYY-MM-DD>/<uuid>/` plus a
/// dedicated hidden chat folder (`folder.kind = 'chat'`) pointing at it, so the
/// NOT-NULL `folder_id` FK stays satisfied. Called lazily on first prompt send — never before — so
/// merely selecting "no-folder mode" writes nothing to the DB. Shared by the
/// Tauri command and the web handler.
///
/// `existing_dir`: when the frontend already eagerly created a scratch dir (to
/// connect ACP before sending), pass it here so this reuses it instead of
/// minting a second one — keeping the connection's cwd put across the lazy
/// create. `None` mints a fresh dir (the send-before-dir-ready fallback).
/// `create_dir_all` is idempotent, so re-ensuring an existing dir is harmless.
///
/// `agent_instance`: the account the conversation's connection runs on
/// (`None`: the default one), written in the insert.
///
/// Note: this broadcasts nothing to clients (callers such as personal agent
/// dispatch stamp additional metadata before broadcasting). Client-facing
/// callers must broadcast `emit_folder_upsert` before `emit_conversation_upsert`
/// (or use `commands::conversations::create_chat_conversation_and_broadcast_core`)
/// so peer clients have the hidden chat folder in `allFolders` before the
/// conversation arrives.
#[codeg_macros::boxed_async]
pub async fn create_chat_conversation_core(
    conn: &sea_orm::DatabaseConnection,
    data_dir: &std::path::Path,
    agent_type: AgentType,
    agent_instance: Option<&AgentInstanceId>,
    title: Option<String>,
    existing_dir: Option<&str>,
) -> Result<CreateChatConversationResult, AppCommandError> {
    create_chat_conversation_inner(
        conn,
        data_dir,
        agent_type,
        agent_instance,
        title,
        existing_dir,
        None,
    )
    .await
}

/// [`create_chat_conversation_core`] for the conversation a check of a
/// message ("is this right?") of a chat runs in: its own hidden chat folder,
/// the row nested under `checked_conversation_id` (see
/// [`conversation_service::create_check`]), on the account `agent_instance`.
pub async fn create_chat_check_conversation_core(
    conn: &sea_orm::DatabaseConnection,
    data_dir: &std::path::Path,
    checked_conversation_id: i32,
    agent_type: AgentType,
    agent_instance: Option<&AgentInstanceId>,
    title: Option<String>,
) -> Result<CreateChatConversationResult, AppCommandError> {
    create_chat_conversation_inner(
        conn,
        data_dir,
        agent_type,
        agent_instance,
        title,
        None,
        Some(checked_conversation_id),
    )
    .await
}

async fn create_chat_conversation_inner(
    conn: &sea_orm::DatabaseConnection,
    data_dir: &std::path::Path,
    agent_type: AgentType,
    agent_instance: Option<&AgentInstanceId>,
    title: Option<String>,
    existing_dir: Option<&str>,
    check_of: Option<i32>,
) -> Result<CreateChatConversationResult, AppCommandError> {
    // An account of another agent makes nothing, not even the hidden folder.
    ensure_instance_of(agent_type, agent_instance)?;
    // Extensions' `conversation.create.before` (plan §7.6), before anything
    // is made: a caller that goes away while the hook runs (a web request
    // dropped) leaves no hidden folder behind. No folder to show yet: the
    // chat's hidden one is made below. The title is read at the insert.
    // No origin, as its `conversation.created` (the row has none to read).
    let ext_title =
        super::ext_workspace::new_conversation_title(agent_type, None, title.as_deref(), None)
            .await;
    let path = match existing_dir {
        Some(dir) => {
            std::fs::create_dir_all(dir).map_err(AppCommandError::io)?;
            dir.to_string()
        }
        None => create_chat_dir_core(data_dir)?,
    };

    let folder = folder_service::add_chat_folder(conn, &path)
        .await
        .map_err(AppCommandError::from)?;

    // A fresh empty scratch dir has no git repo, so skip branch detection — this
    // also keeps the composer/top-bar branch pickers hidden in chat mode. No
    // transaction spans the folder + conversation inserts (the service calls take
    // a plain connection), so if the conversation insert fails, compensate by
    // soft-deleting the just-created hidden folder — otherwise it would linger as
    // an orphan (active, conversation-less, never reached by the delete path) and
    // pollute the active-folder scope.
    let title = super::ext_workspace::title_to_write(ext_title.as_ref(), title);
    let created = match check_of {
        Some(checked) => {
            conversation_service::create_check(
                conn,
                checked,
                folder.id,
                agent_type,
                agent_instance,
                title,
                None,
            )
            .await
        }
        None => {
            conversation_service::create_chat(
                conn,
                folder.id,
                agent_type,
                agent_instance,
                title,
                None,
            )
            .await
        }
    };
    let model =
        match created {
            Ok(model) => model,
            Err(create_err) => {
                if let Err(cleanup_err) = folder_service::remove_folder(conn, &folder.path).await {
                    tracing::error!(
                        target: "codeg_lib::commands::conversations",
                        "[conversations] failed to clean up orphan chat folder {} after conversation create error: {cleanup_err}",
                        folder.id
                    );
                }
                return Err(AppCommandError::from(create_err));
            }
        };
    drop(ext_title);
    emit_conversation_created(model.id, None);

    Ok(CreateChatConversationResult {
        conversation_id: model.id,
        folder_id: folder.id,
        folder,
    })
}

pub async fn detect_git_branch(path: &str) -> Option<String> {
    let output = crate::process::tokio_command("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(path)
        .output()
        .await
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if branch.is_empty() || branch == "HEAD" {
        return None;
    }
    Some(branch)
}

pub fn parse_error_to_app_error(error: ParseError) -> AppCommandError {
    match error {
        ParseError::ConversationNotFound(id) => {
            AppCommandError::not_found("Conversation not found").with_detail(id)
        }
        ParseError::InvalidData(message) => {
            AppCommandError::invalid_input("Invalid conversation data").with_detail(message)
        }
        ParseError::Io(err) => AppCommandError::io(err),
        ParseError::Json(err) => {
            AppCommandError::invalid_input("Failed to parse conversation file")
                .with_detail(err.to_string())
        }
        ParseError::Db(err) => AppCommandError::database_error("Database operation failed")
            .with_detail(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_folder};
    use codeg_protocol::agent::{AgentEvent, ItemId};

    /// Save `env_json` for `agent_type` the way the settings page does.
    async fn save_agent_env_json(
        db: &crate::db::AppDatabase,
        agent_type: AgentType,
        env_json: &str,
    ) {
        agent_setting_service::ensure_defaults(
            &db.conn,
            &[agent_setting_service::AgentDefaultInput {
                agent_type,
                registry_id: agent_type.to_string(),
                default_sort_order: 0,
            }],
        )
        .await
        .expect("seed agent setting");
        agent_setting_service::update_preferences(
            &db.conn,
            agent_type,
            true,
            Some(env_json.to_string()),
        )
        .await
        .expect("save env_json");
    }

    fn sync_test_emitter() -> (
        std::sync::Arc<crate::web::event_bridge::WebEventBroadcaster>,
        EventEmitter,
    ) {
        let broadcaster = std::sync::Arc::new(crate::web::event_bridge::WebEventBroadcaster::new());
        let emitter = EventEmitter::test_web_only(broadcaster.clone());
        (broadcaster, emitter)
    }

    // ──────────────────────────────────────────────────────────────────────
    // Delegation meta injection for historical reload. Parsers always emit
    // `ContentBlock::ToolUse { meta: None }`; without this helper, a
    // conversation reloaded from JSONL has no way to surface its
    // sub-agent children to the parent UI's read-only viewer.
    // ──────────────────────────────────────────────────────────────────────

    fn summary_child(id: i32, parent_tool_use_id: &str, status: &str) -> DbConversationSummary {
        let now = chrono::Utc::now();
        DbConversationSummary {
            id,
            folder_id: 1,
            title: None,
            title_locked: false,
            agent_type: AgentType::Codex,
            status: status.into(),
            kind: conversation::ConversationKind::Delegate,
            model: None,
            git_branch: None,
            external_id: None,
            message_count: 0,
            child_count: 0,
            created_at: now,
            updated_at: now,
            pinned_at: None,
            turn_ended_at: None,
            read_through_at: None,
            cut_off_at: None,
            turn_failed: false,
            background_work: Vec::new(),
            parent_id: Some(1),
            parent_tool_use_id: Some(parent_tool_use_id.into()),
            delegation_call_id: Some("call-1".into()),
            origin_cwd: None,
            assistant_id: None,
            source: None,
            assistant_name: None,
            bot_uid: None,
            agent_instance: None,
            tag_ids: Vec::new(),
        }
    }

    fn tool_use_turn(tool_use_id: Option<&str>, tool_name: &str) -> MessageTurn {
        tool_use_turn_with_input(tool_use_id, tool_name, None)
    }

    fn tool_use_turn_with_input(
        tool_use_id: Option<&str>,
        tool_name: &str,
        input_preview: Option<&str>,
    ) -> MessageTurn {
        MessageTurn {
            send_id: None,
            extension_appended: Vec::new(),
            id: "t1".into(),
            role: TurnRole::Assistant,
            blocks: vec![ContentBlock::ToolUse {
                tool_use_id: tool_use_id.map(String::from),
                tool_name: tool_name.into(),
                input_preview: input_preview.map(String::from),
                status: None,
                meta: None,
            }],
            timestamp: chrono::Utc::now(),
            usage: None,
            duration_ms: None,
            model: None,
            completed_at: None,
        agent_message_id: None,
        }
    }

    /// `prompts` answered prompts of the Hermes session "h", which cost 30
    /// tokens out: Hermes says so only of a session as a whole.
    fn write_hermes_session(home: &std::path::Path, prompts: usize) {
        let mut sql = r#"
            CREATE TABLE sessions (id TEXT PRIMARY KEY, source TEXT, model TEXT,
                model_config TEXT, parent_session_id TEXT, started_at REAL, ended_at REAL,
                end_reason TEXT, cwd TEXT, title TEXT, archived INTEGER DEFAULT 0,
                input_tokens INTEGER, output_tokens INTEGER, cache_read_tokens INTEGER,
                cache_write_tokens INTEGER);
            CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT,
                role TEXT, content TEXT, tool_call_id TEXT, tool_calls TEXT, tool_name TEXT,
                reasoning TEXT, reasoning_content TEXT, timestamp REAL, finish_reason TEXT,
                active INTEGER DEFAULT 1);
            INSERT INTO sessions (id, model, started_at, input_tokens, output_tokens)
                VALUES ('h', 'hermes-5', 1780980974.0, 7, 30);
            "#
        .to_owned();
        for prompt in 1..=prompts {
            for (role, at) in [("user", 0), ("assistant", 1)] {
                sql.push_str(&format!(
                    "INSERT INTO messages (session_id, role, content, timestamp) \
                     VALUES ('h', '{role}', '{role} {prompt}', {}.0);",
                    1_780_980_974 + prompt * 10 + at
                ));
            }
        }
        let url = format!("sqlite:{}?mode=rwc", home.join("state.db").display());
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime")
            .block_on(async {
                use sea_orm::ConnectionTrait;

                let conn = sea_orm::Database::connect(url).await.expect("a store");
                conn.execute_unprepared(&sql).await.expect("the session");
                conn.close().await.expect("close the store");
            });
    }

    /// Whatever became of the session since the conversation left it, and
    /// however many of the conversation's segments are on it.
    #[test]
    fn a_session_that_only_has_a_total_counts_it_once_on_a_turn_that_is_shown() {
        let home = tempfile::tempdir().expect("a temp dir");
        write_hermes_session(home.path(), 3);
        let dir = home.path().to_str().expect("UTF-8");
        let env = AgentEnv::with_overrides(&[("HERMES_HOME", dir)]);
        let events = crate::parsers::build_agent_parser(AgentType::Hermes, &env)
            .read_events("h", "s0")
            .expect("the items");
        let items: Vec<ItemId> = events
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => Some(item.id),
                _ => None,
            })
            .collect();
        assert_eq!(items.len(), 6, "three prompts and their answers");
        let (second, third) = (Some(&items[3]), Some(&items[5]));

        // The usage of each turn, of segments between two items of the session.
        let read = |segments: &[(Option<&ItemId>, Option<&ItemId>)]| {
            let last = segments.len() - 1;
            let segments = segments.iter().enumerate();
            let segments = segments.map(|(index, (after, until))| HistorySegment {
                label: segment_label((index > 0).then_some(index as i32)),
                kind: AgentType::Hermes,
                external_id: Some("h".into()),
                env: Some(env.clone()),
                stretch: Stretch {
                    first_label: (index > 0).then(|| "s0".to_owned()),
                    after: after.cloned(),
                    until: until.cloned(),
                },
                opened_at: None,
                is_current: index == last,
            });
            let fallback = SessionFallback {
                folder_path: None,
                created_at: Utc::now(),
            };
            let read = read_segments(segments.collect(), &fallback).expect("the segments");
            let whole = read.session_stats.and_then(|stats| stats.total_usage);
            assert_eq!(whole.map(|usage| usage.output_tokens), Some(30));
            let output = |turn: &MessageTurn| turn.usage.as_ref().map(|usage| usage.output_tokens);
            read.turns.iter().map(output).collect::<Vec<_>>()
        };
        // One more turn in a terminal since it was left.
        assert_eq!(read(&[(None, second)]), [None, None, None, Some(30)]);
        // The conversation came back to it: before the first message there,
        // and since.
        let answered = [None, None, None, None, None, Some(30)];
        assert_eq!(read(&[(None, third), (third, None)]), answered);
        assert_eq!(read(&[(None, second), (second, None)]), answered);
    }

    /// Codex names the model per session, not per turn.
    #[test]
    fn turns_keep_the_model_of_the_session_they_were_in() {
        let mut turns = vec![tool_use_turn(None, "read"); 3];
        turns[0].usage = Some(TurnUsage::default());
        turns[1].usage = Some(TurnUsage::default());
        turns[1].model = Some("named".into());
        name_model(&mut turns, Some("of-the-session"));
        let models: Vec<Option<&str>> = turns.iter().map(|turn| turn.model.as_deref()).collect();
        assert_eq!(models, [Some("of-the-session"), Some("named"), None]);
    }

    /// What a part of a session used is its own; the window is the session's.
    #[test]
    fn a_part_of_a_session_counts_what_its_turns_used() {
        let usage = |output_tokens| TurnUsage {
            output_tokens,
            ..TurnUsage::default()
        };
        let session = SessionStats {
            total_usage: Some(usage(30)),
            total_tokens: Some(30),
            total_duration_ms: 9_000,
            context_window_used_tokens: Some(500),
            context_window_max_tokens: Some(1_000),
            context_window_usage_percent: Some(50.0),
        };
        let mut turns = vec![tool_use_turn(None, "a"), tool_use_turn(None, "b")];
        turns[1].usage = Some(usage(4));
        turns[1].duration_ms = Some(1_000);

        let own = own_stats(&turns, Some(session.clone())).expect("stats");
        assert_eq!(own.total_usage, Some(usage(4)));
        assert_eq!((own.total_tokens, own.total_duration_ms), (Some(4), 1_000));
        assert_eq!(own.context_window_used_tokens, Some(500));

        let none = own_stats(&[], Some(session)).expect("the window is still known");
        assert_eq!((none.total_usage, none.total_tokens), (None, None));
        assert_eq!(none.total_duration_ms, 0);
        assert_eq!(none.context_window_max_tokens, Some(1_000));
    }

    /// An agent's store, as far as looking for a session goes.
    struct Listed(Vec<ConversationSummary>);

    impl AgentParser for Listed {
        fn list_conversations(&self) -> Result<Vec<ConversationSummary>, ParseError> {
            Ok(self.0.clone())
        }

        fn get_conversation(&self, id: &str) -> Result<ConversationDetail, ParseError> {
            Err(ParseError::ConversationNotFound(id.to_owned()))
        }
    }

    #[test]
    fn a_missing_session_is_looked_for_where_the_segment_begins() {
        let created_at = Utc::now() - chrono::Duration::hours(5);
        let opened_at = created_at + chrono::Duration::hours(2);
        let session = |id: &str, folder: &str, started_at: DateTime<Utc>| ConversationSummary {
            id: id.to_owned(),
            agent_type: AgentType::Gemini,
            folder_path: Some(folder.to_owned()),
            folder_name: None,
            title: None,
            started_at,
            ended_at: None,
            message_count: 1,
            model: None,
            git_branch: None,
            parent_id: None,
            parent_tool_use_id: None,
            delegation_call_id: None,
        };
        let secs = chrono::Duration::seconds;
        let fallback = SessionFallback {
            folder_path: Some("/work/app".to_owned()),
            created_at,
        };
        let mut store = Listed(vec![
            session("first", "/work/app", created_at - secs(4)),
            session("before-the-move", "/work/app", opened_at - secs(30)),
            session("just-before", "/work/app", opened_at - chrono::Duration::milliseconds(500)),
            session("elsewhere", "/work/other", opened_at + secs(1)),
            session("opened", "/work/app", opened_at + secs(20)),
            session("much-later", "/work/app", opened_at + secs(900)),
        ]);
        let gemini = AgentType::Gemini;
        let found = |store: &Listed, at| fallback.find(store, gemini, at);
        assert_eq!(found(&store, None).as_deref(), Some("first"));
        assert_eq!(found(&store, Some(opened_at)).as_deref(), Some("opened"));
        // Another agent's sessions are found by their id or not at all.
        assert_eq!(fallback.find(&store, AgentType::Codex, None), None);

        // Of two it could be, neither is taken.
        let other = session("beside", "/work/app", opened_at + secs(60));
        store.0.push(other);
        assert_eq!(found(&store, Some(opened_at)), None);
    }

    fn first_block_meta(turn: &MessageTurn) -> Option<&serde_json::Value> {
        turn.blocks.first().and_then(|b| match b {
            ContentBlock::ToolUse { meta, .. } => meta.as_ref(),
            _ => None,
        })
    }

    fn approval_record(tool_call_id: &str, option_kind: &str) -> ToolApprovalInfo {
        ToolApprovalInfo {
            tool_call_id: tool_call_id.into(),
            option_kind: option_kind.into(),
            option_name: "Always Allow".into(),
            origin: "chat_channel".into(),
            decided_at: chrono::DateTime::parse_from_rfc3339("2026-10-22T09:41:12Z")
                .unwrap()
                .with_timezone(&chrono::Utc),
        }
    }

    #[test]
    fn inject_tool_approvals_stamps_the_matching_call() {
        let mut turns = vec![
            tool_use_turn(Some("tu-1"), "Bash"),
            tool_use_turn(Some("tu-2"), "Bash"),
            tool_use_turn(None, "Bash"),
        ];
        inject_tool_approvals(&mut turns, &[approval_record("tu-1", "allow_always")]);
        let meta = first_block_meta(&turns[0]).expect("stamped");
        assert_eq!(
            meta[APPROVAL_META_KEY],
            serde_json::json!({
                "option_kind": "allow_always",
                "option_name": "Always Allow",
                "origin": "chat_channel",
                "decided_at": "2026-10-22T09:41:12Z",
            })
        );
        assert!(first_block_meta(&turns[1]).is_none(), "no record, no stamp");
        assert!(first_block_meta(&turns[2]).is_none());
    }

    #[test]
    fn inject_tool_approvals_merges_into_existing_meta() {
        let mut turns = vec![tool_use_turn(
            Some("tu-1"),
            "mcp__codeg-mcp__delegate_to_agent",
        )];
        inject_delegation_meta(&mut turns, &[summary_child(42, "tu-1", "completed")]);
        inject_tool_approvals(&mut turns, &[approval_record("tu-1", "allow_once")]);
        let meta = first_block_meta(&turns[0]).expect("meta");
        assert_eq!(meta["codeg.delegation"]["child_conversation_id"], 42);
        assert_eq!(meta[APPROVAL_META_KEY]["option_kind"], "allow_once");
    }

    #[test]
    fn inject_delegation_meta_populates_completed_child() {
        let mut turns = vec![tool_use_turn(
            Some("tu-1"),
            "mcp__codeg-mcp__delegate_to_agent",
        )];
        let children = vec![summary_child(42, "tu-1", "completed")];
        inject_delegation_meta(&mut turns, &children);
        let meta = first_block_meta(&turns[0]).expect("meta should be set");
        let inner = meta.get("codeg.delegation").expect("codeg.delegation key");
        assert_eq!(inner["status"], "completed");
        assert_eq!(inner["child_conversation_id"], 42);
        assert!(
            inner.get("error_code").is_none(),
            "completed has no error_code"
        );
    }

    /// opencode 2.x wraps the MCP call in its `execute` tool — the persisted
    /// block's title is `execute` and the real invocation lives in a JS `code`
    /// string. Replay binds it by the same predicate the live path registers
    /// with, so a refreshed card keeps its status mapping and 查看会话.
    #[test]
    fn inject_delegation_meta_binds_an_opencode_execute_call() {
        let code = r#"await tools["codeg-mcp"].delegate_to_agent({ agent_type: "codex", task: `t` })"#;
        let mut turns = vec![tool_use_turn_with_input(
            Some("tu-exec-1"),
            "execute",
            Some(&serde_json::json!({ "code": code }).to_string()),
        )];
        inject_delegation_meta(&mut turns, &[summary_child(42, "tu-exec-1", "completed")]);
        let inner = first_block_meta(&turns[0])
            .and_then(|m| m.get("codeg.delegation").cloned())
            .expect("execute card should be bound");
        assert_eq!(inner["status"], "completed");
        assert_eq!(inner["child_conversation_id"], 42);
        assert_eq!(inner["agent_type"], "codex");
    }

    /// The binding fallback is the shared closure, not the tool-name branch:
    /// an `execute` block whose tool_use_id never meets the child row still
    /// binds through the task id echoed on its own result.
    #[test]
    fn inject_delegation_meta_binds_an_execute_call_by_its_task_id() {
        let code = r#"tools["codeg-mcp"].delegate_to_agent({ agent_type: "zcode", task: `t` })"#;
        let mut turns = vec![
            tool_use_turn_with_input(
                Some("call_exec_2"),
                "execute",
                Some(&serde_json::json!({ "code": code }).to_string()),
            ),
            tool_result_turn(
                "call_exec_2",
                "Delegation successful. task_id=8ff4c14c-740c-4482-b758-8f2091f97063.",
            ),
        ];
        let mut child = summary_child(7, "exec-unmatched-id", "completed");
        child.delegation_call_id = Some("8ff4c14c-740c-4482-b758-8f2091f97063".into());

        inject_delegation_meta(&mut turns, &[child]);

        let inner = first_block_meta(&turns[0])
            .and_then(|m| m.get("codeg.delegation").cloned())
            .expect("execute card should bind via task id");
        assert_eq!(inner["child_conversation_id"], 7);
    }

    /// The code-mode shape counts only on opencode's `execute` tool: another
    /// tool's `code` argument shaped like the call stays unbound, as it never
    /// registered live.
    #[test]
    fn inject_delegation_meta_does_not_bind_another_tools_code_argument() {
        let code = r#"await tools["codeg-mcp"].delegate_to_agent({ agent_type: "codex", task: `t` })"#;
        let mut turns = vec![tool_use_turn_with_input(
            Some("browser-1"),
            "mcp__playwright__browser_run_code",
            Some(&serde_json::json!({ "code": code }).to_string()),
        )];
        inject_delegation_meta(&mut turns, &[summary_child(42, "browser-1", "completed")]);
        assert!(first_block_meta(&turns[0]).is_none());
    }

    /// The shape gate cuts both ways: an `execute` block whose code is not a
    /// delegation must stay unbound.
    #[test]
    fn inject_delegation_meta_does_not_bind_an_unrelated_execute_call() {
        let mut turns = vec![tool_use_turn_with_input(
            Some("tu-exec-3"),
            "execute",
            Some(r#"{"code":"const x = 1"}"#),
        )];
        inject_delegation_meta(&mut turns, &[summary_child(42, "tu-exec-3", "completed")]);
        assert!(
            first_block_meta(&turns[0]).is_none(),
            "a non-delegation execute call must not be bound"
        );
    }

    /// A reloaded card of an assistant delegation draws the assistant from the
    /// child row: its id, and its name as the task started.
    #[test]
    fn inject_delegation_meta_carries_the_assistant_off_the_child_row() {
        let mut turns = vec![tool_use_turn(
            Some("tu-a"),
            "mcp__codeg-mcp__delegate_to_agent",
        )];
        let mut child = summary_child(43, "tu-a", "completed");
        child.assistant_id = Some(3);
        child.assistant_name = Some("Reviewer".into());
        inject_delegation_meta(&mut turns, &[child]);
        let inner = first_block_meta(&turns[0])
            .and_then(|m| m.get("codeg.delegation").cloned())
            .expect("meta should be set");
        assert_eq!(inner["assistant_id"], 3);
        assert_eq!(inner["assistant_name"], "Reviewer");
        assert_eq!(inner["agent_type"], "codex");

        // An agent delegation's meta carries no assistant keys at all.
        let mut turns = vec![tool_use_turn(
            Some("tu-b"),
            "mcp__codeg-mcp__delegate_to_agent",
        )];
        inject_delegation_meta(&mut turns, &[summary_child(44, "tu-b", "completed")]);
        let inner = first_block_meta(&turns[0])
            .and_then(|m| m.get("codeg.delegation").cloned())
            .unwrap();
        assert!(inner.get("assistant_id").is_none());
        assert!(inner.get("assistant_name").is_none());

        // One run as an owner's assistant: by its uid, its name with it.
        let mut turns = vec![tool_use_turn(
            Some("tu-c"),
            "mcp__codeg-mcp__delegate_to_agent",
        )];
        let mut child = summary_child(45, "tu-c", "completed");
        child.bot_uid = Some("0123456789abcdef0123456789abcdef".into());
        child.assistant_name = Some("研发".into());
        inject_delegation_meta(&mut turns, &[child]);
        let inner = first_block_meta(&turns[0])
            .and_then(|m| m.get("codeg.delegation").cloned())
            .unwrap();
        assert!(inner.get("assistant_id").is_none());
        assert_eq!(inner["bot_uid"], "0123456789abcdef0123456789abcdef");
        assert_eq!(inner["assistant_name"], "研发");
    }

    fn tool_result_turn(tool_use_id: &str, output: &str) -> MessageTurn {
        MessageTurn {
            send_id: None,
            extension_appended: Vec::new(),
            id: "t2".into(),
            // Tool results are folded into the assistant turn that owns them.
            role: TurnRole::Assistant,
            blocks: vec![ContentBlock::ToolResult {
                tool_use_id: Some(tool_use_id.into()),
                output_preview: Some(output.into()),
                is_error: false,
                agent_stats: None,
                images: Vec::new(),
                exit_code: None,
            }],
            timestamp: chrono::Utc::now(),
            usage: None,
            duration_ms: None,
            model: None,
            completed_at: None,
        agent_message_id: None,
        }
    }

    /// codex's rollout names the call `call_<id>` while the broker recorded the
    /// ACP-side `exec-<uuid>` — the two never meet, so the card lost its
    /// `child_conversation_id` (and the "查看会话" affordance) entirely. The
    /// broker's task id, echoed in the ack the model received, is the bridge.
    #[test]
    fn inject_delegation_meta_falls_back_to_the_task_id() {
        let mut turns = vec![
            tool_use_turn(Some("call_73UFK2"), "mcp__codeg_mcp__delegate_to_agent"),
            tool_result_turn(
                "call_73UFK2",
                "Delegation successful. task_id=8ff4c14c-740c-4482-b758-8f2091f97063. \
                 Call get_delegation_status with this id in the task_ids array.",
            ),
        ];
        let mut child = summary_child(2890, "exec-0fb6db94-3042-4cc4-b492-2edd1804c1fa", "completed");
        child.delegation_call_id = Some("8ff4c14c-740c-4482-b758-8f2091f97063".into());

        inject_delegation_meta(&mut turns, &[child]);

        let inner = first_block_meta(&turns[0])
            .and_then(|m| m.get("codeg.delegation").cloned())
            .expect("meta should be set");
        assert_eq!(inner["child_conversation_id"], 2890);
    }

    #[test]
    fn inject_delegation_meta_does_not_bind_a_foreign_task_id() {
        let mut turns = vec![
            tool_use_turn(Some("call_a"), "delegate_to_agent"),
            tool_result_turn("call_a", "Delegation successful. task_id=aaaa."),
        ];
        let mut child = summary_child(1, "exec-zzz", "completed");
        child.delegation_call_id = Some("bbbb".into());

        inject_delegation_meta(&mut turns, &[child]);

        assert!(
            first_block_meta(&turns[0]).is_none(),
            "a different task's child must not be bound"
        );
    }

    /// `resume_delegation` names its task in its own ARGUMENTS, and owns no
    /// `parent_tool_use_id` (it re-binds to the original delegate call's id,
    /// which lives in an earlier block). Without this injection the resumed
    /// card would be stuck on the `running` its ack reported, because the
    /// child's real outcome only ever landed on the DB row.
    #[test]
    fn inject_delegation_meta_binds_a_resume_call_by_its_task_id_argument() {
        let mut turns = vec![tool_use_turn_with_input(
            Some("tu-resume"),
            "mcp__codeg-mcp__resume_delegation",
            Some(r#"{"task_id":"b0858712-9257","reason":"the app was killed"}"#),
        )];
        let mut child = summary_child(9, "tu-original-delegate", "completed");
        child.delegation_call_id = Some("b0858712-9257".into());
        child.title = Some("Build the /test4 sandbox page".into());

        inject_delegation_meta(&mut turns, &[child]);

        let inner = first_block_meta(&turns[0])
            .and_then(|m| m.get("codeg.delegation").cloned())
            .expect("meta should be set");
        // The CHILD's real status, not the `running` the resume ack froze.
        assert_eq!(inner["status"], "completed");
        assert_eq!(inner["child_conversation_id"], 9);
        assert_eq!(inner["task_id"], "b0858712-9257");
        assert_eq!(inner["agent_type"], "codex");
        assert_eq!(inner["task_preview"], "Build the /test4 sandbox page");
    }

    #[test]
    fn inject_delegation_meta_does_not_bind_a_resume_call_to_a_foreign_task() {
        let mut turns = vec![tool_use_turn_with_input(
            Some("tu-resume"),
            "resume_delegation",
            Some(r#"{"task_id":"aaaa"}"#),
        )];
        let mut child = summary_child(9, "tu-x", "completed");
        child.delegation_call_id = Some("bbbb".into());

        inject_delegation_meta(&mut turns, &[child]);

        assert!(
            first_block_meta(&turns[0]).is_none(),
            "a different task's child must not be bound to this resume"
        );
    }

    #[test]
    fn parse_resume_task_id_reads_the_argument_object() {
        assert_eq!(
            parse_resume_task_id(r#"{"task_id":"abc-123","reason":"crashed"}"#).as_deref(),
            Some("abc-123")
        );
        assert_eq!(parse_resume_task_id(r#"{"task_id":"  "}"#), None);
        assert_eq!(parse_resume_task_id(r#"{"reason":"crashed"}"#), None);
        assert_eq!(parse_resume_task_id("not json"), None);
    }

    /// Hosts don't all persist the bare argument object, and a preview is
    /// allowed to be cut off. Every shape here reaches `inject_delegation_meta`
    /// in practice, and each one that fails to yield an id leaves the reloaded
    /// resume card frozen on its own ack with no task text.
    #[test]
    fn parse_resume_task_id_peels_host_wrappers_and_survives_truncation() {
        // CodeBuddy's DeferExecuteTool wrapper — `parsers::codebuddy` leaves
        // `params` on `input_preview` on purpose, for readers to peel.
        assert_eq!(
            parse_resume_task_id(
                r#"{"toolName":"mcp__codeg-mcp__resume_delegation","params":{"task_id":"abc-123"}}"#
            )
            .as_deref(),
            Some("abc-123")
        );
        // Antigravity's `{"arguments": {...}}`.
        assert_eq!(
            parse_resume_task_id(r#"{"arguments":{"task_id":"abc-123","reason":"x"}}"#).as_deref(),
            Some("abc-123")
        );
        // Cursor's `{providerIdentifier, toolName, args}`.
        assert_eq!(
            parse_resume_task_id(
                r#"{"providerIdentifier":"codeg-mcp","toolName":"resume_delegation","args":{"task_id":"abc-123"}}"#
            )
            .as_deref(),
            Some("abc-123")
        );
        // …and the same wrapper with the arguments stringified.
        assert_eq!(
            parse_resume_task_id(r#"{"arguments":"{\"task_id\":\"abc-123\"}"}"#).as_deref(),
            Some("abc-123")
        );
        // A long `reason` pushes past the parsers' preview cap, so the JSON
        // never closes — but the id, written first, survived.
        assert_eq!(
            parse_resume_task_id(r#"{"task_id":"abc-123","reason":"the app was ki"#).as_deref(),
            Some("abc-123")
        );
        // A wrapper key present but carrying something unreadable must not
        // shadow a usable top-level id.
        assert_eq!(
            parse_resume_task_id(r#"{"params":"not json","task_id":"abc-123"}"#).as_deref(),
            Some("abc-123")
        );
    }

    #[test]
    fn parse_delegate_task_id_reads_both_ack_shapes() {
        assert_eq!(
            parse_delegate_task_id("Delegation successful. task_id=8ff4c14c-740c. Call …")
                .as_deref(),
            Some("8ff4c14c-740c")
        );
        assert_eq!(
            parse_delegate_task_id(r#"{"task_id":"abc-123","status":"running"}"#).as_deref(),
            Some("abc-123")
        );
        assert_eq!(parse_delegate_task_id("no id here"), None);
        assert_eq!(parse_delegate_task_id("task_id="), None);
    }

    #[test]
    fn inject_delegation_meta_maps_in_progress_to_running() {
        let mut turns = vec![tool_use_turn(Some("tu-1"), "delegate_to_agent")];
        let children = vec![summary_child(7, "tu-1", "in_progress")];
        inject_delegation_meta(&mut turns, &children);
        let inner = first_block_meta(&turns[0])
            .unwrap()
            .get("codeg.delegation")
            .unwrap();
        assert_eq!(inner["status"], "running");
        assert_eq!(inner["child_conversation_id"], 7);
    }

    #[test]
    fn inject_delegation_meta_maps_pending_review_to_completed() {
        // `pending_review` is the DB status written after a successful
        // `TurnComplete { stop_reason: "end_turn" }` (see acp/lifecycle.rs).
        // The live broker maps that same child outcome to delegation meta
        // `status: "completed"` (see broker.rs Ok arm). Historical reload
        // must agree, otherwise a finished sub-agent shows a stale
        // "running" badge until the user reloads again.
        let mut turns = vec![tool_use_turn(Some("tu-1"), "delegate_to_agent")];
        let children = vec![summary_child(11, "tu-1", "pending_review")];
        inject_delegation_meta(&mut turns, &children);
        let inner = first_block_meta(&turns[0])
            .unwrap()
            .get("codeg.delegation")
            .unwrap();
        assert_eq!(inner["status"], "completed");
        assert_eq!(inner["child_conversation_id"], 11);
    }

    #[test]
    fn inject_delegation_meta_maps_cancelled_to_failed_without_error_code() {
        // `Cancelled` covers both user-cancel and turn-failure outcomes
        // (refusal, max_tokens, max_turn_requests, empty, unknown — see
        // acp/lifecycle.rs TurnComplete branch). The DB does not persist
        // the broker's distinct `error_code` per failure mode, so a
        // hard-coded `"canceled"` would mislabel every non-cancel failure
        // as user-cancel. Emit `failed` without a code instead.
        let mut turns = vec![tool_use_turn(Some("tu-1"), "delegate_to_agent")];
        let children = vec![summary_child(9, "tu-1", "cancelled")];
        inject_delegation_meta(&mut turns, &children);
        let inner = first_block_meta(&turns[0])
            .unwrap()
            .get("codeg.delegation")
            .unwrap();
        assert_eq!(inner["status"], "failed");
        assert!(
            inner.get("error_code").is_none(),
            "DB cannot distinguish cancel from other failures, must not claim 'canceled'"
        );
    }

    #[test]
    fn inject_delegation_meta_skips_non_delegation_tool_calls() {
        let mut turns = vec![tool_use_turn(Some("tu-1"), "bash")];
        let children = vec![summary_child(42, "tu-1", "completed")];
        inject_delegation_meta(&mut turns, &children);
        assert!(
            first_block_meta(&turns[0]).is_none(),
            "non-delegation tool_name must not get meta even on tool_use_id match"
        );
    }

    #[test]
    fn inject_delegation_meta_skips_blocks_without_tool_use_id() {
        let mut turns = vec![tool_use_turn(None, "delegate_to_agent")];
        let children = vec![summary_child(42, "tu-1", "completed")];
        inject_delegation_meta(&mut turns, &children);
        assert!(first_block_meta(&turns[0]).is_none());
    }

    #[test]
    fn inject_delegation_meta_preserves_live_broker_meta() {
        // Defensive: even though parsers always emit `meta: None`, a future
        // snapshot path could carry a live broker write. Don't clobber it.
        let pre_existing = serde_json::json!({ "codeg.delegation": { "status": "running", "child_conversation_id": 999 } });
        let mut turns = vec![MessageTurn {
            send_id: None,
            extension_appended: Vec::new(),
            id: "t1".into(),
            role: TurnRole::Assistant,
            blocks: vec![ContentBlock::ToolUse {
                tool_use_id: Some("tu-1".into()),
                tool_name: "delegate_to_agent".into(),
                input_preview: None,
                status: None,
                meta: Some(pre_existing.clone()),
            }],
            timestamp: chrono::Utc::now(),
            usage: None,
            duration_ms: None,
            model: None,
            completed_at: None,
        agent_message_id: None,
        }];
        let children = vec![summary_child(42, "tu-1", "completed")];
        inject_delegation_meta(&mut turns, &children);
        // The 999 (broker-written) survives — DB-derived 42 is not used here.
        let inner = first_block_meta(&turns[0])
            .unwrap()
            .get("codeg.delegation")
            .unwrap();
        assert_eq!(inner["child_conversation_id"], 999);
        assert_eq!(inner["status"], "running");
    }

    #[test]
    fn inject_delegation_meta_no_op_when_children_empty() {
        let mut turns = vec![tool_use_turn(Some("tu-1"), "delegate_to_agent")];
        inject_delegation_meta(&mut turns, &[]);
        assert!(first_block_meta(&turns[0]).is_none());
    }

    #[test]
    fn inject_delegation_meta_unmatched_tool_use_id_left_alone() {
        let mut turns = vec![tool_use_turn(Some("tu-other"), "delegate_to_agent")];
        let children = vec![summary_child(42, "tu-1", "completed")];
        inject_delegation_meta(&mut turns, &children);
        assert!(first_block_meta(&turns[0]).is_none());
    }

    #[tokio::test]
    async fn get_folder_conversation_core_injects_meta_for_real_child() {
        // Seed a parent and a delegation child; the parent has no external_id
        // (no JSONL on disk), so `turns` returns empty — but we still want to
        // exercise the children-fetch + injection short-circuit cleanly.
        // The richer end-to-end (with parser turns) is covered by the unit
        // tests above; here we just verify the wiring inside the _core fn
        // doesn't error on the join path.
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/codeg-inject-test").await;
        let parent_id = create_conversation_core(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some("parent".into()),
        )
        .await
        .expect("parent");
        // Attach a child to this parent via the delegation-link path.
        let link = crate::acp::delegation::link::DelegationLink {
            parent_conversation_id: parent_id,
            parent_tool_use_id: "tu-historical".into(),
            delegation_call_id: "call-historical".into(),
            assistant: None,
            agent_instance: None,
        };
        conversation_service::create_with_delegation(
            &db.conn,
            folder_id,
            AgentType::Codex,
            Some("child".into()),
            None,
            Some(link),
        )
        .await
        .expect("child");
        // Parent has no external_id → no JSONL → no turns to inject into.
        // The call must still succeed without error.
        let (detail, _parsed_title) = get_folder_conversation_core(&db.conn, parent_id)
            .await
            .expect("load");
        assert_eq!(detail.summary.id, parent_id);
        assert!(detail.turns.is_empty());
    }

    #[tokio::test]
    async fn create_conversation_core_happy_path() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/codeg-conv-test-1").await;
        let id = create_conversation_core(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some("hello".into()),
        )
        .await
        .expect("create");
        assert!(id > 0, "expected positive conversation id, got {id}");

        let summary = conversation_service::get_by_id(&db.conn, id)
            .await
            .expect("read back");
        assert_eq!(summary.folder_id, folder_id);
        assert_eq!(summary.agent_type, AgentType::ClaudeCode);
    }

    /// The account a new conversation's connection runs on is in the row
    /// from its insert; one of another agent is refused and writes nothing.
    #[tokio::test]
    async fn create_conversation_core_on_writes_the_account_with_the_row() {
        use sea_orm::EntityTrait;
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/codeg-conv-on-instance").await;
        let work: AgentInstanceId = "codex@work".parse().unwrap();
        let column = |id: i32| {
            let conn = db.conn.clone();
            async move {
                conversation::Entity::find_by_id(id)
                    .one(&conn)
                    .await
                    .expect("read")
                    .expect("row")
                    .agent_instance
            }
        };

        let on_work = create_conversation_core_on(
            &db.conn,
            folder_id,
            AgentType::Codex,
            Some(&work),
            None,
            None,
        )
        .await
        .expect("create on work");
        assert_eq!(column(on_work).await.as_deref(), Some("codex@work"));
        let on_default =
            create_conversation_core_on(&db.conn, folder_id, AgentType::Codex, None, None, None)
                .await
                .expect("create on default");
        assert_eq!(column(on_default).await, None);

        let refused = create_conversation_core_on(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some(&work),
            None,
            None,
        )
        .await
        .expect_err("an account of another agent");
        assert!(matches!(
            refused.code,
            crate::app_error::AppErrorCode::InvalidInput
        ));
        assert_eq!(
            conversation::Entity::find()
                .all(&db.conn)
                .await
                .expect("list")
                .len(),
            2
        );
    }

    /// The creators an assistant's dispatch uses besides the plain one — a
    /// check, a chat, a chat's check — write its account in the insert too,
    /// so an extension prompting the row the moment it hears of it finds the
    /// account there. One of another agent makes nothing, not even a chat's
    /// hidden folder.
    #[tokio::test]
    async fn check_and_chat_conversations_are_written_with_their_account() {
        use crate::db::entities::folder;
        use sea_orm::EntityTrait;
        let db = fresh_in_memory_db().await;
        let data_dir = tempfile::tempdir().expect("tempdir");
        let folder_id = seed_folder(&db, "/tmp/codeg-conv-check-on-instance").await;
        let work: AgentInstanceId = "codex@work".parse().unwrap();
        let column = |id: i32| {
            let conn = db.conn.clone();
            async move {
                conversation::Entity::find_by_id(id)
                    .one(&conn)
                    .await
                    .expect("read")
                    .expect("row")
                    .agent_instance
            }
        };
        let main = create_conversation_core(&db.conn, folder_id, AgentType::Codex, None)
            .await
            .expect("main");

        let check = create_check_conversation_core(
            &db.conn,
            main,
            folder_id,
            AgentType::Codex,
            Some(&work),
            None,
        )
        .await
        .expect("check");
        assert_eq!(check.agent_instance.as_deref(), Some("codex@work"));
        let chat = create_chat_conversation_core(
            &db.conn,
            data_dir.path(),
            AgentType::Codex,
            Some(&work),
            None,
            None,
        )
        .await
        .expect("chat");
        assert_eq!(column(chat.conversation_id).await.as_deref(), Some("codex@work"));
        let chat_check = create_chat_check_conversation_core(
            &db.conn,
            data_dir.path(),
            main,
            AgentType::Codex,
            Some(&work),
            None,
        )
        .await
        .expect("chat check");
        assert_eq!(
            column(chat_check.conversation_id).await.as_deref(),
            Some("codex@work")
        );
        let plain = create_chat_conversation_core(
            &db.conn,
            data_dir.path(),
            AgentType::Codex,
            None,
            None,
            None,
        )
        .await
        .expect("plain chat");
        assert_eq!(column(plain.conversation_id).await, None);

        let folders = || {
            let conn = db.conn.clone();
            async move { folder::Entity::find().all(&conn).await.expect("folders").len() }
        };
        let before = folders().await;
        assert!(create_chat_conversation_core(
            &db.conn,
            data_dir.path(),
            AgentType::ClaudeCode,
            Some(&work),
            None,
            None,
        )
        .await
        .is_err());
        assert!(create_check_conversation_core(
            &db.conn,
            main,
            folder_id,
            AgentType::ClaudeCode,
            Some(&work),
            None,
        )
        .await
        .is_err());
        assert_eq!(folders().await, before);
    }

    #[tokio::test]
    async fn create_conversation_core_non_git_path_yields_no_branch() {
        let db = fresh_in_memory_db().await;
        // Use a tempdir that's guaranteed not a git repo (no .git).
        let temp = tempfile::tempdir().expect("tempdir");
        let folder_id = seed_folder(&db, &temp.path().to_string_lossy()).await;
        let id = create_conversation_core(&db.conn, folder_id, AgentType::Codex, None)
            .await
            .expect("create succeeds even without git");
        let summary = conversation_service::get_by_id(&db.conn, id)
            .await
            .expect("read back");
        assert!(
            summary.git_branch.is_none(),
            "non-git path should produce no branch, got: {:?}",
            summary.git_branch
        );
    }

    #[tokio::test]
    async fn create_conversation_core_missing_folder_still_creates() {
        // FK on folder_id is not enforced (no FK constraint in schema/PRAGMA),
        // so creating a conversation against an unknown folder_id should not
        // panic. detect_git_branch is skipped because folder lookup returns None.
        let db = fresh_in_memory_db().await;
        let result = create_conversation_core(&db.conn, 999_999, AgentType::Gemini, None).await;
        // Behavior contract: either success (current FK-loose behavior) or a
        // database error — never panic. Accept both.
        match result {
            Ok(id) => assert!(id > 0),
            Err(err) => {
                let msg = format!("{err:?}");
                assert!(
                    msg.to_lowercase().contains("foreign")
                        || msg.to_lowercase().contains("constraint")
                        || msg.to_lowercase().contains("999999"),
                    "unexpected error shape: {msg}"
                );
            }
        }
    }

    #[tokio::test]
    async fn create_chat_dir_core_creates_dated_dir_without_db_rows() {
        let data_dir = tempfile::tempdir().expect("tempdir");
        let path = create_chat_dir_core(data_dir.path()).expect("create chat dir");

        assert!(std::path::Path::new(&path).is_dir(), "scratch dir exists");
        assert!(
            path.starts_with(&*data_dir.path().to_string_lossy()),
            "under data dir: {path}"
        );
        assert!(
            path.contains("chat-sessions"),
            "date-grouped under chat-sessions: {path}"
        );
        // Two calls mint distinct directories (uuid segment).
        let other = create_chat_dir_core(data_dir.path()).expect("second chat dir");
        assert_ne!(path, other, "each prepare gets its own dir");
    }

    #[tokio::test]
    async fn create_chat_conversation_core_reuses_existing_dir() {
        let db = fresh_in_memory_db().await;
        let data_dir = tempfile::tempdir().expect("tempdir");
        // Eager step: mint the scratch dir first (as the frontend does on select).
        let prepared = create_chat_dir_core(data_dir.path()).expect("prepare dir");

        let result = create_chat_conversation_core(
            &db.conn,
            data_dir.path(),
            AgentType::ClaudeCode,
            None,
            None,
            Some(prepared.as_str()),
        )
        .await
        .expect("create chat conversation reusing dir");

        // The conversation's hidden folder points at the SAME pre-created dir —
        // no second directory was minted, so the ACP cwd never moved.
        assert_eq!(
            result.folder.path, prepared,
            "reuses the eagerly-created scratch dir"
        );

        // Exactly one uuid dir exists under that date bucket.
        let date_dir = std::path::Path::new(&prepared)
            .parent()
            .expect("date dir")
            .to_path_buf();
        let count = std::fs::read_dir(&date_dir)
            .expect("read date dir")
            .filter_map(Result::ok)
            .filter(|e| e.path().is_dir())
            .count();
        assert_eq!(count, 1, "no duplicate scratch dir created");
    }

    /// A reopened conversation gets back the approvals its live run showed:
    /// the kept record is stamped onto the transcript's tool call.
    #[tokio::test]
    async fn a_reopened_conversation_carries_its_tool_approvals() {
        let config_dir = tempfile::tempdir().expect("tempdir");
        let project = config_dir.path().join("projects").join("-approvals-proj");
        std::fs::create_dir_all(&project).expect("project dir");
        let session_id = "6b1e2f30-4c5d-4e6f-8a7b-9c0d1e2f3a4b";
        std::fs::write(
            project.join(format!("{session_id}.jsonl")),
            [
                r#"{"type":"user","timestamp":"2026-10-22T09:40:00.000Z","uuid":"u1","cwd":"/tmp/codeg-approvals-proj","message":{"role":"user","content":[{"type":"text","text":"commit it"}]}}"#,
                r#"{"type":"assistant","timestamp":"2026-10-22T09:40:05.000Z","uuid":"a1","parentUuid":"u1","message":{"id":"msg_01","role":"assistant","model":"claude-opus-5","content":[{"type":"tool_use","id":"toolu_commit","name":"Bash","input":{"command":"git commit -am wip"}}]}}"#,
                r#"{"type":"user","timestamp":"2026-10-22T09:41:20.000Z","uuid":"u2","parentUuid":"a1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_commit","content":"[main 1a2b3c4] wip"}]}}"#,
            ]
            .join("\n"),
        )
        .expect("write transcript");

        let db = fresh_in_memory_db().await;
        save_agent_env_json(
            &db,
            AgentType::ClaudeCode,
            &serde_json::json!({ "CLAUDE_CONFIG_DIR": config_dir.path() }).to_string(),
        )
        .await;
        let folder_id = seed_folder(&db, "/tmp/codeg-approvals-proj").await;
        let conversation_id = create_conversation_core(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some("approvals".into()),
        )
        .await
        .expect("create conversation");
        conversation_service::bind_external_id(&db.conn, conversation_id, session_id, &[])
            .await
            .expect("bind session");
        tool_approval_service::record(
            &db.conn,
            conversation_id,
            &approval_record("toolu_commit", "allow_always"),
        )
        .await
        .expect("record approval");

        let (detail, _) = get_folder_conversation_core(&db.conn, conversation_id)
            .await
            .expect("open conversation");
        let stamp = detail
            .turns
            .iter()
            .flat_map(|t| t.blocks.iter())
            .find_map(|b| match b {
                ContentBlock::ToolUse {
                    tool_use_id: Some(id),
                    meta: Some(meta),
                    ..
                } if id == "toolu_commit" => meta.get(APPROVAL_META_KEY).cloned(),
                _ => None,
            })
            .expect("the commit carries its approval");
        assert_eq!(stamp["option_kind"], "allow_always");
        assert_eq!(stamp["origin"], "chat_channel");
    }

    #[tokio::test]
    async fn get_folder_conversation_core_missing_id_errors() {
        let db = fresh_in_memory_db().await;
        let err = get_folder_conversation_core(&db.conn, 999_999)
            .await
            .expect_err("missing conversation must error, not panic");
        let msg = format!("{err:?}");
        assert!(
            msg.to_lowercase().contains("not found") || msg.to_lowercase().contains("999999"),
            "expected not-found-shaped error, got: {msg}"
        );
    }

    #[tokio::test]
    async fn emit_conversation_upsert_broadcasts_full_root_summary() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/codeg-sync-upsert").await;
        let id = create_conversation_core(&db.conn, folder_id, AgentType::ClaudeCode, None)
            .await
            .expect("create");
        let (broadcaster, emitter) = sync_test_emitter();
        let mut rx = broadcaster.subscribe();
        emit_conversation_upsert(&emitter, &db.conn, id).await;
        let evt = rx.try_recv().expect("upsert should broadcast");
        let p = &*evt.payload;
        assert_eq!(evt.channel, CONVERSATION_CHANGED_EVENT);
        assert_eq!(p["kind"], "upsert");
        assert_eq!(p["summary"]["id"], id);
        // Root conversation → parent_id omitted (serde skip_serializing_if), so
        // the frontend keeps it in the sidebar.
        assert!(
            p["summary"].get("parent_id").is_none(),
            "root summary must omit parent_id"
        );
    }

    #[tokio::test]
    async fn emit_conversation_upsert_broadcasts_delegation_child_with_parent() {
        // Delegation children now broadcast too: a dedicated frontend subscriber
        // routes them into their parent's expanded sub-session subtree by
        // `parent_id`. The payload must therefore carry `parent_id` (the routing
        // key) and a fresh `child_count` (so a grandchild bumps the nested
        // chevron), unlike a root whose `parent_id` is omitted.
        use crate::acp::delegation::link::DelegationLink;
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/codeg-sync-child-broadcast").await;
        let parent_id = create_conversation_core(&db.conn, folder_id, AgentType::ClaudeCode, None)
            .await
            .expect("parent");
        let child = conversation_service::create_with_delegation(
            &db.conn,
            folder_id,
            AgentType::Codex,
            Some("child".into()),
            None,
            Some(DelegationLink {
                parent_conversation_id: parent_id,
                parent_tool_use_id: "tu-1".into(),
                delegation_call_id: "call-1".into(),
                assistant: None,
                agent_instance: None,
            }),
        )
        .await
        .expect("child");
        let (broadcaster, emitter) = sync_test_emitter();
        let mut rx = broadcaster.subscribe();
        emit_conversation_upsert(&emitter, &db.conn, child.id).await;
        let evt = rx
            .try_recv()
            .expect("delegation child should broadcast an upsert");
        let p = &*evt.payload;
        assert_eq!(p["kind"], "upsert");
        assert_eq!(p["summary"]["id"], child.id);
        assert_eq!(
            p["summary"]["parent_id"], parent_id,
            "child summary must carry parent_id so the frontend can route it"
        );
        assert_eq!(
            p["summary"]["child_count"], 0,
            "leaf child carries child_count 0"
        );
    }

    /// A conversation a killed runtime left running an hour ago.
    async fn left_running(db: &crate::db::AppDatabase) -> i32 {
        use sea_orm::{ActiveModelTrait, Set};
        let folder_id = seed_folder(db, "/tmp/codeg-boot-repair").await;
        let id = create_conversation_core(&db.conn, folder_id, AgentType::Codex, None)
            .await
            .expect("create");
        conversation::ActiveModel {
            id: Set(id),
            updated_at: Set(chrono::Utc::now() - chrono::Duration::hours(1)),
            ..Default::default()
        }
        .update(&db.conn)
        .await
        .expect("an hour ago");
        id
    }

    #[tokio::test]
    async fn boot_repairs_rows_left_running() {
        let db = fresh_in_memory_db().await;
        let id = left_running(&db).await;
        let data_dir = tempfile::tempdir().expect("tempdir");
        let (broadcaster, emitter) = sync_test_emitter();
        let mut rx = broadcaster.subscribe();

        let alone = crate::runtime_lock::alone_since(data_dir.path());
        repair_left_running(&emitter, &db.conn, alone).await;

        let row = conversation_service::get_by_id(&db.conn, id)
            .await
            .expect("row");
        assert_eq!(row.status, "cancelled");
        let told = rx.try_recv().expect("clients are told");
        assert_eq!(told.channel, CONVERSATION_CHANGED_EVENT);
        assert_eq!(told.payload["summary"]["id"], id);
        assert_eq!(told.payload["summary"]["status"], "cancelled");
        assert!(told.payload["summary"]["cut_off_at"].is_string());
    }

    #[tokio::test]
    async fn a_live_runtime_prevents_the_repair() {
        let db = fresh_in_memory_db().await;
        let id = left_running(&db).await;
        let data_dir = tempfile::tempdir().expect("tempdir");
        let _alive = crate::runtime_lock::try_shared(data_dir.path())
            .expect("lock")
            .expect("another runtime");
        let (broadcaster, emitter) = sync_test_emitter();
        let mut rx = broadcaster.subscribe();

        let alone = crate::runtime_lock::alone_since(data_dir.path());
        repair_left_running(&emitter, &db.conn, alone).await;

        let row = conversation_service::get_by_id(&db.conn, id)
            .await
            .expect("row");
        assert_eq!(row.status, "in_progress");
        assert!(rx.try_recv().is_err(), "nothing to tell");
    }

    /// Every upsert also reports extensions' `conversation.changed` (stream
    /// EV) with the row's status; the client event is unchanged.
    #[tokio::test]
    async fn emit_conversation_upsert_emits_a_backend_event() {
        use codeg_extension::events::{capture, BackendEvent, ConversationChangeKind};

        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/codeg-ev-conversation").await;
        let id = create_conversation_core(&db.conn, folder_id, AgentType::Codex, None)
            .await
            .expect("create");
        let stored = conversation_service::get_by_id(&db.conn, id)
            .await
            .expect("row")
            .status;
        let (broadcaster, emitter) = sync_test_emitter();
        let mut rx = broadcaster.subscribe();
        let (recorder, _guard) = capture::record();

        emit_conversation_upsert(&emitter, &db.conn, id).await;

        let evt = rx.try_recv().expect("the client upsert still goes out");
        let p = &*evt.payload;
        assert_eq!(evt.channel, CONVERSATION_CHANGED_EVENT);
        assert_eq!(p["kind"], "upsert");
        assert_eq!(p["summary"]["id"], id);
        assert_eq!(p["summary"]["status"], stored.as_str());
        assert_eq!(
            recorder.take(),
            vec![BackendEvent::ConversationChanged {
                conversation_id: id,
                change: ConversationChangeKind::Updated,
                status: Some(stored),
            }]
        );
    }

    /// A refused first prompt's row goes, every client is told, and the hidden
    /// chat folder it made goes with it; a second call finds nothing.
    #[tokio::test]
    async fn discard_refused_conversation_drops_the_row_and_its_chat_folder() {
        use codeg_extension::events::{capture, BackendEvent, ConversationChangeKind};

        let db = fresh_in_memory_db().await;
        let data_dir = tempfile::tempdir().expect("tempdir");
        let created = create_chat_conversation_core(
            &db.conn,
            data_dir.path(),
            AgentType::Codex,
            None,
            None,
            None,
        )
        .await
        .expect("create chat conversation");
        let (broadcaster, emitter) = sync_test_emitter();
        let mut rx = broadcaster.subscribe();
        let (recorder, _guard) = capture::record();

        assert!(
            discard_refused_conversation(&emitter, &db.conn, created.conversation_id, None).await
        );

        let evt = rx.try_recv().expect("the deletion is broadcast");
        assert_eq!(evt.channel, CONVERSATION_CHANGED_EVENT);
        assert_eq!(evt.payload["kind"], "deleted");
        assert_eq!(evt.payload["id"], created.conversation_id);
        assert_eq!(
            recorder.take(),
            vec![BackendEvent::ConversationChanged {
                conversation_id: created.conversation_id,
                change: ConversationChangeKind::Deleted,
                status: None,
            }]
        );
        assert!(
            conversation_service::get_by_id(&db.conn, created.conversation_id)
                .await
                .is_err()
        );
        assert!(
            folder_service::get_folder_by_id(&db.conn, created.folder_id)
                .await
                .expect("folder lookup")
                .is_none(),
            "the hidden chat folder backs nothing now"
        );
        assert!(
            !discard_refused_conversation(&emitter, &db.conn, created.conversation_id, None).await
        );
    }

    /// An IM channel's conversation and an assistant's session segment are
    /// new conversations: extensions hear of each, with where it came from.
    #[tokio::test]
    async fn chat_channel_and_assistant_conversations_announce_where_they_came_from() {
        use codeg_extension::events::{capture, BackendEvent};
        use codeg_extension::hooks::Origin;
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/codeg-int2a-created-origins").await;
        let (recorder, _guard) = capture::record();

        let channel = create_chat_channel_conversation_core(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            None,
            Some("fix the build".into()),
            Some("main".into()),
        )
        .await
        .expect("the channel's conversation");
        assert_eq!(channel.title.as_deref(), Some("fix the build"));
        assert_eq!(channel.git_branch.as_deref(), Some("main"));
        let segment = create_personal_conversation_core(
            &db.conn,
            folder_id,
            AgentType::Codex,
            None,
            Some("Personal agent · 1".into()),
        )
        .await
        .expect("the segment's conversation");
        assert_eq!(segment.kind, conversation::ConversationKind::Personal);

        assert_eq!(
            recorder.take(),
            vec![
                BackendEvent::ConversationCreated {
                    conversation_id: channel.id,
                    origin: Some(Origin::ChatChannel),
                },
                BackendEvent::ConversationCreated {
                    conversation_id: segment.id,
                    origin: Some(Origin::Assistant),
                },
            ]
        );
    }

    /// Routes this thread's conversation titles through a fake extension
    /// that titles every new conversation `title`. The fake records what it
    /// was asked.
    fn titled_by_extensions(
        title: &str,
    ) -> (
        std::sync::Arc<codeg_extension::testing::FakeWorkspaceHooks>,
        crate::commands::ext_workspace::ScopedTitleBridge,
    ) {
        let hooks = codeg_extension::testing::FakeWorkspaceHooks::new();
        hooks.on_conversation_create(
            codeg_extension::hooks::workspace::ConversationCreateHookResult {
                title: Some(title.to_owned()),
                ..Default::default()
            },
        );
        let routed = crate::commands::ext_workspace::route_titles_through(std::sync::Arc::new(
            codeg_extension::hooks::workspace::WorkspaceHookBridge {
                hooks: hooks.clone(),
                gate: std::sync::Arc::new(codeg_extension::gate::RevocationGate::new()),
            },
        ));
        (hooks, routed)
    }

    /// What `conversation.create.before` was asked, in order.
    fn titles_asked(
        hooks: &codeg_extension::testing::FakeWorkspaceHooks,
    ) -> Vec<codeg_extension::hooks::workspace::ConversationCreateInput> {
        hooks
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                codeg_extension::testing::WorkspaceHookCall::ConversationCreate(input) => {
                    Some(input)
                }
                _ => None,
            })
            .collect()
    }

    /// A conversation of its own, as the title hook is asked about it.
    fn regular_input(
        agent: &str,
        folder_id: Option<i32>,
        title: &str,
    ) -> codeg_extension::hooks::workspace::ConversationCreateInput {
        codeg_extension::hooks::workspace::ConversationCreateInput {
            agent: agent.to_owned(),
            folder_id: folder_id.map(|id| id.to_string()),
            kind: codeg_extension::hooks::ConversationCreateKind::Regular,
            parent_conversation_id: None,
            title: Some(title.to_owned()),
            origin: None,
        }
    }

    /// [`regular_input`] from `origin` (CCR E2Efix6-1: the same as its
    /// `conversation.created` says).
    fn regular_input_from(
        agent: &str,
        folder_id: Option<i32>,
        title: &str,
        origin: codeg_extension::hooks::Origin,
    ) -> codeg_extension::hooks::workspace::ConversationCreateInput {
        codeg_extension::hooks::workspace::ConversationCreateInput {
            origin: Some(origin),
            ..regular_input(agent, folder_id, title)
        }
    }

    async fn saved_title(db: &crate::db::AppDatabase, conversation_id: i32) -> Option<String> {
        use sea_orm::EntityTrait;
        conversation::Entity::find_by_id(conversation_id)
            .one(&db.conn)
            .await
            .expect("read the row")
            .expect("the row")
            .title
    }

    /// The button's conversation (and an extension's, an automation's, a
    /// board task's, `codeg-cli run`'s: they share the path) is titled by
    /// the extension.
    #[tokio::test]
    async fn title_hook_renames_a_conversation_made_by_the_button() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().expect("temp dir");
        let folder_id = seed_folder(&db, &dir.path().to_string_lossy()).await;
        let (hooks, _routed) = titled_by_extensions("From the extension");

        let id = create_conversation_core(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some("typed".into()),
        )
        .await
        .expect("created");

        assert_eq!(
            saved_title(&db, id).await.as_deref(),
            Some("From the extension")
        );
        assert_eq!(
            titles_asked(&hooks),
            vec![regular_input("claude_code", Some(folder_id), "typed")]
        );
    }

    /// An IM chat channel's conversation runs the title hook (user 12-08).
    #[tokio::test]
    async fn title_hook_renames_a_chat_channel_conversation() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/codeg-e2efix4-channel-title").await;
        let (hooks, _routed) = titled_by_extensions("IM: build");

        let channel = create_chat_channel_conversation_core(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            None,
            Some("fix the build".into()),
            Some("main".into()),
        )
        .await
        .expect("the channel's conversation");

        assert_eq!(channel.title.as_deref(), Some("IM: build"));
        assert_eq!(channel.git_branch.as_deref(), Some("main"));
        assert_eq!(
            titles_asked(&hooks),
            vec![regular_input_from(
                "claude_code",
                Some(folder_id),
                "fix the build",
                codeg_extension::hooks::Origin::ChatChannel,
            )]
        );
    }

    /// A personal assistant's session segment runs the title hook (user
    /// 12-08); the row stays a personal one.
    #[tokio::test]
    async fn title_hook_renames_an_assistant_session_segment() {
        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/codeg-e2efix4-segment-title").await;
        let (hooks, _routed) = titled_by_extensions("Assistant, session 1");

        let segment = create_personal_conversation_core(
            &db.conn,
            folder_id,
            AgentType::Codex,
            None,
            Some("Personal agent · 1".into()),
        )
        .await
        .expect("the segment's conversation");

        assert_eq!(segment.title.as_deref(), Some("Assistant, session 1"));
        assert_eq!(segment.kind, conversation::ConversationKind::Personal);
        assert_eq!(
            titles_asked(&hooks),
            vec![regular_input_from(
                "codex",
                Some(folder_id),
                "Personal agent · 1",
                codeg_extension::hooks::Origin::Assistant,
            )]
        );
    }

    /// A check of a message runs the title hook (user 12-08), asked as a
    /// conversation of its own (no parent, as `conversation.created` shows
    /// it); the row stays nested under the checked conversation.
    #[tokio::test]
    async fn title_hook_renames_a_check_conversation() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().expect("temp dir");
        let folder_id = seed_folder(&db, &dir.path().to_string_lossy()).await;
        let checked = conversation_service::create(
            &db.conn,
            folder_id,
            AgentType::ClaudeCode,
            Some("main".into()),
            None,
        )
        .await
        .expect("the checked conversation")
        .id;
        let (hooks, _routed) = titled_by_extensions("Check: is it right?");

        let check = create_check_conversation_core(
            &db.conn,
            checked,
            folder_id,
            AgentType::Codex,
            None,
            Some("check".into()),
        )
        .await
        .expect("the check's conversation");

        assert_eq!(check.title.as_deref(), Some("Check: is it right?"));
        assert_eq!(check.kind, conversation::ConversationKind::Check);
        assert_eq!(check.parent_id, Some(checked));
        assert_eq!(
            titles_asked(&hooks),
            vec![regular_input("codex", Some(folder_id), "check")]
        );
    }

    /// A chat (no project) runs the title hook (user 12-08) before its
    /// hidden folder is made, so the hook is asked without a folder.
    #[tokio::test]
    async fn title_hook_renames_a_chat_conversation() {
        let db = fresh_in_memory_db().await;
        let data_dir = tempfile::tempdir().expect("temp data dir");
        let (hooks, _routed) = titled_by_extensions("Chat from the extension");

        let created = create_chat_conversation_core(
            &db.conn,
            data_dir.path(),
            AgentType::ClaudeCode,
            None,
            Some("hello".into()),
            None,
        )
        .await
        .expect("the chat");

        assert_eq!(
            saved_title(&db, created.conversation_id).await.as_deref(),
            Some("Chat from the extension")
        );
        assert_eq!(
            titles_asked(&hooks),
            vec![regular_input("claude_code", None, "hello")]
        );
    }

    /// A check of a chat's message runs the title hook too (user 12-08).
    #[tokio::test]
    async fn title_hook_renames_a_chat_check_conversation() {
        let db = fresh_in_memory_db().await;
        let data_dir = tempfile::tempdir().expect("temp data dir");
        let chat = create_chat_conversation_core(
            &db.conn,
            data_dir.path(),
            AgentType::ClaudeCode,
            None,
            Some("chat".into()),
            None,
        )
        .await
        .expect("the chat");
        let (hooks, _routed) = titled_by_extensions("Chat check");

        let created = create_chat_check_conversation_core(
            &db.conn,
            data_dir.path(),
            chat.conversation_id,
            AgentType::Codex,
            None,
            Some("check".into()),
        )
        .await
        .expect("the chat's check");

        assert_eq!(
            saved_title(&db, created.conversation_id).await.as_deref(),
            Some("Chat check")
        );
        assert_eq!(
            titles_asked(&hooks),
            vec![regular_input("codex", None, "check")]
        );
    }

    /// Extensions switched off, or none handling the hook: nothing is asked
    /// on any of these paths and every title is Codeg's.
    #[tokio::test]
    async fn title_hook_is_not_asked_while_extensions_are_off() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().expect("temp dir");
        let data_dir = tempfile::tempdir().expect("temp data dir");
        let folder_id = seed_folder(&db, &dir.path().to_string_lossy()).await;
        let (hooks, _routed) = titled_by_extensions("never used");

        for switched_off in [true, false] {
            if switched_off {
                hooks.set_enabled(false);
            } else {
                hooks.set_enabled(true);
                hooks.set_handles(
                    codeg_extension::capability::HookEvent::ConversationCreateBefore,
                    false,
                );
            }
            let button = create_conversation_core(
                &db.conn,
                folder_id,
                AgentType::ClaudeCode,
                Some("button".into()),
            )
            .await
            .expect("button");
            assert_eq!(saved_title(&db, button).await.as_deref(), Some("button"));
            let channel = create_chat_channel_conversation_core(
                &db.conn,
                folder_id,
                AgentType::ClaudeCode,
                None,
                Some("channel".into()),
                None,
            )
            .await
            .expect("channel");
            assert_eq!(channel.title.as_deref(), Some("channel"));
            let segment = create_personal_conversation_core(
                &db.conn,
                folder_id,
                AgentType::ClaudeCode,
                None,
                Some("segment".into()),
            )
            .await
            .expect("segment");
            assert_eq!(segment.title.as_deref(), Some("segment"));
            let check = create_check_conversation_core(
                &db.conn,
                button,
                folder_id,
                AgentType::ClaudeCode,
                None,
                Some("check".into()),
            )
            .await
            .expect("check");
            assert_eq!(check.title.as_deref(), Some("check"));
            let chat = create_chat_conversation_core(
                &db.conn,
                data_dir.path(),
                AgentType::ClaudeCode,
                None,
                Some("chat".into()),
                None,
            )
            .await
            .expect("chat");
            assert_eq!(
                saved_title(&db, chat.conversation_id).await.as_deref(),
                Some("chat")
            );
            let chat_check = create_chat_check_conversation_core(
                &db.conn,
                data_dir.path(),
                chat.conversation_id,
                AgentType::ClaudeCode,
                None,
                Some("chat check".into()),
            )
            .await
            .expect("chat check");
            assert_eq!(
                saved_title(&db, chat_check.conversation_id)
                    .await
                    .as_deref(),
                Some("chat check")
            );
        }
        assert!(hooks.calls().is_empty(), "the hook was never asked");
    }
}
