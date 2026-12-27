//! ACP dialect for OpenCode 2 (`opencode acp`).
//!
//! What OpenCode says differently from generic ACP, and what codeg asks of it:
//!
//! - **Sub-agents** run in child sessions whose updates ride the parent's
//!   session, marked with [`OPENCODE_CHILD_SESSION_META_KEY`], either inline
//!   or as [`OPENCODE_CHILD_UPDATE_METHOD`] notifications (asked for with
//!   [`OPENCODE_CHILD_UPDATES_CAPABILITY`]), which name no session and are
//!   rewritten into the `session/update` they carry. Their frames are routed
//!   into the launch's Agent card, and a background launch is settled when
//!   its child ends (`live`).
//! - **Tool calls** name the tool only on the opening frame; codeg stamps it
//!   on the call's `_meta`, keeps it for the later frames, rewrites inputs and
//!   results the way the history parser shows them (`tools`).
//! - **Questions** come as `elicitation/create` forms and are answered on the
//!   stream by the call itself; **goals** arrive as `_meta["opencode/goal"]`
//!   with no control request; **retries** as `_meta["opencode/retry"]`.
//! - A **model** counts only once it is set: until then a session may run on
//!   another than the one it reports. A launch limited to one provider is
//!   checked against it after every open (`acp::opencode_source`).
//! - A **1.x binary** is refused for the built-in agent, and a session OpenCode
//!   has no record of is "not found", not a reason for `session/new`.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde_json::{Map, Value};

use self::live::{
    opencode_background_event, opencode_child_session, opencode_frame_route,
    opencode_subagent_went_background, strip_opencode_child_title, OpenCodeChildEnd,
    OpenCodeFrameRoute, OpenCodeLiveState,
};
use self::tools::{
    names_subagent_type, opencode_canonical_input, opencode_completion_meta,
    opencode_live_tool_output, opencode_looks_like_subagent_input, opencode_question_dismissed,
    opencode_update_meta, stamp_opencode_tool_name, OPENCODE_META_KEY,
};
use super::{
    AcpDialect, BoxFuture, ChunkEdit, ChunkFrame, ChunkStream, ClientCapabilityExtras,
    CodegToolSpelling, ConnectionFrame, DialectState, GoalReport, HandshakeFlag, InitInfo, Launch,
    OpenFailure, RawFrame, SelectorFlag, SessionEvents, SessionInfoEdit, SharedState, Spawn,
    ToolEdit, ToolFrame, TurnFlag,
};
use crate::acp::dialect::selectors::MODEL_OPTION_ID;
use crate::acp::error::AcpError;
use crate::acp::opencode_source::Limit;
use crate::acp::question::ElicitationPeer;
use crate::acp::session_state::SessionState;
use crate::acp::types::{AcpEvent, SessionConfigOptionInfo};
use crate::models::agent::AgentType;

pub(crate) mod live;
pub(crate) mod tools;

#[cfg(test)]
mod tests;

/// `_meta` key OpenCode 2 marks every update of a sub-agent's (child) session
/// with: `{id, parentID, depth, title?}` (`cli/src/acp/child.ts` `meta`, 2.2.0).
pub(crate) const OPENCODE_CHILD_SESSION_META_KEY: &str = "opencode/child-session";

/// `_meta` key of the `session_info_update` codeg synthesizes from a child
/// session's lifecycle (`{status, error?}`; see
/// [`opencode_child_update_as_session_update`]). codeg's own, never OpenCode's.
pub(crate) const OPENCODE_CHILD_STATUS_META_KEY: &str = "codeg.opencodeChildStatus";

/// The client capability that makes OpenCode 2 send a sub-agent's updates as
/// [`OPENCODE_CHILD_UPDATE_METHOD`] notifications (`cli/src/acp/capabilities.ts`).
pub(crate) const OPENCODE_CHILD_UPDATES_CAPABILITY: &str = "opencode/child-session-updates";

/// OpenCode 2's notification for a sub-agent (child) session: a lifecycle
/// status, or one of the child's own session updates (`cli/src/acp/child.ts`
/// `UpdateMethod`, 2.2.0).
pub(crate) const OPENCODE_CHILD_UPDATE_METHOD: &str = "opencode/session/child_update";

/// `_meta` key of OpenCode 2's retry announcement (`cli/src/acp/translate.ts`
/// `RetryMeta`): `{attempt, nextRetryAt, error}` while a retry is scheduled,
/// `null` once the next step starts.
pub(crate) const OPENCODE_RETRY_META_KEY: &str = "opencode/retry";

