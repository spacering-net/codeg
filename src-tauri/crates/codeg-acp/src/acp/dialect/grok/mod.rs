//! ACP dialect for grok (`grok agent stdio`).
//!
//! Grok speaks standard ACP for its conversation and keeps everything else on
//! a private channel: compaction results, sub-agent lifecycles, background
//! workflows and its own end of a turn ride `_x.ai/session_notification` /
//! `_x.ai/session/update` ([`GROK_EXT_UPDATE_METHODS`]); the prompt id and the
//! cumulative token count ride the outer `_meta` of ordinary updates; MCP
//! calls come wrapped in a `use_tool` envelope. Its model and effort pickers
//! come in the session answer's `_meta` (`x.ai/sessionConfig`), are moved with
//! `session/set_model`, and are refreshed by a catalog broadcast
//! ([`selectors`]). Each hook below reads one of those, in the submodule named
//! after the area.
//!
//! A launch on a model provider of codeg's runs in a view of Grok's folder
//! that has the provider's models ([`provider`]).
//!
//! A message for the running turn, going back to an earlier message and a fork
//! are requests of its own too ([`session`]).
//!
//! What stays in `connection` (see the dialect inventory): the
//! `_x.ai/ask_user_question` / `_x.ai/exit_plan_mode` request handlers, which
//! park a card on the user, and the loop that opens and ends the turns grok
//! runs on its own from what [`turns`] reads and [`AgentTurns`] remembers.

use serde_json::{json, Map, Value};

use super::{
    run_in_view, AcpDialect, AgentTurns, AsyncTaskDelta, BoxFuture, CallLimit, ConnectionFrame,
    DialectHost, DialectState, FrameFlag, HandshakeFlag, InitInfo, Launch, LaunchChannel,
    PromptCapabilitiesInfo, PromptInputBlock, RawFrame, SelectorFlag, SelectorSource,
    SessionCapability, SessionEvents, SessionFork, SetterOutcome, SharedState, Spawn, ToolEdit,
    ToolFrame, TurnFrame,
};
use crate::acp::connection::SteerOutcome;
use crate::acp::error::AcpError;
use crate::acp::fork::ForkPoint;
use crate::acp::provider_binding::LaunchProvider;
use crate::acp::rewind::RewindOutcome;
use crate::acp::session_state::SessionState;
use crate::acp::types::{AcpEvent, SessionConfigOptionInfo};
use crate::drivers::{CODEG_MCP_CALL_LIMIT, CODEG_MCP_SERVER};
use crate::models::agent::AgentType;
use crate::models::message::MessageTurn;

pub(crate) mod ext;
pub(crate) mod launch;
pub(crate) mod memory;
pub(crate) mod prompt;
pub(crate) mod provider;
pub(crate) mod selectors;
pub(crate) mod session;
pub(crate) mod tools;
pub(crate) mod turns;
pub(crate) mod usage;

#[cfg(test)]
pub(crate) mod selector_tests;
#[cfg(test)]
mod tests;

use self::memory::GrokMemory;

/// The JSON-RPC methods grok uses for its private, namespaced session updates.
/// Both share the standard `session/update` envelope (`params.update.
/// sessionUpdate` + fields, verified live against grok 0.2.111) but carry
/// variants the typed ACP pipeline can't deserialize, so codeg drops them.
pub(crate) const GROK_EXT_UPDATE_METHODS: [&str; 2] =
    ["_x.ai/session_notification", "_x.ai/session/update"];

/// Whether `frame` is on one of grok's private update methods.
fn is_grok_ext_frame(frame: &RawFrame<'_>) -> bool {
    GROK_EXT_UPDATE_METHODS.contains(&frame.method)
}

/// A trimmed non-blank string field, or `None`. Blank is treated as absent so a
/// whitespace-only value can't blank out a good one (the reading the shared
/// async-task merge gives these fields).
fn trimmed_str(value: Option<&Value>) -> Option<String> {
    let s = value?.as_str()?.trim();
    (!s.is_empty()).then(|| s.to_string())
}

pub struct Grok;

impl AcpDialect for Grok {
    // -- launch ------------------------------------------------------------

    /// Grok's root-level flags, ahead of the recipe's `agent stdio` (see
    /// [`launch::grok_root_args`]).
    fn launch_root_args(&self, launch: &Launch<'_>, recipe: &[&str]) -> Option<Vec<String>> {
        Some(launch::grok_root_args(launch, recipe))
    }