/// `_meta` key of OpenCode's goal in a `session_info_update` (see
/// [`opencode_goal_value`]).
pub(crate) const OPENCODE_GOAL_META_KEY: &str = "opencode/goal";

pub struct OpenCode;

/// What the OpenCode dialect keeps for one connection (its
/// [`DialectState`]).
#[derive(Default)]
pub(crate) struct OpenCodeMemory {
    /// Call names and inputs, which sub-agent launch each child session
    /// belongs to, and the background sub-agents still out.
    pub(crate) live: OpenCodeLiveState,
    /// Objective of OpenCode's goal as last reported, whatever its status, so
    /// that clearing a paused or finished goal still makes a card (see
    /// [`opencode_goal_marker`]).
    pub(crate) goal_objective: Option<String>,
    /// What [`AcpDialect::tool_frame`] read off a frame for the
    /// [`AcpDialect::tool_output`] of the same frame, by tool call id.
    frame_calls: HashMap<String, FrameCall>,
}

/// The call a tool-call frame belongs to, as its output is read.
#[derive(Default)]
struct FrameCall {
    name: Option<String>,
    /// The latest input, kept for a `question` only (its answers are read
    /// against its questions).
    input: Option<Value>,
}

impl AcpDialect for OpenCode {
    // -- launch ------------------------------------------------------------

    /// codeg configures OpenCode in OpenCode 2's terms, which 1.x does not
    /// read, so a 1.x build is refused with the way to upgrade rather than
    /// started half-configured (see `opencode_launch`). Deliberately the
    /// built-in agent only, not the family: the refusal exists because codeg
    /// configures OpenCode in OpenCode 2's terms and its message sends the
    /// user to Settings → OpenCode. A custom agent is configured by its own
    /// recipe, and refusing to start it would be codeg deciding something it
    /// did not write.
    fn check_launch<'a>(
        &'a self,
        launch: &'a Launch<'a>,
        binary: &'a Path,
        cached_version: Option<&'a str>,
        registry_version: &'a str,
    ) -> Option<BoxFuture<'a, Result<(), AcpError>>> {
        if launch.agent.is_custom() {
            return None;
        }
        Some(Box::pin(async move {
            let Some(version) =
                crate::acp::opencode_launch::pre_v2_runtime(binary, cached_version).await
            else {
                return Ok(());
            };
            tracing::warn!(target: "codeg_lib::acp::connection",
                "[ACP][OpenCode] refusing {} (version {version}): codeg runs OpenCode 2",
                binary.display()
            );
            Err(AcpError::AgentRuntimeOutdated(
                crate::acp::opencode_launch::runtime_outdated_message(
                    &version,
                    binary,
                    cached_version.is_some(),
                    registry_version,
                ),
            ))
        }))
    }

    fn seed_session_state(&self, spawn: &Spawn<'_>, state: &mut SessionState) -> bool {
        state.opencode_limit = Limit::of(spawn.runtime_env, spawn.session_id.is_some());
        state.opencode_limit.is_some()
    }

    // -- handshake ---------------------------------------------------------

    fn client_capabilities(&self, extras: &mut ClientCapabilityExtras) {
        // OpenCode 2 asks its native `question` tool's questions ONLY as a
        // form (`packages/cli/src/acp/elicitation.ts`, 2.2.0): `q<n>` select
        // fields (`oneOf`, or `items.anyOf` for multi-select) with a
        // `q<n>_custom` text companion for a typed answer, scoped to the tool
        // call. Without the bit it cancels the form unseen and tells the model
        // to carry on without an answer, so the user never sees the question.
        // Its only other form, the web-search provider choice, is declined
        // unshown (`handle_elicitation_request`).
        extras.elicitation_form = true;
        // OpenCode 2 implements `compaction` alone. Without it, a compaction —
        // `/compact` or the automatic one — reaches a client only as a
        // `session_info_update` carrying `_meta["opencode/compaction"]`, which
        // no card renders; with it, as the standard `compaction_update`
        // (in_progress → completed with the summary, failed, or cancelled) and
        // `compaction_summary_chunk` that `session_compaction_event` already
        // turns into the compaction card (`packages/cli/src/acp/compaction.ts`,
        // 2.2.0). A sub-agent's own compaction rides
        // `opencode/session/child_update` and is dropped
        // ([`opencode_child_update_as_session_update`]).
        extras.session_compaction = true;
        // OpenCode 2 sends a sub-agent's updates on the parent's session
        // either way. Without this key it sends them inline, and only while
        // the turn that launched the sub-agent runs; with it, as
        // `opencode/session/child_update` notifications that keep coming after
        // that turn has answered — the only way a background sub-agent's work,
        // and its end, reach codeg — plus the child's lifecycle
        // (created/running/completed/failed/interrupted)
        // (`packages/cli/src/acp/capabilities.ts`, `turn.ts` `interpret`,
        // 2.2.0). The notification names no `sessionId`, so
        // [`AcpDialect::connection_frame`] rewrites it into the update it
        // carries, which then takes the same route an inline sub-agent frame
        // does (`opencode_frame_route`).
        extras.meta.insert(
            OPENCODE_CHILD_UPDATES_CAPABILITY.to_string(),
            Value::Bool(true),
        );
    }

    fn handshake_flag(
        &self,
        flag: HandshakeFlag,
        _agent: AgentType,
        _init: Option<&InitInfo<'_>>,
    ) -> bool {
        match flag {
            // OpenCode (2.4.6+) reports its goal (see `opencode_goal_value`)
            // but has no control request: pausing or clearing it is its own
            // `/goal pause` / `/goal clear`, so its cards offer no controls
            // rather than the legacy codex pair.
            HandshakeFlag::NoGoalControls => true,
            // 2.x loads `mcp.servers` from its own config, which codeg's MCP
            // settings UI manages, and turns each server `session/new` carries
            // into an override that REPLACES the config entry of the same name
            // (`cli/src/acp/sessions.ts` `mcpConfig`, `core/src/mcp/index.ts`
            // `add`, 2.2.0). The override is rebuilt from the wire fields
            // alone, so forwarding the file's servers would only drop their
            // `codemode`, timeouts, `cwd` and OAuth settings.
            HandshakeFlag::ReadsOwnMcpConfig => true,
            _ => false,
        }
    }

    // -- sessions and selectors --------------------------------------------

    /// OpenCode reads a session's model from what was set on it, then from the
    /// agent's `model` in its config, then from the last step, then from the
    /// default (`core/src/session/runner/model.ts`, 2.6.7), and reports the
    /// default for a session nothing was set on. The turn then goes to
    /// another model than the one shown, with that one's key.
    fn selector_flag(&self, flag: SelectorFlag) -> bool {
        matches!(flag, SelectorFlag::AlwaysSetsModel)
    }

    /// A launch limited to one provider always has a model to set, one of that
    /// provider's.
    fn preferences(
        &self,
        state: &SessionState,
        saved: &BTreeMap<String, String>,
        options: &[SessionConfigOptionInfo],
    ) -> Option<BTreeMap<String, String>> {
        let limit = state.opencode_limit.as_ref()?;
        let mut preferences = saved.clone();
        let saved_model = preferences.remove(MODEL_OPTION_ID);
        if let Some(model) = limit.opens_on(saved_model.as_deref(), options) {
            preferences.insert(MODEL_OPTION_ID.to_string(), model);
        }
        Some(preferences)
    }

    fn models_to_ask_for(
        &self,
        state: &SessionState,
        saved: &BTreeMap<String, String>,
        options: &[SessionConfigOptionInfo],
    ) -> Vec<String> {
        let saved = saved.get(MODEL_OPTION_ID).map(String::as_str);
        let limit = state.opencode_limit.as_ref();
        limit.map_or_else(Vec::new, |limit| limit.to_ask_for(saved, options))
    }

    /// Beside the provider the session reports, the model must have been set and
    /// confirmed: the report alone doesn't say what the next turn runs on (see
    /// `selector_flag`).
    fn source_refusal(
        &self,
        state: &SessionState,
        opened: Result<&[SessionConfigOptionInfo], &agent_client_protocol::Error>,
    ) -> Option<String> {
        let limit = state.opencode_limit.as_ref()?;
        limit.refusal(opened).or_else(|| {
            let set = state.asserted_config_values.contains_key(MODEL_OPTION_ID);
            (opened.is_ok() && !set).then(|| limit.model_not_set())
        })
    }

    /// OpenCode's values are `<provider>/<model>`, and each source of codeg's is
    /// a provider of its own there.
    fn model_name<'a>(&self, value: &'a str) -> &'a str {
        value.split_once('/').map_or(value, |(_, model)| model)
    }

    // -- updates and tools -------------------------------------------------

    /// A sub-agent's reply or reasoning arrives on THIS session, marked with
    /// its child session: it belongs inside the Agent card of the call that
    /// launched it, or nowhere (see `opencode_frame_route`). A sub-agent's
    /// latest words are also the answer its background launch settles with,
    /// kept whether or not the chunk renders (`OpenCodeChildAnswer`).
    fn chunk_frame<'a>(
        &'a self,
        chunk: ChunkFrame<'a>,
        state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, ChunkEdit>> {
        let child = opencode_child_session(chunk.meta)?;
        Some(Box::pin(async move {
            let live = &mut memory.get_or_default::<OpenCodeMemory>().live;
            if chunk.stream == ChunkStream::Message {
                live.child_text(&child, chunk.message_id, chunk.text);
            }
            let mut edit = ChunkEdit::default();
            match opencode_frame_route(child, state, live).await {
                OpenCodeFrameRoute::Subagent {
                    parent_tool_call_id,
                    ..
                } => edit.parent_tool_call_id = Some(parent_tool_call_id),
                OpenCodeFrameRoute::Drop => edit.drop = true,
            }
            edit
        }))
    }

    /// Whose call this is (a sub-agent's belongs in its Agent card, or
    /// nowhere — see `opencode_frame_route`), which tool it is (only the
    /// opening frame names it), its input in the keys the cards read
    /// (`opencode_canonical_input`), and the `_meta` the card needs.
    fn tool_frame<'a>(
        &'a self,
        frame: ToolFrame<'a>,
        state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, ToolEdit>> {
        Some(Box::pin(edit_tool_frame(
            frame,
            state,
            memory.get_or_default::<OpenCodeMemory>(),
        )))
    }

    /// OpenCode's rawOutput is `{metadata}` beside the result text `content`
    /// already carries; shipping it would shadow the text (see
    /// `opencode_live_tool_output`). Every result arrives on the completion
    /// update.
    fn tool_output(
        &self,
        tool_call_id: &str,
        content: Option<&str>,
        raw_output: &Option<Value>,
        memory: &mut DialectState,
    ) -> Option<Option<String>> {
        let call = memory
            .get_or_default::<OpenCodeMemory>()
            .frame_calls
            .remove(tool_call_id)
            .unwrap_or_default();
        Some(opencode_live_tool_output(
            call.name.as_deref(),
            call.input.as_ref(),
            content,
            raw_output,
        ))
    }

    /// Mirrors `parsers/opencode.rs`'s `subagent_type → Agent` rewrite: a
    /// non-empty `subagent_type` in the input marks a sub-agent launch,
    /// whatever the (description-style) title says.
    fn is_subagent_tool(&self, raw_input: Option<&str>) -> bool {
        let Some(text) = raw_input else {
            return false;
        };
        // Cheap substring guard avoids parsing large `raw_input` payloads
        // (e.g. prompts with many KB of context) when the field is absent.
        if !text.contains("subagent_type") {
            return false;
        }
        serde_json::from_str::<Value>(text).is_ok_and(|value| names_subagent_type(&value))
    }

    /// OpenCode joins server and tool with one underscore: `codeg-mcp_<tool>`.
    fn codeg_tool_spelling(&self) -> Option<CodegToolSpelling> {
        Some(CodegToolSpelling {
            joined_prefixes: &["codeg-mcp_"],
            title_prefix: None,
        })
    }

    /// OpenCode 2 speaks two things on this channel, both under `_meta`
    /// (`cli/src/acp/translate.ts`, 2.2.0), and codeg one more:
    /// - a sub-agent's lifecycle, which codeg synthesizes from
    ///   `opencode/session/child_update` (see
    ///   [`opencode_child_update_as_session_update`]). A `created` child is
    ///   bound to its launch at once, before any frame of its own arrives.
    ///   Its end settles a launch that went to the background: once the turn
    ///   that launched it has answered, it is the one live sign that the
    ///   child is done (see `OpenCodeLiveState::child_ended`). Nothing else
    ///   about a child session belongs to the main conversation — its retries
    ///   included, so the frame is taken.
    /// - its retry announcement, which becomes the shared retry banner (see
    ///   [`opencode_retry_event`]).
    ///
    /// The compaction marker it sends a client without `session.compaction`
    /// never comes: codeg advertises it, and the standard `compaction_update`
    /// is consumed before this point (`session_compaction_event`).
    fn session_info<'a>(
        &'a self,
        meta: &'a Map<String, Value>,
        state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, SessionInfoEdit>> {
        let Some(child) = opencode_child_session(Some(meta)) else {
            let retry = opencode_retry_event(Some(meta), chrono::Utc::now())?;
            return Some(Box::pin(std::future::ready(SessionInfoEdit {
                events: vec![retry],
                taken: false,
            })));
        };
        Some(Box::pin(async move {
            let live = &mut memory.get_or_default::<OpenCodeMemory>().live;
            let lifecycle = meta.get(OPENCODE_CHILD_STATUS_META_KEY);
            let mut events = Vec::new();
            match lifecycle
                .and_then(|lifecycle| lifecycle.get("status"))
                .and_then(Value::as_str)
            {
                Some("created") => live.child_created(&child),
                Some(status @ ("completed" | "failed" | "interrupted")) => {
                    let end = OpenCodeChildEnd {
                        status: status.to_string(),
                        error: lifecycle
                            .and_then(|lifecycle| lifecycle.pointer("/error/message"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|message| !message.is_empty())
                            .map(str::to_string),
                    };
                    if let Some(report) = live.child_ended(&child.id, end) {
                        events.extend(opencode_background_event(state, report).await);
                    }
                }
                _ => {}
            }
            SessionInfoEdit {
                events,
                taken: true,
            }
        }))
    }

    /// OpenCode's goal is read by agent, not by the channel pinned at
    /// initialize (see [`opencode_goal_value`]); every update makes a card
    /// ([`opencode_goal_marker`]), and only an `active` one leaves a goal run
    /// open.
    fn goal_report(
        &self,
        meta: Option<&Map<String, Value>>,
        memory: &mut DialectState,
    ) -> Option<GoalReport> {
        let goal = opencode_goal_value(meta)?;
        let marker = opencode_goal_marker(
            &mut memory.get_or_default::<OpenCodeMemory>().goal_objective,
            goal,
        );
        Some(GoalReport {
            marker,
            active: goal.get("status").and_then(Value::as_str) == Some("active"),
        })
    }

    /// OpenCode's sub-agent notifications name no session (they carry
    /// `rootSessionId`, `childSessionId` and `parentSessionId`), so no session
    /// router ever claims them. Each is REWRITTEN into the `session/update` it
    /// stands for (see [`opencode_child_update_as_session_update`]), which the
    /// per-session router then delivers to the session's own loop, where the
    /// sub-agent's frames are routed. A rewritten update names its session, so
    /// it is parked for retry like any other if the session's router does not
    /// exist yet. One that carries nothing for the main conversation is taken.
    ///
    /// codeg asks for them ([`OPENCODE_CHILD_UPDATES_CAPABILITY`]) because they
    /// are the only way a BACKGROUND sub-agent's work reaches a client: without
    /// the capability, OpenCode forwards a child's updates inline only while
    /// the turn that launched it runs, and drops them once it has answered
    /// (`cli/src/acp/turn.ts` `interpret`, `turn.background`, 2.2.0).
    fn connection_frame<'a>(
        &'a self,
        frame: RawFrame<'a>,
        _events: &'a dyn SessionEvents,
    ) -> Option<BoxFuture<'a, ConnectionFrame>> {
        if frame.method != OPENCODE_CHILD_UPDATE_METHOD {
            return None;
        }
        let outcome = match opencode_child_update_as_session_update(frame.params) {
            Some(params) => ConnectionFrame::Rewritten {
                method: "session/update".to_string(),
                params,
            },
            None => ConnectionFrame::Taken(Vec::new()),
        };
        Some(Box::pin(std::future::ready(outcome)))
    }

    // -- requests ----------------------------------------------------------

    fn elicitation_peer(&self) -> Option<ElicitationPeer> {
        Some(ElicitationPeer::OpenCode)
    }

    /// OpenCode streams its `question` call, completing it with
    /// `metadata.answers` (`opencode_question_outcome`), so codeg synthesizes
    /// no answer card of its own.
    fn answers_questions_in_stream(&self) -> bool {
        true
    }

    // -- turns -------------------------------------------------------------

    /// The per-call names and inputs live for one turn; the sub-agent
    /// launches persist, as a background child outlives the turn that
    /// launched it.
    fn turn_started(&self, memory: &mut DialectState) {
        let memory = memory.get_or_default::<OpenCodeMemory>();
        memory.live.turn_started();
        memory.frame_calls.clear();
    }

    /// OpenCode (2.6.7) refuses a prompt while the session's last one is not
    /// answered, also when that one is being cancelled: "Session already has
    /// an active ACP prompt". One it did take is in its store before the model
    /// is asked, and stays there when that fails.
    fn turn_flag(&self, flag: TurnFlag) -> bool {
        matches!(
            flag,
            TurnFlag::RefusesWhileStopping | TurnFlag::KeepsFailedPrompt
        )
    }

    // -- errors ------------------------------------------------------------

    /// A session OpenCode has no record of is gone ([`opencode_session_not_found`]).
    fn session_open_failure(&self, error: &agent_client_protocol::Error) -> Option<OpenFailure> {
        opencode_session_not_found(error).then_some(OpenFailure::Classified("resource_not_found"))
    }
}