    /// The `grok login` subscription keeps an inherited `XAI_API_KEY` off the
    /// launch ([`launch::apply_grok_env_policy`]). A binary launch always
    /// applies it; an npx or uvx launch only for a custom agent, the one that
    /// can carry the panel's knob there. A launch on a model provider has the
    /// home of its view, and neither a login nor a key of xAI's.
    fn launch_env(&self, launch: &Launch<'_>, env: &mut Vec<(String, String)>) -> bool {
        if run_in_view(launch, "GROK_HOME", env) {
            return true;
        }
        let applies = match launch.channel {
            LaunchChannel::Binary => true,
            LaunchChannel::Npx | LaunchChannel::Uvx => launch.agent.is_custom(),
            LaunchChannel::System => false,
        };
        if applies {
            launch::apply_grok_env_policy(env, launch.knob_env);
        }
        applies
    }

    /// The built-in's only: a custom agent has no model provider of codeg's.
    fn seed_session_state(&self, spawn: &Spawn<'_>, state: &mut SessionState) -> bool {
        if spawn.agent.is_custom() {
            return false;
        }
        state.launch_provider = LaunchProvider::of(spawn.runtime_env);
        state.launch_provider.is_some()
    }

    // -- handshake ---------------------------------------------------------

    /// Grok's initialize long advertised `image: false` — the coding model
    /// cannot see pixels. Native ACP `image` blocks nevertheless run its
    /// image-describe sidecar. An image-mime `resource` blob does not: grok
    /// dumps it as `<file_contents type="binary">` and the model only gets a
    /// path. Advertise `image: true` so the composer sends Image blocks.
    ///
    /// Measured live against 0.2.112, 1.0.0 and 1.0.3: every one of them still
    /// advertises `image: false`, accepts a native `image` block anyway, and
    /// answers correctly about the pixels — while the same bytes as a resource
    /// blob make the model invent an answer. The advertisement was wrong for as
    /// long as codeg had supported grok, so this is deliberately NOT
    /// version-gated, and it stays correct now that grok advertises the truth
    /// (1.0.70 answers `image: true`, where 1.0.62 still answered `false`): an
    /// older grok on the user's PATH still needs it. Deliberately no pinned
    /// version named here either — `registry.rs` moves on its own schedule, and
    /// a claim about "the pinned version" rots at the next bump.
    ///
    /// This bit says only that grok takes image blocks AT ALL — it decodes just
    /// some formats, which is a per-mime question a single capability cannot
    /// answer, so [`prompt::normalize_grok_image_blocks`] settles that
    /// separately at dispatch.
    fn prompt_capabilities(&self, capabilities: PromptCapabilitiesInfo) -> PromptCapabilitiesInfo {
        PromptCapabilitiesInfo {
            image: true,
            ..capabilities
        }
    }

    /// Grok advertises none of the three. Going back and forking go by the
    /// numbers in Grok's own history, and a custom agent's history is codeg's.
    fn session_capability(
        &self,
        capability: SessionCapability,
        init: &InitInfo<'_>,
    ) -> Option<bool> {
        Some(capability == SessionCapability::Steer || !init.agent.is_custom())
    }

    /// Grok reads its MCP servers from `~/.grok/config.toml`
    /// (`[mcp_servers.<name>]`), which codeg's MCP page manages.
    fn handshake_flag(
        &self,
        flag: HandshakeFlag,
        _agent: AgentType,
        _init: Option<&InitInfo<'_>>,
    ) -> bool {
        flag == HandshakeFlag::ReadsOwnMcpConfig
    }

    /// Grok takes it by the server's name in `_meta.mcpConfig` of
    /// `session/new`, `session/load` and `session/resume`; without it a call
    /// ends after 6000 seconds.
    fn codeg_mcp_call_limit(&self) -> Option<CallLimit> {
        let limit = CODEG_MCP_CALL_LIMIT.as_millis() as u64;
        Some(CallLimit::Request(Map::from_iter([(
            "mcpConfig".to_owned(),
            json!({ CODEG_MCP_SERVER: { "toolTimeoutMs": limit } }),
        )])))
    }

    // -- sessions and selectors --------------------------------------------

    /// Grok's selectors come in the session response's `_meta`
    /// (`x.ai/sessionConfig`), with per-model effort data in its `models`.
    fn selector_flag(&self, flag: SelectorFlag) -> bool {
        flag == SelectorFlag::ReadsSessionMeta
    }