/// [`AcpDialect::tool_frame`] for OpenCode: both the opening `tool_call` and
/// every `tool_call_update`.
async fn edit_tool_frame(
    frame: ToolFrame<'_>,
    state: &SharedState,
    memory: &mut OpenCodeMemory,
) -> ToolEdit {
    let ToolFrame {
        tool_call_id,
        opening,
        name,
        title,
        status,
        raw_input,
        raw_output,
        meta,
        ..
    } = frame;
    let OpenCodeMemory {
        live, frame_calls, ..
    } = memory;
    let mut edit = ToolEdit::default();
    let child = opencode_child_session(meta.as_ref());
    // A sub-agent's call ends the message it was writing, rendered or not
    // (`OpenCodeChildAnswer`).
    if opening {
        if let Some(child) = child.as_ref() {
            live.child_called_tool(child);
        }
    }
    let (parent, owner, stripped_title) = match child {
        None => (None, None, None),
        Some(child) => match opencode_frame_route(child, state, live).await {
            OpenCodeFrameRoute::Drop => {
                edit.drop = true;
                return edit;
            }
            OpenCodeFrameRoute::Subagent {
                parent_tool_call_id,
                child,
            } => {
                let stripped =
                    title.map(|title| strip_opencode_child_title(title, &child).to_string());
                (Some(parent_tool_call_id), Some(child.id), stripped)
            }
        },
    };
    let mut call_name = live.note_call(tool_call_id, name, raw_input.as_ref());
    if call_name.is_none() && opencode_looks_like_subagent_input(raw_input.as_ref()) {
        call_name = Some("subagent".to_string());
    }
    let mut background = None;
    if call_name.as_deref() == Some("subagent") {
        let description = raw_input
            .as_ref()
            .and_then(|input| input.get("description"))
            .and_then(Value::as_str);
        live.note_subagent(tool_call_id, description, owner.as_deref());
        if !opening {
            // The completion names the child session the launch ran
            // (`metadata.sessionID`), which settles any guess.
            if let Some(child) = raw_output
                .as_ref()
                .and_then(|raw| raw.pointer("/metadata/sessionID"))
                .and_then(Value::as_str)
            {
                live.bind_child(tool_call_id, child);
            }
            // …and whether the child runs on in the background, which makes
            // it work this connection owes a settle for (see
            // `OpenCodeLiveState::subagent_completed`). Reported once the
            // completion itself has been emitted (`ToolEdit::events_after`).
            if matches!(status, Some("completed" | "failed")) {
                background = live.subagent_completed(
                    tool_call_id,
                    opencode_subagent_went_background(status, raw_output.as_ref()),
                );
            }
        }
    }
    if let Some(canonical) = opencode_canonical_input(call_name.as_deref(), raw_input.as_ref()) {
        *raw_input = Some(canonical);
    }
    // The call's title without the child's prefix, as the frame's own: an
    // Agent card (a nested sub-agent's launch) is still named `agent` by the
    // shared title rewrite, over any title a frame carries.
    let stamp_title = stripped_title.as_deref().or(title).unwrap_or_default().to_string();
    edit.frame_title = stripped_title;
    // A question's answers are read against its questions; the completion
    // carries no input, so the latest one is kept.
    let output_input = if call_name.as_deref() == Some("question") {
        raw_input
            .clone()
            .or_else(|| (!opening).then(|| live.input_of(tool_call_id).cloned()).flatten())
    } else {
        None
    };
    if opening {
        // OpenCode's only authoritative statement of WHICH tool this is
        // arrives on this opening frame (see `stamp_opencode_tool_name`).
        if !meta
            .as_ref()
            .is_some_and(|meta| meta.contains_key(OPENCODE_META_KEY))
        {
            if let Some(stamp) = stamp_opencode_tool_name(
                status.unwrap_or_default(),
                raw_input,
                name,
                &stamp_title,
                None,
            ) {
                edit.meta.extend(stamp);
            }
        }
        // A sub-agent's call names the call that launched it, for the
        // frontend to nest it in that call's Agent card.
        edit.parent_tool_call_id = parent;
    } else {
        // The frontend replaces a call's `_meta` with what an update brings,
        // so an update that says something carries the whole of it (see
        // `opencode_update_meta`): in place of the frame's own `_meta` when
        // it has one, else as the dialect's stamps.
        let extras = opencode_completion_meta(call_name.as_deref(), raw_output);
        let had_meta = meta.is_some();
        if let Some(merged) = opencode_update_meta(
            state,
            tool_call_id,
            meta.clone(),
            call_name.as_deref(),
            parent.as_deref(),
            extras,
        )
        .await
        {
            if had_meta {
                *meta = Some(merged);
            } else {
                edit.meta = merged;
            }
        }
        // OpenCode unwinds a dismissed question through the tool's error;
        // like the history parser, the card shows it as the user's answer
        // (declined), not as a failed call (see
        // `opencode_question_dismissed`).
        if call_name.as_deref() == Some("question")
            && status == Some("failed")
            && opencode_question_dismissed(raw_output)
        {
            edit.status = Some("completed");
        }
        if matches!(status, Some("completed" | "failed")) {
            live.call_settled(tool_call_id);
        }
        // A launch that went to the background, right after the completion
        // that shows it there.
        if let Some(report) = background {
            edit.events_after
                .extend(opencode_background_event(state, report).await);
        }
    }
    frame_calls.insert(
        tool_call_id.to_string(),
        FrameCall {
            name: call_name,
            input: output_input,
        },
    );
    edit
}

/// The environment of an OpenCode process codeg starts outside a session (the
/// credentials helper in `opencode_credentials`): a session's own launch env,
/// minus the per-launch scratch directory. Built the same way so the helper
/// opens the very `opencode.db` and config files a session would — the XDG
/// roots or `OPENCODE_DB` a user set in the agent's env included.
pub fn opencode_helper_env(runtime_env: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let env = match crate::acp::registry::get_agent_meta(AgentType::OpenCode).distribution {
        crate::acp::registry::AgentDistribution::Binary { env, .. } => env,
        _ => &[],
    };
    let mut merged = crate::acp::connection::merge_agent_env(env, runtime_env, None);
    crate::acp::connection::prepend_agent_install_dirs_path(&mut merged, AgentType::OpenCode);
    merged
}

/// OpenCode 2's answer for a session it has no record of: -32602 with
/// `data: {sessionId}` and "session not found: <id>" (`cli/src/acp/error.ts`
/// `toRequestError`, 2.2.0) — ResourceNotFound by another code. Two sessions
/// codeg still lists get it: one a 1.x binary started after 2.x migrated the
/// database, which only the 1.x tables hold, and one whose 2.x row was
/// deleted after codeg opened it. Falling through to `session/new` would
/// rebind the row to an empty session and lose the history it shows.
pub(crate) fn opencode_session_not_found(e: &agent_client_protocol::Error) -> bool {
    matches!(
        e.code,
        agent_client_protocol::schema::v1::ErrorCode::InvalidParams
    ) && e
        .data
        .as_ref()
        .and_then(|data| data.get("sessionId"))
        .is_some_and(Value::is_string)
        && e.to_string().contains("session not found")
}