    /// The pickers out of `x.ai/sessionConfig` (see
    /// [`selectors::establish_grok_selectors`]). Without one the standard
    /// establishment takes over, which for grok emits an empty list.
    fn establish_selectors<'a>(
        &'a self,
        host: &'a dyn DialectHost,
        source: SelectorSource<'a>,
    ) -> Option<BoxFuture<'a, ()>> {
        let picker = selectors::GrokPicker::from_answer(&source)?;
        Some(Box::pin(selectors::establish_grok_selectors(
            host, source, picker,
        )))
    }

    fn source_refusal(
        &self,
        state: &SessionState,
        opened: Result<&[SessionConfigOptionInfo], &agent_client_protocol::Error>,
    ) -> Option<String> {
        provider::refusal(state.launch_provider.as_ref()?, state.agent_type, opened)
    }

    /// Both pickers go out as `session/set_model` (see
    /// [`selectors::set_grok_config_option`]); grok has no other option.
    fn set_config_option<'a>(
        &'a self,
        host: &'a dyn DialectHost,
        session_id: &'a str,
        config_id: &'a str,
        value_id: &'a str,
    ) -> Option<BoxFuture<'a, Result<SetterOutcome, agent_client_protocol::Error>>> {
        Some(Box::pin(selectors::set_grok_config_option(
            host, session_id, config_id, value_id,
        )))
    }

    // -- updates and tools -------------------------------------------------

    /// The ask-user stream (dropped), the `use_tool` envelope (peeled) and the
    /// `spawn_subagent` lifecycle (tracked); see [`tools::grok_tool_frame`].
    fn tool_frame<'a>(
        &'a self,
        frame: ToolFrame<'a>,
        state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, ToolEdit>> {
        Some(tools::grok_tool_frame(
            frame,
            state,
            memory.get_or_default::<GrokMemory>(),
        ))
    }

    /// Grok's structured `rawOutput` would shadow `content` and render empty;
    /// take the parity path (see [`tools::grok_live_tool_output`]).
    fn tool_output(
        &self,
        _tool_call_id: &str,
        content: Option<&str>,
        raw_output: &Option<Value>,
        _memory: &mut DialectState,
    ) -> Option<Option<String>> {
        Some(tools::grok_live_tool_output(
            &content.map(str::to_string),
            raw_output,
        ))
    }

    /// Grok's private updates: a sub-agent's lifecycle, else a compaction
    /// outcome or a dropped image (with the coded error a failed compaction
    /// card is accompanied by). Every frame on those methods is grok's, so one
    /// no mapper reads is taken too, emitting nothing — which is also what
    /// keeps the unrecognized-method log quiet about them.
    fn ext_notification(
        &self,
        frame: &RawFrame<'_>,
        turn_active: bool,
        memory: &mut DialectState,
    ) -> Option<Vec<AcpEvent>> {
        if !is_grok_ext_frame(frame) {
            return None;
        }
        let events = ext::map_grok_subagent_notification(
            frame,
            turn_active,
            memory.get_or_default::<GrokMemory>(),
        );
        if !events.is_empty() {
            return Some(events);
        }
        let Some(event) = ext::map_grok_ext_notification(frame) else {
            return Some(Vec::new());
        };
        let companion = crate::acp::connection::compaction_failure_error(&event, AgentType::Grok);
        Some(std::iter::once(event).chain(companion).collect())
    }

    /// Grok's model catalog broadcast (see
    /// [`selectors::apply_grok_model_catalog`]).
    fn connection_frame<'a>(
        &'a self,
        frame: RawFrame<'a>,
        events: &'a dyn SessionEvents,
    ) -> Option<BoxFuture<'a, ConnectionFrame>> {
        if frame.method != selectors::GROK_MODELS_UPDATE_METHOD {
            return None;
        }
        Some(Box::pin(async move {
            selectors::apply_grok_model_catalog(events, frame.params).await;
            ConnectionFrame::Taken(Vec::new())
        }))
    }

    /// A background workflow's row (see [`ext::grok_workflow_task_delta`]).
    fn background_task(&self, frame: &RawFrame<'_>) -> Option<AsyncTaskDelta> {
        ext::grok_workflow_task_delta(frame)
    }

    /// The frames [`ext::map_grok_ext_notification`] renders are turn output:
    /// a `/compact` turn emits only these and no standard
    /// `agent_message_chunk`, so without this its `end_turn` would be
    /// reclassified as `"empty"` and re-surfaced as a spurious error (and a
    /// turn whose only output was a dropped image reports THAT). Every one of
    /// them is also dropped from a `session/load` replay: they describe a PAST
    /// session — an alert would report something as happening now, and a
    /// compaction card would anchor into `live_message` outside any turn —
    /// while grok's transcript, compaction cards included, comes from its own
    /// session log (`parsers::grok`). Reusing the mapper keeps both sets from
    /// drifting away from what actually emits.
    fn frame_flag(&self, flag: FrameFlag, frame: &RawFrame<'_>) -> bool {
        match flag {
            FrameFlag::TurnOutput | FrameFlag::SkippedOnReplay => {
                ext::map_grok_ext_notification(frame).is_some()
            }
            FrameFlag::Internal => false,
        }
    }

    // -- requests ----------------------------------------------------------

    /// Every attached image on the carriage grok can read (see
    /// [`prompt::normalize_grok_image_blocks`]).
    fn prompt_blocks(&self, blocks: Vec<PromptInputBlock>) -> Vec<PromptInputBlock> {
        prompt::normalize_grok_image_blocks(blocks)
    }

    // -- turns -------------------------------------------------------------

    /// Grok's own `turn_completed`, and the prompt id its updates carry (see
    /// [`turns::grok_turn_frame`]).
    fn turn_frame(&self, frame: &RawFrame<'_>) -> Option<TurnFrame> {
        turns::grok_turn_frame(frame)
    }

    /// Spawn bookkeeping scoped to one turn: progress eligibility (a prior
    /// turn's background child must never tick into THIS turn's live message)
    /// and the un-paired pending queue (a spawn whose `subagent_spawned` never
    /// arrived — aborted turn — must not mispair with the next turn's first
    /// spawn). The subagent→call map, seen and settled sets persist:
    /// background children legitimately span turns. So do the turns and the
    /// usage, which are about more than this one.
    fn turn_started(&self, memory: &mut DialectState) {
        let grok = memory.get_or_default::<GrokMemory>();
        grok.progress_eligible.clear();
        grok.pending_spawn_ids.clear();
    }

    /// The turns whose frames [`Self::turn_frame`] tells apart.
    fn agent_turns<'m>(&self, memory: &'m mut DialectState) -> Option<&'m mut AgentTurns> {
        Some(&mut memory.get_or_default::<GrokMemory>().turns)
    }

    /// Grok names the prompt on its response as well: the id this turn's late
    /// frames will carry.
    fn response_prompt_id(&self, meta: Option<&Map<String, Value>>) -> Option<String> {
        turns::grok_response_prompt_id(meta)
    }

    fn classify_failure(
        &self,
        error: &agent_client_protocol::Error,
    ) -> Option<codeg_protocol::agent::Failure> {
        provider::key_refused(error)
    }

    // -- usage -------------------------------------------------------------

    /// Grok's cumulative token count off the outer `_meta` (see
    /// [`usage::GrokUsage::step`]).
    fn live_usage(&self, frame: &RawFrame<'_>, memory: &mut DialectState) -> Option<(u64, u64)> {
        memory.get_or_default::<GrokMemory>().usage.step(frame)
    }

    /// The window of the model the session runs on, resolved once at turn
    /// start — the model can't change mid-turn (see
    /// [`usage::grok_current_model_context_window`]).
    fn turn_window_usage<'a>(
        &'a self,
        state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, Option<(u64, u64)>>> {
        Some(Box::pin(async move {
            let window = usage::grok_current_model_context_window(state).await;
            memory
                .get_or_default::<GrokMemory>()
                .usage
                .turn_started(window)
        }))
    }

    // -- steering, rewinding and forking -----------------------------------

    /// See [`session::interject`].
    fn steer<'a>(
        &'a self,
        host: &'a dyn DialectHost,
        session_id: &'a str,
        blocks: &'a [PromptInputBlock],
    ) -> Option<BoxFuture<'a, Result<SteerOutcome, agent_client_protocol::Error>>> {
        Some(Box::pin(session::interject(host, session_id, blocks)))
    }

    /// See [`session::rewind`].
    fn rewind<'a>(
        &'a self,
        host: &'a dyn DialectHost,
        session_id: &'a str,
        message_id: &'a str,
    ) -> Option<BoxFuture<'a, Result<RewindOutcome, agent_client_protocol::Error>>> {
        Some(Box::pin(session::rewind(host, session_id, message_id)))
    }

    /// See [`session::fork`].
    fn fork<'a>(
        &'a self,
        host: &'a dyn DialectHost,
        fork: SessionFork<'a>,
    ) -> Option<BoxFuture<'a, Result<String, agent_client_protocol::Error>>> {
        Some(Box::pin(session::fork(host, fork)))
    }

    /// See [`session::fork_point`].
    fn fork_point(
        &self,
        turns: &[MessageTurn],
        turn_id: &str,
    ) -> Option<Result<ForkPoint, AcpError>> {
        session::fork_point(turns, turn_id)
    }
}