/// The `session/update` params an [`OPENCODE_CHILD_UPDATE_METHOD`] notification
/// stands for, or `None` for one that carries nothing for the main
/// conversation.
///
/// - `{type: "update", update}` → the child's own update, on the ROOT
///   session. OpenCode has already marked it with
///   [`OPENCODE_CHILD_SESSION_META_KEY`] (and prefixed its tool call ids), so
///   it takes the same route an inline child frame does. A child's compaction
///   is its own context's business, not the main conversation's, and is
///   dropped.
/// - `{type: "status", status, error?}` (`created` / `running` / `completed` /
///   `failed` / `interrupted`) → a `session_info_update` carrying the child
///   session and [`OPENCODE_CHILD_STATUS_META_KEY`].
///
/// Payload shape: `cli/src/acp/child.ts` `update`, 2.2.0.
pub(crate) fn opencode_child_update_as_session_update(params: &Value) -> Option<Value> {
    let text = |key: &str| {
        params
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let root = text("rootSessionId")?;
    match text("type")? {
        "update" => {
            let update = params.get("update").filter(|u| u.is_object())?;
            let kind = update
                .get("sessionUpdate")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if matches!(kind, "compaction_update" | "compaction_summary_chunk") {
                return None;
            }
            Some(serde_json::json!({ "sessionId": root, "update": update }))
        }
        "status" => {
            let mut child = Map::new();
            child.insert("id".to_string(), serde_json::json!(text("childSessionId")?));
            if let Some(parent) = text("parentSessionId") {
                child.insert("parentID".to_string(), serde_json::json!(parent));
            }
            if let Some(depth) = params.get("depth").filter(|d| d.is_number()) {
                child.insert("depth".to_string(), depth.clone());
            }
            if let Some(title) = text("title") {
                child.insert("title".to_string(), serde_json::json!(title));
            }
            let mut status = Map::new();
            status.insert("status".to_string(), serde_json::json!(text("status")?));
            if let Some(error) = params.get("error").filter(|e| e.is_object()) {
                status.insert("error".to_string(), error.clone());
            }
            Some(serde_json::json!({
                "sessionId": root,
                "update": {
                    "sessionUpdate": "session_info_update",
                    "_meta": {
                        OPENCODE_CHILD_SESSION_META_KEY: child,
                        OPENCODE_CHILD_STATUS_META_KEY: status,
                    },
                },
            }))
        }
        _ => None,
    }
}

/// OpenCode's goal in a `session_info_update`: from 2.4.6 each change to a
/// session's `/goal` arrives as `_meta["opencode/goal"]` — the goal
/// (`id`, `objective`, `status` `active`/`paused`/`complete`, `reason`,
/// `rounds`, `maxRounds`, ...) or `null` once it is cleared. It names no
/// goal extension at `initialize`, so it is read by agent, not by channel.
/// The updates arrive after the `/goal` prompt's turn has ended (and each
/// round runs on its own, sending nothing), so their cards raise the
/// out-of-turn notice, and the re-read draws them from history
/// (`parsers::opencode`'s goal cards).
pub(crate) fn opencode_goal_value(meta: Option<&Map<String, Value>>) -> Option<&Value> {
    meta?.get(OPENCODE_GOAL_META_KEY)
}

/// The goal card for an OpenCode goal update. Unlike Codex's, every update
/// makes one, a clear included even when the goal was paused or finished
/// already, or set before this connection (OpenCode sends no goal on attach,
/// so a reopened session's connection may have seen none): the cards arrive
/// out of turn, where what they do is raise the notice that re-reads history,
/// and a clear changes what history shows. A clear of an objective this
/// connection never saw is the bare `update_goal` alias, as a Codex clear with
/// no objective is.
pub(crate) fn opencode_goal_marker(
    last_objective: &mut Option<String>,
    goal: &Value,
) -> Option<crate::acp::codex_goal::CodexGoalMarker> {
    if goal.is_null() {
        let Some(objective) = last_objective.take() else {
            return Some(crate::acp::codex_goal::CodexGoalMarker {
                tool_name: "update_goal",
                objective: String::new(),
                title: "update_goal".to_string(),
                input_json: "{}".to_string(),
                output_json: serde_json::json!({ "goal": null }).to_string(),
            });
        };
        return crate::acp::codex_goal::goal_marker(
            &serde_json::json!({ "objective": objective, "status": "complete" }),
        );
    }
    let marker = crate::acp::codex_goal::goal_marker(goal)?;
    *last_objective = Some(marker.objective.clone());
    Some(marker)
}

/// OpenCode 2's retry announcement as the shared retry banner
/// ([`AcpEvent::TurnRetrying`]). `None` for the `null` that clears it — the
/// banner already clears itself when the retried step streams again — and for
/// a frame without the key.
///
/// OpenCode counts the first call as attempt 1, so the first retry is attempt
/// 2 (`core/src/model-retry.ts`); the banner numbers retries, hence the `- 1`.
pub(crate) fn opencode_retry_event(
    meta: Option<&Map<String, Value>>,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<AcpEvent> {
    let retry = meta?.get(OPENCODE_RETRY_META_KEY)?.as_object()?;
    let error = retry.get("error");
    let message = error
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let error_status = error
        .and_then(|e| e.get("status"))
        .and_then(Value::as_i64);
    let attempt = retry
        .get("attempt")
        .and_then(Value::as_u64)
        .map(|attempt| u32::try_from(attempt.saturating_sub(1)).unwrap_or(u32::MAX));
    let retry_delay_ms = retry
        .get("nextRetryAt")
        .and_then(Value::as_str)
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .map(|at| {
            let delay = at.with_timezone(&chrono::Utc) - now;
            u64::try_from(delay.num_milliseconds().max(0)).unwrap_or_default()
        });
    Some(AcpEvent::TurnRetrying {
        message,
        error_status,
        attempt,
        max_retries: None,
        retry_delay_ms,
        echoed_in_reply: false,
        echoed_text: None,
    })
}
