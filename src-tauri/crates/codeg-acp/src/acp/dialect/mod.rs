//! `AcpDialect`: per-agent quirks of ACP agents, moved out of `connection` (DESIGN
//! §2.6). The trait and dispatch are task A6's; each agent file is its dialect task's.
//!
//! # Which dialect a connection speaks
//!
//! [`dialect_for`] answers once per connection: a built-in agent gets its own
//! kind's dialect, a custom agent the dialect of the CLI its launch recipe runs
//! ([`crate::acp::agent_family::builtin_family`]; a custom recipe running `agy
//! acp` gets [`antigravity::Antigravity`]). Claude Code, Codex and Pi no longer
//! speak ACP, so their kinds — and a custom recipe still running one of their
//! retired adapters, which the family table leaves `Custom` — get [`Generic`],
//! as does every agent codeg cannot identify. `run_connection` and
//! `run_conversation_loop` resolve it once at their top; a helper that is handed
//! only the agent type resolves it with the same call (a `match` for a
//! built-in, one registry read for a custom agent — the read `builtin_family`
//! already did at those sites).
//!
//! # The hook pattern
//!
//! Every method has a default that changes nothing (`None`, `false`, an empty
//! value, or its input handed back), and [`Generic`] keeps every default, so a
//! call is inert until a dialect implements it. Each call site in
//! `acp/connection/**` calls its hook **in addition to** the agent branch that
//! is still there, in one of three shapes, chosen so that implementing the hook
//! never applies a quirk twice:
//!
//! 1. **Value hooks** (`Option<T>`): `if let Some(x) = dialect.hook(..) { x }
//!    else { <existing branch> }`. Mutating hooks that answer `bool` ("handled")
//!    read the same way: `if !dialect.hook(.., &mut target) { <existing
//!    branch> }`. Async hooks answer `Option<BoxFuture<..>>`: `Some` is awaited
//!    in place of the branch.
//! 2. **Flags** (`*_flag(..) -> bool`): `dialect.flag(F) || <existing kind
//!    check>`, or `!(dialect.flag(F) || agent_type == X)` for a negative gate.
//!    An `||` is idempotent, so there is no else-branch to delete, only the
//!    kind check.
//! 3. **Passthrough hooks** (`fn hook(&self, x: T) -> T`): applied on top of
//!    the existing result. Each is idempotent for the quirks it replaces.
//!
//! A dialect task's job at a site is therefore: implement the hook for its
//! kinds, then delete its agent's arm of the else-branch (or its kind from the
//! `||` / `matches!`). A branch shared by several agents goes when the task
//! removing its last agent deletes it (the inventory names that task). The
//! sites are listed per owning task in `notes/dialect-inventory.md`.
//!
//! # What a hook may see
//!
//! Plain data: JSON values, contract types (`AcpEvent`, `AcpError`,
//! `SessionState`), and the small context structs below. Never a
//! `ConnectionTo`: a hook that has to talk to its agent does it through
//! [`AgentRequests`] (a request by method name, `connection/raw_request.rs`),
//! one that emits through [`SessionEvents`], and one that drives the session's
//! selectors through [`DialectHost`], which is both plus the connection's
//! standard selector pipeline. Memory a dialect keeps across frames lives in
//! [`DialectState`], which the connection owns and hands back.
//! Nothing here is ACP-v1-only (R11d): frames are read as JSON, and the few
//! schema types that appear are the ones v1 and v2 share.

use std::any::Any;
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use agent_client_protocol::schema::v1::{
    SessionConfigOption, SessionModeState, ToolCallContent, ToolCallLocation,
};
use serde_json::{Map, Value};
use tokio::sync::RwLock;

use crate::acp::connection::{SetterOutcome, SteerOutcome};
use crate::acp::error::AcpError;
use crate::acp::feedback::{FeedbackItem, MidTurnAdapter};
use crate::acp::fork::ForkPoint;
use crate::acp::question::ElicitationPeer;
use crate::acp::rewind::RewindOutcome;
use crate::acp::session_state::SessionState;
use crate::acp::types::{
    AcpEvent, AsyncTaskDelta, PromptCapabilitiesInfo, PromptInputBlock, SessionConfigOptionInfo,
    SessionNotice,
};
use crate::acp::zcode_turn::TurnMetrics;
use crate::agents::home_view;
use crate::models::agent::AgentType;
use crate::models::message::MessageTurn;

pub mod antigravity;
pub mod cline;
pub mod codebuddy;
pub mod command_code;
pub mod copilot;
pub mod cursor;
pub mod deepseek;
pub mod gemini;
pub mod grok;
pub mod hermes;
pub mod kimi_code;
pub mod kiro;
pub mod minimax;
pub mod openclaw;
pub mod opencode;
pub mod qoder;
pub(crate) mod selectors;
pub mod trae;
pub mod zcode;

/// The future an async hook answers with.
pub type BoxFuture<'a, T> = futures::future::BoxFuture<'a, T>;

/// The session state a connection shares with its loops and handlers.
pub type SharedState = Arc<RwLock<SessionState>>;

/// A JSON-RPC request to the agent by method name, answered with the raw
/// result. The method goes out verbatim: no `_` is added, so standard methods
/// (`auth/status`, `session/options`, `session/set_title`) and extensions
/// (`_kiro.dev/commands/execute`) go the same way.
pub trait AgentRequests: Send + Sync {
    fn request<'a>(
        &'a self,
        method: &'a str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value, agent_client_protocol::Error>>;
}

/// Builds an event from the session state it is about to be applied to; `None`
/// emits nothing. See [`SessionEvents::emit_built`].
pub type BuildEvent<'a> = Box<dyn FnOnce(&mut SessionState) -> Option<AcpEvent> + Send + 'a>;

/// What a hook that shows something can reach: the session state and the
/// conversation's event stream. No requests: a frame hook runs on the
/// connection's dispatch loop, where waiting for the agent's answer would keep
/// that very answer from being read.
pub trait SessionEvents: Send + Sync {
    /// Emit `event` to the conversation, sequenced like every other event.
    fn emit<'a>(&'a self, event: AcpEvent) -> BoxFuture<'a, ()>;
    /// Emit the event `build` makes of the session state, under the lock that
    /// applies it: no other writer gets in between what `build` read and what
    /// it writes, so an edit of something already on screen decides there
    /// whether it still stands, and one that does not answers `None`. Returns
    /// whether an event went out. The broadcast itself follows the lock's
    /// release. What `build` changes in the state stands either way.
    fn emit_built<'a>(&'a self, build: BuildEvent<'a>) -> BoxFuture<'a, bool>;
    fn state(&self) -> &SharedState;
}

/// What an async hook that drives the session's selectors can reach: its
/// agent, the session, and the connection's standard selector pipeline, for
/// the options the agent does take the standard way.
pub trait DialectHost: AgentRequests + SessionEvents {
    /// Set a config option with the standard setter
    /// (`session/set_config_option`, after a `session/set_mode` where
    /// [`SelectorFlag::ModeAlsoViaSetMode`] asks for one) and emit the list the
    /// agent answers with. The outcome is read off that answer.
    fn set_standard_option<'a>(
        &'a self,
        session_id: &'a str,
        config_id: &'a str,
        value_id: &'a str,
    ) -> BoxFuture<'a, Result<SetterOutcome, agent_client_protocol::Error>>;
    /// Replay `source`'s saved mode and config values during establishment,
    /// the way every standard agent's are, and hand back the option list the
    /// session ends up with, not emitted yet. A dialect that restores some of
    /// them on its own channels leaves those out of `source`.
    fn replay_preferences<'a>(
        &'a self,
        source: SelectorSource<'a>,
    ) -> BoxFuture<'a, Vec<SessionConfigOption>>;
    /// Emit the option list an establishment settled on, filtered and shaped
    /// ([`AcpDialect::shape_config_options`]) like every other one.
    fn emit_options<'a>(&'a self, options: Vec<SessionConfigOption>) -> BoxFuture<'a, ()>;
}

/// Memory a dialect keeps for one connection, across frames and turns. The
/// connection holds one per conversation loop and hands it to the hooks that
/// take it; a dialect stores one value of its own type in it.
#[derive(Default)]
pub struct DialectState {
    slot: Option<Box<dyn Any + Send + Sync>>,
}

impl DialectState {
    /// The dialect's value, created on first use. A value of another type (never
    /// the case for one connection's dialect) is replaced.
    pub fn get_or_default<T: Any + Send + Sync + Default>(&mut self) -> &mut T {
        if !self.slot.as_ref().is_some_and(|slot| slot.is::<T>()) {
            self.slot = Some(Box::new(T::default()));
        }
        match self.slot.as_mut().and_then(|slot| slot.downcast_mut::<T>()) {
            Some(value) => value,
            None => unreachable!("the slot was just filled with a T"),
        }
    }

    /// The dialect's value, if one was stored.
    pub fn get<T: Any>(&self) -> Option<&T> {
        self.slot.as_ref().and_then(|slot| slot.downcast_ref::<T>())
    }

    /// Forget whatever was stored.
    pub fn clear(&mut self) {
        self.slot = None;
    }
}

impl std::fmt::Debug for DialectState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DialectState")
            .field("filled", &self.slot.is_some())
            .finish()
    }
}

/// The turns an agent names by prompt id, as far as the connection has to tell
/// them apart: the one the agent is running on its own, and the ones that are
/// over. A dialect whose [`AcpDialect::turn_frame`] reads prompt ids keeps one
/// in its memory and hands it out through [`AcpDialect::agent_turns`].
#[derive(Debug, Default)]
pub struct AgentTurns {
    /// The prompt id of the turn the agent is running on its own that the idle
    /// loop is rendering; `None` when none is open. Paired with
    /// `SessionState::agent_initiated_turn`, which keeps that turn's end off
    /// the prompt gate.
    open: Option<String>,
    /// The prompt id of every turn this session has seen END: ones codeg
    /// started (read off their frames and responses), and agent-initiated ones
    /// it closed. Frames the agent still delivers for them afterwards must
    /// neither open a turn nor end one. Every one, not the latest: a prompt
    /// that answers at once (a slash command) can end while an earlier turn's
    /// frames are still queued, and nothing marks when those have drained. One
    /// short id per turn is nothing to keep for a session's life.
    ended: HashSet<String>,
    /// The turn announced last and the message it answers
    /// ([`TurnFrame::Announced`]), until it is on screen.
    announced: Option<(String, String)>,
    /// The notes ([`FeedbackItem::id`]) that got a turn of their own.
    late: HashSet<String>,
}

impl AgentTurns {
    /// The prompt id of the agent-initiated turn on screen.
    pub fn open(&self) -> Option<&str> {
        self.open.as_deref()
    }

    /// Whether a frame of `prompt_id` may open an agent-initiated turn: none is
    /// open, and that one is not over.
    pub fn may_start(&self, prompt_id: &str) -> bool {
        self.open.is_none() && !self.ended.contains(prompt_id)
    }

    /// The agent-initiated turn `prompt_id` is on screen now.
    pub fn start(&mut self, prompt_id: String) {
        self.open = Some(prompt_id);
    }

    /// The agent will run a turn `prompt_id` for `message`.
    pub fn announce(&mut self, prompt_id: &str, message: String) {
        self.announced = Some((prompt_id.to_string(), message));
    }

    /// Which of `notes`, in the order they were sent, the turn on screen was
    /// announced for: it came too late for the turn it was sent into. Every
    /// note is named once.
    pub fn late_note<'a>(&mut self, notes: &'a [FeedbackItem]) -> Option<&'a FeedbackItem> {
        let open = self.open.as_deref()?;
        let announced = &mut self.announced;
        let (_, message) = announced.take_if(|(prompt_id, _)| prompt_id.as_str() == open)?;
        let flat = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let message = flat(&message);
        let left: Vec<&FeedbackItem> = notes
            .iter()
            .filter(|note| !self.late.contains(&note.id))
            .collect();
        // More can have gone out after the note's own words, and a note of
        // nothing but images has none.
        let says_it = left
            .iter()
            .copied()
            .filter(|note| message.starts_with(&flat(&note.text)))
            .max_by_key(|note| note.text.len());
        let note = says_it.or(left.last().copied())?;
        self.late.insert(note.id.clone());
        Some(note)
    }

    /// Close the agent-initiated turn on screen and remember it as over, so a
    /// frame the agent flushes after its end can't reopen it. `false` when none
    /// was open.
    pub fn finish(&mut self) -> bool {
        match self.open.take() {
            Some(prompt_id) => {
                self.ended.insert(prompt_id);
                true
            }
            None => false,
        }
    }

    /// Record that the turn `prompt_id` is over, or is one of codeg's own.
    pub fn note_ended(&mut self, prompt_id: &str) {
        if !self.ended.contains(prompt_id) {
            self.ended.insert(prompt_id.to_string());
        }
    }
}

/// A notification as it came off the wire, before the typed pipeline.
#[derive(Debug, Clone, Copy)]
pub struct RawFrame<'a> {
    pub method: &'a str,
    pub params: &'a Value,
}

impl RawFrame<'_> {
    /// `params.update.sessionUpdate`, for a `session/update`-shaped frame.
    pub fn session_update_kind(&self) -> Option<&str> {
        self.params.get("update")?.get("sessionUpdate")?.as_str()
    }
}

// ---------------------------------------------------------------------------
// Launch and spawn
// ---------------------------------------------------------------------------

/// How the registry entry being launched is distributed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchChannel {
    Npx,
    Binary,
    Uvx,
    System,
}

/// One launch being built (`connection/launch.rs` `build_agent`).
#[derive(Debug, Clone, Copy)]
pub struct Launch<'a> {
    /// The agent's identity: the built-in kind, or `Custom(id)`.
    pub agent: AgentType,
    /// The built-in CLI the recipe runs (`builtin_family`).
    pub family: AgentType,
    pub channel: LaunchChannel,
    /// The codeg-side knobs this launch reads (`launch_knob_env`).
    pub knob_env: &'a BTreeMap<String, String>,
    /// The settings row's environment (a built-in's knobs).
    pub runtime_env: &'a BTreeMap<String, String>,
    pub cwd: &'a Path,
}

/// Whatever a dialect's [`AcpDialect::prepare_launch`] wants back in
/// [`AcpDialect::launch_program`] (ZCode's validated Node runtime, say).
#[derive(Default)]
pub struct LaunchPrep {
    carried: Option<Box<dyn Any + Send>>,
}

impl LaunchPrep {
    pub fn carrying<T: Any + Send>(value: T) -> Self {
        Self {
            carried: Some(Box::new(value)),
        }
    }

    /// Take the carried value back, if it is a `T`.
    pub fn take<T: Any + Send>(&mut self) -> Option<T> {
        let carried = self.carried.take()?;
        match carried.downcast::<T>() {
            Ok(value) => Some(*value),
            Err(other) => {
                self.carried = Some(other);
                None
            }
        }
    }
}

impl std::fmt::Debug for LaunchPrep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchPrep")
            .field("carrying", &self.carried.is_some())
            .finish()
    }
}

/// A connection being spawned (`connection/mod.rs` `spawn_agent_connection`).
#[derive(Debug, Clone, Copy)]
pub struct Spawn<'a> {
    pub agent: AgentType,
    pub family: AgentType,
    pub knob_env: &'a BTreeMap<String, String>,
    pub runtime_env: &'a BTreeMap<String, String>,
    pub cwd: &'a Path,
    /// The session being reopened, `None` for a new one.
    pub session_id: Option<&'a str>,
}

// ---------------------------------------------------------------------------
// Handshake
// ---------------------------------------------------------------------------

/// What `initialize` told codeg about the agent.
#[derive(Debug, Clone, Copy)]
pub struct InitInfo<'a> {
    pub agent: AgentType,
    /// `agentInfo.name` / `agentInfo.version`.
    pub agent_name: Option<&'a str>,
    pub agent_version: Option<&'a str>,
    /// The `initialize` response's own `_meta`.
    pub meta: Option<&'a Map<String, Value>>,
    /// `agentCapabilities._meta`.
    pub capabilities_meta: Option<&'a Map<String, Value>>,
}

/// What a dialect adds to the `initialize` client capabilities.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ClientCapabilityExtras {
    /// Advertise form elicitation (`elicitation.form`).
    pub elicitation_form: bool,
    /// Advertise `session.notices`.
    pub session_notices: bool,
    /// Advertise `session.compaction`.
    pub session_compaction: bool,
    /// Extra `clientCapabilities._meta` keys.
    pub meta: Map<String, Value>,
}

/// An `authenticate` to run between `initialize` and the first session request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeAuth {
    pub method_id: String,
    pub timeout: std::time::Duration,
    /// A failure (or timeout) fails the handshake instead of being logged and
    /// carried past: the session would otherwise open on whatever login the
    /// agent had cached.
    pub required: bool,
}

/// A session capability whose advertisement a dialect overrides. What the
/// agent then answers "method not found" to is off for the rest of the
/// connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionCapability {
    /// `session/fork`, or [`AcpDialect::fork`].
    Fork,
    /// `_session/rewind`, or [`AcpDialect::rewind`].
    Rewind,
    /// A message into the running turn through [`AcpDialect::steer`].
    Steer,
}

/// The fork [`AcpDialect::fork`] makes.
#[derive(Debug, Clone, Copy)]
pub struct SessionFork<'a> {
    pub session_id: &'a str,
    pub cwd: &'a str,
    /// The reply to fork after; `None` forks at the tail.
    pub point: Option<&'a ForkPoint>,
}

/// Facts of the handshake that are one agent's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandshakeFlag {
    /// The agent's `interaction_<hex>` questions are bridged into the question
    /// card (`SessionState::antigravity_interactions`).
    BridgesInteractionQuestions,
    /// A declined interaction question ends the turn
    /// (`SessionState::antigravity_skip_cancels_turn`).
    SkipCancelsTurn,
    /// The running adapter keeps the task store the trajectory watch reads
    /// (`SessionState::antigravity_sessions_dir` survives the handshake).
    KeepsTaskStore,
    /// The injected codeg-mcp server must load eagerly
    /// (`keep_antigravity_codeg_mcp_eager`).
    EagerCodegMcp,
    /// The agent reports a goal but takes no goal-control request, so its goal
    /// cards offer no controls.
    NoGoalControls,
    /// The agent takes no MCP servers on the wire (`agent_delivers_wire_mcp`).
    NoWireMcp,
    /// The agent reads the MCP servers from its own config file
    /// (`agent_reads_own_mcp_config`).
    ReadsOwnMcpConfig,
    /// The agent opens none of its sessions again: what is said in one after a
    /// restart starts from nothing.
    OpensNoSessionAgain,
}

// ---------------------------------------------------------------------------
// Sessions and selectors
// ---------------------------------------------------------------------------

/// A new session's first establishment, before any prompt
/// (`connection/session_open.rs` `configure_new_session`).
#[derive(Debug, Clone, Copy)]
pub struct SessionGate<'a> {
    pub session_id: &'a str,
    /// The ids of the modes the new session lists.
    pub available_modes: &'a [String],
    pub preferred_mode: Option<&'a str>,
    pub preferred_config: &'a BTreeMap<String, String>,
}

/// What a session gate settled.
#[derive(Debug, Clone, PartialEq)]
pub struct GatedSession {
    /// The config options the gate's last answer listed (raw JSON, as
    /// `configOptions` is on the wire); `None` keeps the session's own.
    pub config_options: Option<Value>,
    /// The preferences establishment then replays.
    pub preferred_config: BTreeMap<String, String>,
}

/// Everything selector establishment starts from
/// (`apply_and_emit_session_config_options`).
#[derive(Debug, Clone, Copy)]
pub struct SelectorSource<'a> {
    pub session_id: &'a str,
    /// The session response's `_meta`.
    pub meta: Option<&'a Map<String, Value>>,
    /// The session response's `models`, where it was captured raw.
    pub models: Option<&'a Value>,
    /// The session response's `modes`.
    pub modes: Option<&'a SessionModeState>,
    pub preferred_mode_id: Option<&'a str>,
    pub preferred_config_values: &'a BTreeMap<String, String>,
    pub initial_config_options: &'a [SessionConfigOption],
}

/// Selector facts that are one agent's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectorFlag {
    /// Establishment reads the session response's `_meta` (Grok's
    /// `x.ai/sessionConfig`).
    ReadsSessionMeta,
    /// `session/load` is sent untyped so its `models` can be read
    /// (`send_capturing_models`).
    CapturesLoadModels,
    /// The new-session gate's confirmed mode is announced as the mode.
    AnnouncesGatedMode,
    /// The saved mode is not replayed after the new-session gate applied it.
    NoModeReplayAfterGate,
    /// A `mode` config option goes out as `session/set_mode` first.
    ModeAlsoViaSetMode,
    /// The session's flat model list offers values its model selector no longer
    /// lists (`session_model_list_offers`).
    ModelListOffersValues,
    /// A saved model is set also when the session already reports it: until
    /// one is set, the next turn may run on another than the one reported.
    AlwaysSetsModel,
}

// ---------------------------------------------------------------------------
// Updates and tools
// ---------------------------------------------------------------------------

/// Which chunk stream a [`ChunkFrame`] is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkStream {
    Message,
    Thought,
}

/// A text chunk of the reply or the reasoning.
#[derive(Debug, Clone, Copy)]
pub struct ChunkFrame<'a> {
    pub agent: AgentType,
    pub stream: ChunkStream,
    pub text: &'a str,
    pub message_id: Option<&'a str>,
    pub meta: Option<&'a Map<String, Value>>,
}

/// What a dialect made of a chunk.
#[derive(Debug, Default, Clone)]
pub struct ChunkEdit {
    /// Drop the chunk (after emitting `events`).
    pub drop: bool,
    /// Events emitted before the chunk (or instead of it, with `drop`).
    pub events: Vec<AcpEvent>,
    /// The tool call whose card the chunk belongs inside.
    pub parent_tool_call_id: Option<String>,
}

/// A tool-call frame, borrowed from the opening `tool_call` or a
/// `tool_call_update` so a dialect can edit it in place.
#[derive(Debug)]
pub struct ToolFrame<'a> {
    pub agent: AgentType,
    pub tool_call_id: &'a str,
    /// The opening `tool_call` (`true`) or an update.
    pub opening: bool,
    pub name: Option<&'a str>,
    pub title: Option<&'a str>,
    /// Lowercased like the events' `kind` (`read`, `edit`, `execute`, …).
    pub kind: Option<&'a str>,
    /// Lowercased like the events' `status` (`pending`, `inprogress`,
    /// `completed`, `failed`).
    pub status: Option<&'a str>,
    /// The frame's own `content`, as the agent sent it: `None` when an update
    /// carries no `content` at all, which is not the same as an empty one.
    pub content: Option<&'a [ToolCallContent]>,
    /// The frame's own `locations`: `None` when an update carries none at
    /// all, `Some(&[])` when it says there are none. The opening frame always
    /// has a list.
    pub locations: Option<&'a [ToolCallLocation]>,
    pub raw_input: &'a mut Option<Value>,
    pub raw_output: &'a mut Option<Value>,
    pub meta: &'a mut Option<Map<String, Value>>,
}

/// What a dialect made of a tool-call frame. Every field left at its default
/// keeps the shared handling.
#[derive(Debug, Default, Clone)]
pub struct ToolEdit {
    /// Drop the frame (after emitting `events`).
    pub drop: bool,
    /// Events emitted before the frame (or instead of it, with `drop`).
    pub events: Vec<AcpEvent>,
    /// Events emitted right after the frame's own event, when it is emitted
    /// (so never with `drop`).
    pub events_after: Vec<AcpEvent>,
    /// The card's title, recorded as the call's own so its later frames keep
    /// it (as a sub-agent launch's `agent` is).
    pub title: Option<String>,
    /// The title the frame should have carried, in place of the one it did (a
    /// child session's prefix taken off): the shared handling reads it as the
    /// frame's own, so a title recorded for the call still wins over it, and
    /// nothing is recorded for the call's later frames.
    pub frame_title: Option<String>,
    /// The title this frame's event shows, over everything else and without
    /// recording it: a progress status standing in for the call's own title
    /// until a later frame brings that back.
    pub shown_title: Option<String>,
    /// The status the frame stands for, in the events' vocabulary.
    pub status: Option<&'static str>,
    /// The input text the card shows, over the one read off `raw_input`.
    pub input_text: Option<String>,
    /// The frame's `Diff` content is already in that input, so the content
    /// leaves it out.
    pub omit_diffs: bool,
    /// The tool call this one belongs inside (a sub-agent's call).
    pub parent_tool_call_id: Option<String>,
    /// `_meta` keys stamped onto the emitted event.
    pub meta: Map<String, Value>,
    /// The call is a sub-agent launch (the Agent card).
    pub marks_subagent: bool,
}

/// How a host spells codeg-mcp's tools in a tool title
/// (`is_codeg_read_only_tool_name`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodegToolSpelling {
    /// Prefixes joining server and tool (`codeg-mcp_`).
    pub joined_prefixes: &'static [&'static str],
    /// A verb the title starts with (`run `).
    pub title_prefix: Option<&'static str>,
}

/// What a frame on the conversation-level chain is to the dialect.
#[derive(Debug, Clone)]
pub enum ConnectionFrame {
    /// Taken: these events are emitted and the frame goes no further.
    Taken(Vec<AcpEvent>),
    /// Rewritten into this notification, which the rest of the chain sees.
    Rewritten { method: String, params: Value },
}

/// What a dialect made of a `session_info_update`.
#[derive(Debug, Default, Clone)]
pub struct SessionInfoEdit {
    /// Events emitted for the frame (a retry banner, a background report).
    pub events: Vec<AcpEvent>,
    /// The frame was the dialect's alone (a sub-agent's lifecycle): the shared
    /// reading of its title, goal and failure records is skipped.
    pub taken: bool,
}

/// A goal report as a dialect reads it off a `session_info_update`.
pub struct GoalReport {
    /// The goal card it makes, if any.
    pub marker: Option<crate::acp::codex_goal::CodexGoalMarker>,
    /// A goal run is open after it (an interrupt may follow a pause / clear).
    pub active: bool,
}

/// Frame facts that are one agent's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameFlag {
    /// The frame is turn output even though no typed update carries it (a
    /// compaction result on an ext method).
    TurnOutput,
    /// The frame is the agent's own housekeeping and is not shown.
    Internal,
    /// The frame reports the live session, and is dropped from a
    /// `session/load` replay (the history comes from the agent's own log).
    SkippedOnReplay,
}

// ---------------------------------------------------------------------------
// Turns, errors, usage
// ---------------------------------------------------------------------------

/// What a frame says about turns the agent runs on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnFrame {
    /// Output of a turn the agent runs by itself; opens one if none is shown.
    IdleOutput,
    /// The frame every turn of the agent ends with.
    TurnEnd,
    /// The agent's own end of a turn.
    Completed {
        prompt_id: Option<String>,
        stop_reason: &'static str,
    },
    /// The prompt id a frame names. `opens`: the frame may open a turn the
    /// agent runs on its own (a main-thread chunk).
    PromptId { prompt_id: String, opens: bool },
    /// The agent starts a turn of its own under this prompt id, for `message`:
    /// one the user sent into a turn that was over before it got to it. Read
    /// during another turn it says nothing about that one. `alone`: no prompt
    /// of codeg's waits behind it.
    Announced {
        prompt_id: String,
        message: String,
        alone: bool,
    },
}

/// Turn facts that are one agent's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnFlag {
    /// Each prompt turn is journaled (`crate::turn_timings`).
    JournalsTurnTimings,
    /// A prompt refused while another turn runs is sent again once that turn
    /// ends (`resend_after_kimi_turn`).
    ResendsWhenBusy,
    /// A stopped turn keeps streaming its last frames; they must not open a
    /// turn of their own.
    StopLeavesTail,
    /// A Stop is held until the agent finishes cancelling, and the next prompt
    /// waits for it (`PendingPromptCancel`).
    HoldsCancel,
    /// A prompt is refused while a stopped one still winds down, so the next
    /// prompt waits for that one's answer (`PendingPromptCancel`).
    RefusesWhileStopping,
    /// A prompt that fails (a used-up account) stays in the agent's session.
    KeepsFailedPrompt,
    /// The turn's last few reply chunks are kept, for matching a failure read
    /// off the agent's store against what was streamed.
    KeepsReplyTail,
    /// The turn's last reply chunk (and whether reply text came before it) is
    /// kept for [`AcpDialect::stop_reason`]'s [`StopContext`].
    TracksLastReplyChunk,
    /// A turn that answers `end_turn` is checked against the agent's own store
    /// for a failure it did not report (and retried when that failure is
    /// transient).
    ReadsTurnFailure,
    /// The terminal compaction card is written into codeg's transcript: the
    /// agent's history is that transcript, and the agent does not replay it.
    RecordsCompactionCard,
    /// The agent sends `max_tokens` for a full context window, never for a
    /// reply the output token limit cut off.
    MaxTokensIsFullContext,
    /// The prompt is answered only once the agent's background work is over,
    /// while its reply is long done: the turn ends on the
    /// [`TurnFrame::TurnEnd`] behind an [`TurnFrame::IdleOutput`] of its own.
    PromptOutlivesReply,
}

/// The turn end a stop reason is judged at.
#[derive(Debug, Clone, Copy)]
pub struct StopContext<'a> {
    /// The prompt response's `_meta`.
    pub meta: Option<&'a Map<String, Value>>,
    /// The turn's last reply chunk, trimmed.
    pub last_reply_chunk: Option<&'a str>,
    /// Reply text came before the last chunk.
    pub earlier_reply: bool,
    /// The turn ran to the end (codeg did not cancel it).
    pub finished: bool,
}

/// A failed session open, as a dialect reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenFailure {
    /// The agent refuses the folder until the user trusts it.
    WorkspaceUntrusted { path: String },
    /// The session is gone, classified like `classify_session_load_failure`.
    Classified(&'static str),
}

// ---------------------------------------------------------------------------
// The trait
// ---------------------------------------------------------------------------

/// One ACP agent's quirks. Grouped as DESIGN §2.6 lists them, plus the launch,
/// update and turn groups the connection's branches also fall into. Every
/// method's default changes nothing; see the module docs for how a call site
/// uses each shape.
#[allow(unused_variables)]
pub trait AcpDialect: Send + Sync {
    /// The implementing type's name, for logs and the dispatch tests.
    fn name(&self) -> &'static str {
        std::any::type_name::<Self>()
    }

    // -- launch ------------------------------------------------------------

    /// Adjust a custom agent's knob view (`launch_knob_env`): `recipe_args` are
    /// its recipe's arguments. `true`: handled.
    fn launch_knobs(&self, recipe_args: &[&str], knobs: &mut BTreeMap<String, String>) -> bool {
        false
    }

    /// Get the launch ready before the command line is built: validate a
    /// runtime, add to the launch env. `Some`: awaited, and its value comes
    /// back in [`AcpDialect::launch_program`].
    fn prepare_launch<'a>(
        &'a self,
        launch: &'a Launch<'a>,
        env: &'a mut Vec<(String, String)>,
    ) -> Option<BoxFuture<'a, Result<LaunchPrep, AcpError>>> {
        None
    }

    /// The program (and its leading arguments) to run instead of the resolved
    /// launch command. `command` is the registry's, `resolved` where it was
    /// found.
    fn launch_program(
        &self,
        launch: &Launch<'_>,
        prep: &mut LaunchPrep,
        command: &str,
        resolved: Option<&Path>,
        env: &[(String, String)],
    ) -> Option<Result<Vec<String>, AcpError>> {
        None
    }

    /// Root-level flags that go between the program and the recipe's own
    /// arguments (`recipe`).
    fn launch_root_args(&self, launch: &Launch<'_>, recipe: &[&str]) -> Option<Vec<String>> {
        None
    }

    /// Turn the knobs into the launch's arguments: `args` is the recipe's.
    /// `true`: handled.
    fn launch_args(&self, launch: &Launch<'_>, args: &mut Vec<String>) -> bool {
        false
    }

    /// Apply the launch env policy. `true`: handled.
    fn launch_env(&self, launch: &Launch<'_>, env: &mut Vec<(String, String)>) -> bool {
        false
    }

    /// The variable that switches the agent's predicted follow-up prompt.
    fn prompt_suggestions_env(&self) -> Option<&'static str> {
        None
    }

    /// Seed the agent's launch facts onto the new session state. `true`:
    /// handled.
    fn seed_session_state(&self, spawn: &Spawn<'_>, state: &mut SessionState) -> bool {
        false
    }

    /// Best-effort work before the process is spawned.
    fn before_spawn<'a>(&'a self, spawn: &'a Spawn<'a>) -> Option<BoxFuture<'a, ()>> {
        None
    }

    // -- handshake ---------------------------------------------------------

    /// The prompt capabilities the composer is told (passthrough).
    fn prompt_capabilities(&self, capabilities: PromptCapabilitiesInfo) -> PromptCapabilitiesInfo {
        capabilities
    }

    /// Extra `initialize` client capabilities.
    fn client_capabilities(&self, extras: &mut ClientCapabilityExtras) {}

    /// An `authenticate` to run after `initialize`; `advertised` are the
    /// method ids the agent offered.
    fn handshake_auth(&self, state: &SessionState, advertised: &[&str]) -> Option<HandshakeAuth> {
        None
    }

    /// Override whether a session capability is on.
    fn session_capability(&self, capability: SessionCapability, init: &InitInfo<'_>) -> Option<bool> {
        None
    }

    /// `agent` is the identity (a fact a custom agent does not share checks
    /// `agent.is_custom()`); `init` is `None` where it is asked before or
    /// outside the handshake.
    fn handshake_flag(
        &self,
        flag: HandshakeFlag,
        agent: AgentType,
        init: Option<&InitInfo<'_>>,
    ) -> bool {
        false
    }

    // -- sessions and selectors --------------------------------------------

    /// Confirm a new session before its first prompt.
    fn gate_new_session<'a>(
        &'a self,
        agent: &'a dyn AgentRequests,
        gate: SessionGate<'a>,
    ) -> Option<BoxFuture<'a, Result<GatedSession, agent_client_protocol::Error>>> {
        None
    }

    /// Config options the launch environment (`runtime_env`) froze.
    fn env_pinned_options(&self, runtime_env: &BTreeMap<String, String>) -> Option<Vec<String>> {
        None
    }

    /// A saved choice for `config_id` is never replayed (`agent` is the
    /// identity).
    fn never_replays_option(&self, agent: AgentType, config_id: &str) -> bool {
        false
    }

    /// The choices to replay on a session that opened with `options`, for a
    /// launch that needs others than the `saved` ones.
    fn preferences(
        &self,
        state: &SessionState,
        saved: &BTreeMap<String, String>,
        options: &[SessionConfigOptionInfo],
    ) -> Option<BTreeMap<String, String>> {
        None
    }

    /// The models to ask a session for that opened with `options`, none of
    /// which is one its launch is for: the agent may not have found them yet.
    fn models_to_ask_for(
        &self,
        state: &SessionState,
        saved: &BTreeMap<String, String>,
        options: &[SessionConfigOptionInfo],
    ) -> Vec<String> {
        Vec::new()
    }

    /// Why a session doesn't run on what its launch says it does, as a message
    /// for the user: `opened` is what it settled on, or why it didn't open.
    /// `Some`: no message is sent on it.
    fn source_refusal(
        &self,
        state: &SessionState,
        opened: Result<&[SessionConfigOptionInfo], &agent_client_protocol::Error>,
    ) -> Option<String> {
        None
    }

    /// What names the model in a `value` of the agent's model option: the same
    /// for the same model on each of its sources.
    fn model_name<'a>(&self, value: &'a str) -> &'a str {
        value
    }

    /// Establish the session's selectors this agent's way, emitting them
    /// through `host`.
    fn establish_selectors<'a>(
        &'a self,
        host: &'a dyn DialectHost,
        source: SelectorSource<'a>,
    ) -> Option<BoxFuture<'a, ()>> {
        None
    }

    /// Apply a selector change on the channel this agent takes it on.
    fn set_config_option<'a>(
        &'a self,
        host: &'a dyn DialectHost,
        session_id: &'a str,
        config_id: &'a str,
        value_id: &'a str,
    ) -> Option<BoxFuture<'a, Result<SetterOutcome, agent_client_protocol::Error>>> {
        None
    }

    /// Shape the options about to be emitted, under the lock that records
    /// them (so a fold against the selectors on screen sees no pick landing in
    /// between): `visible` are the agent's, `options` the mapped list,
    /// `update` an agent push rather than an answer. `Some`: emitted instead
    /// of `options`.
    fn shape_config_options(
        &self,
        state: &mut SessionState,
        visible: &[SessionConfigOption],
        options: Vec<SessionConfigOptionInfo>,
        update: bool,
    ) -> Option<Vec<SessionConfigOptionInfo>> {
        None
    }

    /// The synthesized selector the agent's mode switch moves.
    fn mode_option_id(&self) -> Option<&'static str> {
        None
    }

    fn selector_flag(&self, flag: SelectorFlag) -> bool {
        false
    }

    // -- updates and tools -------------------------------------------------

    /// A reply or reasoning chunk.
    fn chunk_frame<'a>(
        &'a self,
        chunk: ChunkFrame<'a>,
        state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, ChunkEdit>> {
        None
    }

    /// Rewrite a tool call's frame: title, kind of card, input, output,
    /// `_meta` stamps, or drop it.
    fn tool_frame<'a>(
        &'a self,
        frame: ToolFrame<'a>,
        state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, ToolEdit>> {
        None
    }

    /// The output text a tool-call frame's card shows, read off the frame's
    /// serialized `content` and its `raw_output`; `Some(None)`: no output.
    /// `memory` holds what [`AcpDialect::tool_frame`] noted for the call.
    fn tool_output(
        &self,
        tool_call_id: &str,
        content: Option<&str>,
        raw_output: &Option<Value>,
        memory: &mut DialectState,
    ) -> Option<Option<String>> {
        None
    }

    /// A tool call's serialized content or output text (passthrough).
    fn tool_text(&self, text: String) -> String {
        text
    }

    /// The call is a sub-agent launch, by its input text.
    fn is_subagent_tool(&self, raw_input: Option<&str>) -> bool {
        false
    }

    /// How the agent spells codeg-mcp's tools in a title.
    fn codeg_tool_spelling(&self) -> Option<CodegToolSpelling> {
        None
    }

    /// The agent's command `name` is not offered in the composer (codeg drives
    /// it itself).
    fn hides_command(&self, name: &str) -> bool {
        false
    }

    /// A `session_info_update`'s `_meta`: what the agent says with it
    /// besides the title and the goal.
    fn session_info<'a>(
        &'a self,
        meta: &'a Map<String, Value>,
        state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, SessionInfoEdit>> {
        None
    }

    /// The goal a `session_info_update` reports, read the agent's way. `None`
    /// claims nothing: the shared reading of the goal keys takes the frame, so
    /// a dialect that means to keep a frame from it answers `Some` with no
    /// marker.
    fn goal_report(
        &self,
        meta: Option<&Map<String, Value>>,
        memory: &mut DialectState,
    ) -> Option<GoalReport> {
        None
    }

    /// A session notice the agent means as something else (a model request it
    /// is about to retry, as the retry banner).
    fn session_notice(&self, notice: &SessionNotice) -> Option<AcpEvent> {
        None
    }

    /// An ext notification no typed update carries.
    fn ext_notification(
        &self,
        frame: &RawFrame<'_>,
        turn_active: bool,
        memory: &mut DialectState,
    ) -> Option<Vec<AcpEvent>> {
        None
    }

    /// A frame on the connection-level chain, before any session routes it.
    /// The answer's own events are emitted once it is back; a frame that edits
    /// what is already on screen does so through `events`
    /// ([`SessionEvents::emit_built`]).
    fn connection_frame<'a>(
        &'a self,
        frame: RawFrame<'a>,
        events: &'a dyn SessionEvents,
    ) -> Option<BoxFuture<'a, ConnectionFrame>> {
        None
    }

    /// A background-task row the frame restates.
    fn background_task(&self, frame: &RawFrame<'_>) -> Option<AsyncTaskDelta> {
        None
    }

    fn frame_flag(&self, flag: FrameFlag, frame: &RawFrame<'_>) -> bool {
        false
    }

    /// A frame that is the agent's own spelling of a context compaction, as
    /// the compaction card.
    fn compaction_frame(&self, frame: &RawFrame<'_>) -> Option<AcpEvent> {
        None
    }

    // -- requests ----------------------------------------------------------

    /// Rewrite a permission request's `toolCall` (JSON) before the card.
    fn permission_tool_call<'a>(
        &'a self,
        state: &'a SharedState,
        tool_call: &'a mut Value,
    ) -> Option<BoxFuture<'a, ()>> {
        None
    }

    /// Who is on the other end of an `elicitation/create`.
    fn elicitation_peer(&self) -> Option<ElicitationPeer> {
        None
    }

    /// The agent streams its own question call and completes it with the
    /// answers, so codeg synthesizes no answer card.
    fn answers_questions_in_stream(&self) -> bool {
        false
    }

    /// The result codeg closes a call with when a Stop cancels its permission
    /// request (an agent that never closes it itself).
    fn stopped_call_result(&self) -> Option<&'static str> {
        None
    }

    /// Answer an agent request that needs no user (`method`, `params`).
    fn answer_agent_request(&self, method: &str, params: &Value) -> Option<Value> {
        None
    }

    /// Reshape the prompt blocks bound for the agent (passthrough).
    fn prompt_blocks(&self, blocks: Vec<PromptInputBlock>) -> Vec<PromptInputBlock> {
        blocks
    }

    // -- turns -------------------------------------------------------------

    /// What `frame` says about turns the agent runs on its own.
    fn turn_frame(&self, frame: &RawFrame<'_>) -> Option<TurnFrame> {
        None
    }

    /// Track a frame of the turn's own bookkeeping. `true`: consumed.
    fn observe_turn_frame(
        &self,
        frame: &RawFrame<'_>,
        session_id: &str,
        memory: &mut DialectState,
    ) -> bool {
        false
    }

    /// A new prompt turn starts: forget per-turn memory.
    fn turn_started(&self, memory: &mut DialectState) {}

    /// The turns this agent names by prompt id, kept in its `memory`.
    fn agent_turns<'m>(&self, memory: &'m mut DialectState) -> Option<&'m mut AgentTurns> {
        None
    }

    /// What the turn's own bookkeeping ([`AcpDialect::observe_turn_frame`])
    /// measured of it, for the recorded turn end.
    fn turn_metrics<'m>(&self, memory: &'m DialectState) -> Option<&'m TurnMetrics> {
        None
    }

    /// The stop reason a turn really ended with, in the events' vocabulary.
    fn stop_reason(&self, reason: &'static str, stop: &StopContext<'_>) -> Option<&'static str> {
        None
    }

    /// The stop reason of a turn that answered a bare `end_turn` when only the
    /// agent's own store has it (a reply the output token limit cut off).
    /// `turn_started_at_ms` is when the prompt went out.
    fn unreported_stop<'a>(
        &'a self,
        state: &'a SharedState,
        session_id: &'a str,
        turn_started_at_ms: u64,
    ) -> Option<BoxFuture<'a, Option<&'static str>>> {
        None
    }

    /// The card for a turn that ended `end_turn` with nothing visible on the
    /// update channel and no failure (a compaction only the agent's own store
    /// records). `turn_started_at_ms` is when the prompt went out.
    fn quiet_turn_card<'a>(
        &'a self,
        state: &'a SharedState,
        session_id: &'a str,
        turn_started_at_ms: u64,
    ) -> Option<BoxFuture<'a, Option<AcpEvent>>> {
        None
    }

    /// The prompt id a prompt response names (the id the turn's late frames
    /// will carry).
    fn response_prompt_id(&self, meta: Option<&Map<String, Value>>) -> Option<String> {
        None
    }

    /// The agent refused a prompt because a turn of its own is running; with
    /// [`TurnFlag::ResendsWhenBusy`] it is sent again once that turn ends.
    fn refuses_prompt_while_busy(&self, error: &agent_client_protocol::Error) -> bool {
        false
    }

    fn turn_flag(&self, flag: TurnFlag) -> bool {
        false
    }

    // -- errors ------------------------------------------------------------

    /// A failed `session/new` / `session/load` / `session/resume`.
    fn session_open_failure(&self, error: &agent_client_protocol::Error) -> Option<OpenFailure> {
        None
    }

    /// A rejected prompt, classified (§16.5: `-32000` → Auth, `-32003` →
    /// UsageLimit, `-32004` → Overloaded, `data.failure` otherwise).
    fn classify_failure(
        &self,
        error: &agent_client_protocol::Error,
    ) -> Option<codeg_protocol::agent::Failure> {
        None
    }

    // -- usage -------------------------------------------------------------

    /// The live context usage `(used, size)` a frame moves the session to, if
    /// it moves it: `memory` holds the last one reported.
    fn live_usage(&self, frame: &RawFrame<'_>, memory: &mut DialectState) -> Option<(u64, u64)> {
        None
    }

    /// A new turn starts, maybe on another model: look up the context window
    /// its [`AcpDialect::live_usage`] is over, and answer the last usage again
    /// when that window is a different one.
    fn turn_window_usage<'a>(
        &'a self,
        state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, Option<(u64, u64)>>> {
        None
    }

    // -- steering, rewinding and forking -----------------------------------
    //
    // The loop has one of these out at a time, and only `steer` during a turn.
    // It reads no updates until the future is done, so a frame the work needs
    // is taken by `connection_frame`.

    /// The mid-turn prompt channel the running adapter offers.
    fn mid_turn_adapter(&self, init: &InitInfo<'_>) -> Option<MidTurnAdapter> {
        None
    }

    /// Put a message into the running turn. `None`: `_session/steering`.
    /// Asked only of a session that offers it ([`SessionCapability::Steer`]).
    /// A message the turn did not take is answered
    /// [`SteerOutcome::PromptRequired`], and goes out as the next prompt.
    fn steer<'a>(
        &'a self,
        host: &'a dyn DialectHost,
        session_id: &'a str,
        blocks: &'a [PromptInputBlock],
    ) -> Option<BoxFuture<'a, Result<SteerOutcome, agent_client_protocol::Error>>> {
        None
    }

    /// Cut the session back to just before one of the user's messages:
    /// `message_id` is its [`MessageTurn::agent_message_id`] in the agent's
    /// history. `None`: `_session/rewind`. A refusal is an outcome with its
    /// reason and leaves the session as it was; an agent that wants to be asked
    /// first is asked in here too.
    fn rewind<'a>(
        &'a self,
        host: &'a dyn DialectHost,
        session_id: &'a str,
        message_id: &'a str,
    ) -> Option<BoxFuture<'a, Result<RewindOutcome, agent_client_protocol::Error>>> {
        None
    }

    /// The agent's command `name`, on the list it sent, is the one
    /// [`AcpDialect::rewind`] works with: the session can rewind from here on.
    fn rewinds_by_command(&self, name: &str, state: &SessionState) -> bool {
        false
    }

    /// Fork the session, and answer the new one's id: the connection goes on
    /// in it by `session/resume`. `None`: `session/fork`.
    fn fork<'a>(
        &'a self,
        host: &'a dyn DialectHost,
        fork: SessionFork<'a>,
    ) -> Option<BoxFuture<'a, Result<String, agent_client_protocol::Error>>> {
        None
    }

    /// The fork point that keeps the conversation up to the reply `turn_id` of
    /// `turns`, the agent's history as it was just read; an error refuses the
    /// fork. `None`: the shared reading, which forks at the tail when it finds
    /// none.
    fn fork_point(
        &self,
        turns: &[MessageTurn],
        turn_id: &str,
    ) -> Option<Result<ForkPoint, AcpError>> {
        None
    }
}

impl std::fmt::Debug for dyn AcpDialect + '_ {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// The dialect of an agent with no quirks codeg knows of: every default.
#[derive(Debug, Clone, Copy, Default)]
pub struct Generic;

impl AcpDialect for Generic {}

/// Point the agent's home variable at the view its launch runs in
/// ([`home_view`]), when it runs in one: what [`AcpDialect::launch_env`] does
/// for the kinds that have views and find their folder by a variable.
fn run_in_view(launch: &Launch<'_>, home_var: &str, env: &mut Vec<(String, String)>) -> bool {
    let Some(view) = home_view::of_launch(launch.runtime_env) else {
        return false;
    };
    let ours = [home_var, home_view::LAUNCH_KEY, home_view::ADDS_KEY];
    env.retain(|(name, _)| !ours.contains(&name.as_str()));
    env.push((home_var.to_string(), view.to_string()));
    true
}

/// The dialect `agent_type` speaks: its own kind's for a built-in, its launch
/// command's family's for a custom agent, [`Generic`] for the kinds that no
/// longer speak ACP and for every agent codeg cannot identify.
pub fn dialect_for(agent_type: AgentType) -> &'static dyn AcpDialect {
    dialect_for_family(crate::acp::agent_family::builtin_family(agent_type))
}

/// The dialect of a built-in family (`builtin_family`'s answer).
pub fn dialect_for_family(family: AgentType) -> &'static dyn AcpDialect {
    match family {
        AgentType::OpenCode => &opencode::OpenCode,
        AgentType::Gemini => &gemini::Gemini,
        AgentType::OpenClaw => &openclaw::OpenClaw,
        AgentType::Cline => &cline::Cline,
        AgentType::Hermes => &hermes::Hermes,
        AgentType::CodeBuddy => &codebuddy::CodeBuddy,
        AgentType::KimiCode => &kimi_code::KimiCode,
        AgentType::Grok => &grok::Grok,
        AgentType::Cursor => &cursor::Cursor,
        AgentType::DeepSeek => &deepseek::DeepSeek,
        AgentType::Qoder => &qoder::Qoder,
        AgentType::Antigravity => &antigravity::Antigravity,
        AgentType::Kiro => &kiro::Kiro,
        AgentType::ZCode => &zcode::ZCode,
        AgentType::Trae => &trae::Trae,
        AgentType::CommandCode => &command_code::CommandCode,
        AgentType::MiniMaxCode => &minimax::MiniMax,
        AgentType::Copilot => &copilot::Copilot,
        // Driven natively; a custom recipe running their retired adapters is
        // left `Custom` by the family table and lands here too.
        AgentType::ClaudeCode | AgentType::Codex | AgentType::Pi => &Generic,
        AgentType::Custom(_) => &Generic,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::custom_registry::{
        hydrate, hydrate_test_guard, CustomAgentDef, CustomAgentSpec, CustomDistributionKind,
        NpxSpec,
    };
    use crate::models::agent::BUILTIN_AGENT_TYPES;
    use std::any::type_name;

    /// The dialect every built-in kind gets, written out once.
    fn expected(agent: AgentType) -> &'static str {
        match agent {
            AgentType::OpenCode => type_name::<opencode::OpenCode>(),
            AgentType::Gemini => type_name::<gemini::Gemini>(),
            AgentType::OpenClaw => type_name::<openclaw::OpenClaw>(),
            AgentType::Cline => type_name::<cline::Cline>(),
            AgentType::Hermes => type_name::<hermes::Hermes>(),
            AgentType::CodeBuddy => type_name::<codebuddy::CodeBuddy>(),
            AgentType::KimiCode => type_name::<kimi_code::KimiCode>(),
            AgentType::Grok => type_name::<grok::Grok>(),
            AgentType::Cursor => type_name::<cursor::Cursor>(),
            AgentType::DeepSeek => type_name::<deepseek::DeepSeek>(),
            AgentType::Qoder => type_name::<qoder::Qoder>(),
            AgentType::Antigravity => type_name::<antigravity::Antigravity>(),
            AgentType::Kiro => type_name::<kiro::Kiro>(),
            AgentType::ZCode => type_name::<zcode::ZCode>(),
            AgentType::Trae => type_name::<trae::Trae>(),
            AgentType::CommandCode => type_name::<command_code::CommandCode>(),
            AgentType::MiniMaxCode => type_name::<minimax::MiniMax>(),
            AgentType::Copilot => type_name::<copilot::Copilot>(),
            AgentType::ClaudeCode | AgentType::Codex | AgentType::Pi | AgentType::Custom(_) => {
                type_name::<Generic>()
            }
        }
    }

    #[test]
    fn every_built_in_kind_has_its_dialect() {
        assert_eq!(BUILTIN_AGENT_TYPES.len(), 21);
        for &agent in BUILTIN_AGENT_TYPES {
            assert_eq!(dialect_for(agent).name(), expected(agent), "{agent:?}");
            assert_eq!(dialect_for_family(agent).name(), expected(agent), "{agent:?}");
        }
    }

    #[test]
    fn the_native_kinds_speak_generic_acp() {
        for agent in [AgentType::ClaudeCode, AgentType::Codex, AgentType::Pi] {
            assert_eq!(dialect_for(agent).name(), type_name::<Generic>(), "{agent:?}");
        }
    }

    #[test]
    fn the_eighteen_acp_kinds_each_have_their_own_dialect() {
        let mut names: Vec<&str> = BUILTIN_AGENT_TYPES
            .iter()
            .filter(|agent| {
                !matches!(
                    agent,
                    AgentType::ClaudeCode | AgentType::Codex | AgentType::Pi
                )
            })
            .map(|agent| dialect_for(*agent).name())
            .collect();
        assert_eq!(names.len(), 18);
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), 18, "two kinds share a dialect: {names:?}");
        assert!(!names.contains(&type_name::<Generic>()));
    }

    /// A definition that launches `cmd` from `package` through npx, with
    /// `args`, the way the settings form stores one.
    fn npx_def(registry_id: &str, package: &str, cmd: &str, args: &[&str]) -> CustomAgentDef {
        CustomAgentDef {
            registry_id: registry_id.to_string(),
            name: registry_id.to_string(),
            description: String::new(),
            version: String::new(),
            distribution_kind: CustomDistributionKind::Npx,
            spec: CustomAgentSpec {
                npx: Some(NpxSpec {
                    package: package.to_string(),
                    cmd: Some(cmd.to_string()),
                    args: args.iter().map(|arg| (*arg).to_string()).collect(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            icon_url: None,
            skills_shared_store: false,
            skills_dir: None,
            source: Default::default(),
            version_probe: None,
            supports_mcp: true,
        }
    }

    #[test]
    fn a_custom_agent_speaks_the_dialect_of_the_cli_it_launches() {
        let _guard = hydrate_test_guard();
        let errors = hydrate(&[
            // A second Antigravity account: the id says nothing, `agy acp` does.
            npx_def("work-agy", "some-agy-build@1.0.0", "agy", &["acp"]),
            npx_def("my-cline", "cline@3.0.77", "cline", &[]),
            npx_def("my-qoder", "@qoder-ai/qodercli@1.2.1", "qodercli", &[]),
            npx_def("my-deepseek", "deepseek-acp@0.15.0", "deepseek-acp", &[]),
            npx_def("my-kiro", "kiro@1.0.0", "kiro-cli", &["acp"]),
            npx_def("my-copilot", "@github/copilot@1.0.129", "copilot", &["--acp"]),
        ]);
        assert!(errors.is_empty(), "{errors:?}");
        for (id, dialect) in [
            ("work-agy", type_name::<antigravity::Antigravity>()),
            ("my-cline", type_name::<cline::Cline>()),
            ("my-qoder", type_name::<qoder::Qoder>()),
            ("my-deepseek", type_name::<deepseek::DeepSeek>()),
            ("my-kiro", type_name::<kiro::Kiro>()),
            ("my-copilot", type_name::<copilot::Copilot>()),
        ] {
            let agent = AgentType::custom(id).unwrap();
            assert_eq!(dialect_for(agent).name(), dialect, "{id}");
        }
        hydrate(&[]);
    }

    /// Claude Code, Codex and Pi are driven natively: a custom recipe still
    /// running one of their retired ACP adapters launches and chats as generic
    /// ACP, with none of those kinds' quirks.
    #[test]
    fn a_custom_retired_adapter_speaks_generic_acp() {
        let _guard = hydrate_test_guard();
        let errors = hydrate(&[
            npx_def(
                "work-claude",
                "@agentclientprotocol/claude-agent-acp@0.118.1",
                "claude-agent-acp",
                &[],
            ),
            npx_def(
                "my-codex",
                "@agentclientprotocol/codex-acp@2.16.1",
                "codex-acp",
                &[],
            ),
            npx_def("my-pi", "pi-acp@0.0.36", "pi-acp", &[]),
        ]);
        assert!(errors.is_empty(), "{errors:?}");
        for id in ["work-claude", "my-codex", "my-pi"] {
            let agent = AgentType::custom(id).unwrap();
            assert_eq!(dialect_for(agent).name(), type_name::<Generic>(), "{id}");
        }
        hydrate(&[]);
    }

    #[test]
    fn an_unknown_or_unregistered_custom_agent_speaks_generic_acp() {
        let _guard = hydrate_test_guard();
        let ghost = AgentType::custom("ghost").unwrap();
        assert_eq!(dialect_for(ghost).name(), type_name::<Generic>());
        let errors = hydrate(&[npx_def("mystery", "left-pad@1.3.0", "left-pad", &[])]);
        assert!(errors.is_empty(), "{errors:?}");
        let mystery = AgentType::custom("mystery").unwrap();
        assert_eq!(dialect_for(mystery).name(), type_name::<Generic>());
        hydrate(&[]);
    }

    #[test]
    fn dialect_state_holds_one_value() {
        #[derive(Default)]
        struct Counter(u32);
        let mut memory = DialectState::default();
        assert!(memory.get::<Counter>().is_none());
        memory.get_or_default::<Counter>().0 += 2;
        memory.get_or_default::<Counter>().0 += 1;
        assert_eq!(memory.get::<Counter>().map(|c| c.0), Some(3));
        memory.clear();
        assert!(memory.get::<Counter>().is_none());
    }

    #[test]
    fn a_launch_prep_gives_back_what_it_carries() {
        let mut prep = LaunchPrep::carrying(String::from("node"));
        assert_eq!(prep.take::<u32>(), None);
        assert_eq!(prep.take::<String>().as_deref(), Some("node"));
        assert_eq!(prep.take::<String>(), None);
        assert_eq!(LaunchPrep::default().take::<String>(), None);
    }

    #[test]
    fn a_raw_frame_names_its_session_update() {
        let params = serde_json::json!({"update": {"sessionUpdate": "usage_update"}});
        let frame = RawFrame {
            method: "session/update",
            params: &params,
        };
        assert_eq!(frame.session_update_kind(), Some("usage_update"));
        let bare = serde_json::json!({});
        let frame = RawFrame {
            method: "_x.ai/models/update",
            params: &bare,
        };
        assert_eq!(frame.session_update_kind(), None);
    }

    /// A recording stand-in for the connection: every request fails, every
    /// event is dropped. Generic must reach for neither.
    struct NoAgent {
        state: SharedState,
    }

    impl AgentRequests for NoAgent {
        fn request<'a>(
            &'a self,
            method: &'a str,
            _params: Value,
        ) -> BoxFuture<'a, Result<Value, agent_client_protocol::Error>> {
            Box::pin(async move {
                panic!("the generic dialect sent {method}");
            })
        }
    }

    impl SessionEvents for NoAgent {
        fn emit<'a>(&'a self, event: AcpEvent) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                panic!("the generic dialect emitted {event:?}");
            })
        }

        fn emit_built<'a>(&'a self, _build: BuildEvent<'a>) -> BoxFuture<'a, bool> {
            Box::pin(async move {
                panic!("the generic dialect built an event");
            })
        }

        fn state(&self) -> &SharedState {
            &self.state
        }
    }

    impl DialectHost for NoAgent {
        fn set_standard_option<'a>(
            &'a self,
            _session_id: &'a str,
            config_id: &'a str,
            _value_id: &'a str,
        ) -> BoxFuture<'a, Result<SetterOutcome, agent_client_protocol::Error>> {
            Box::pin(async move {
                panic!("the generic dialect set {config_id}");
            })
        }

        fn replay_preferences<'a>(
            &'a self,
            _source: SelectorSource<'a>,
        ) -> BoxFuture<'a, Vec<SessionConfigOption>> {
            Box::pin(async move {
                panic!("the generic dialect replayed the preferences");
            })
        }

        fn emit_options<'a>(
            &'a self,
            _options: Vec<SessionConfigOption>,
        ) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                panic!("the generic dialect emitted an option list");
            })
        }
    }

    fn sample_state() -> SessionState {
        SessionState::new(
            "conn-generic".to_string(),
            AgentType::Custom("generic-test"),
            None,
            "main".to_string(),
            None,
        )
    }

    /// Every hook of the generic dialect is the no-op the call sites rely on:
    /// `None`, `false`, nothing added, or its input handed back unchanged.
    #[test]
    fn every_generic_hook_changes_nothing() {
        let d: &dyn AcpDialect = &Generic;
        let env = BTreeMap::from([("CURSOR_FORCE".to_string(), "1".to_string())]);
        let cwd = Path::new("/work/project");
        let launch = Launch {
            agent: AgentType::Custom("generic-test"),
            family: AgentType::Custom("generic-test"),
            channel: LaunchChannel::Npx,
            knob_env: &env,
            runtime_env: &env,
            cwd,
        };

        // launch
        let mut knobs = env.clone();
        assert!(!d.launch_knobs(&["acp", "--gemini-dir", "/g"], &mut knobs));
        assert_eq!(knobs, env);
        let mut launch_env = vec![("A".to_string(), "1".to_string())];
        assert!(d.prepare_launch(&launch, &mut launch_env).is_none());
        let mut prep = LaunchPrep::default();
        assert!(d
            .launch_program(&launch, &mut prep, "agent", Some(cwd), &[])
            .is_none());
        assert!(d.launch_root_args(&launch, &["acp"]).is_none());
        let mut args = vec!["acp".to_string()];
        assert!(!d.launch_args(&launch, &mut args));
        assert_eq!(args, ["acp"]);
        assert!(!d.launch_env(&launch, &mut launch_env));
        assert_eq!(launch_env, [("A".to_string(), "1".to_string())]);
        assert!(d.prompt_suggestions_env().is_none());
        let spawn = Spawn {
            agent: launch.agent,
            family: launch.family,
            knob_env: &env,
            runtime_env: &env,
            cwd,
            session_id: Some("s1"),
        };
        let mut state = sample_state();
        assert!(!d.seed_session_state(&spawn, &mut state));
        assert!(d.before_spawn(&spawn).is_none());

        // handshake
        let caps = PromptCapabilitiesInfo {
            image: false,
            audio: true,
            embedded_context: true,
        };
        assert_eq!(d.prompt_capabilities(caps.clone()), caps);
        let mut extras = ClientCapabilityExtras::default();
        d.client_capabilities(&mut extras);
        assert_eq!(extras, ClientCapabilityExtras::default());
        assert!(d.handshake_auth(&state, &["oauth-personal"]).is_none());
        let init_meta = Map::new();
        let init = InitInfo {
            agent: launch.agent,
            agent_name: Some("Antigravity ACP Server"),
            agent_version: Some("1.5.20"),
            meta: Some(&init_meta),
            capabilities_meta: None,
        };
        for capability in [
            SessionCapability::Fork,
            SessionCapability::Rewind,
            SessionCapability::Steer,
        ] {
            assert!(d.session_capability(capability, &init).is_none());
        }
        for flag in [
            HandshakeFlag::BridgesInteractionQuestions,
            HandshakeFlag::SkipCancelsTurn,
            HandshakeFlag::KeepsTaskStore,
            HandshakeFlag::EagerCodegMcp,
            HandshakeFlag::NoGoalControls,
            HandshakeFlag::NoWireMcp,
            HandshakeFlag::ReadsOwnMcpConfig,
            HandshakeFlag::OpensNoSessionAgain,
        ] {
            assert!(!d.handshake_flag(flag, launch.agent, Some(&init)), "{flag:?}");
            assert!(!d.handshake_flag(flag, AgentType::Cline, None), "{flag:?}");
        }
        assert!(d.mid_turn_adapter(&init).is_none());

        // sessions and selectors
        let host = NoAgent {
            state: Arc::new(RwLock::new(sample_state())),
        };
        let modes = vec!["default".to_string()];
        let prefs = BTreeMap::from([("mode".to_string(), "plan".to_string())]);
        let gate = SessionGate {
            session_id: "s1",
            available_modes: &modes,
            preferred_mode: Some("plan"),
            preferred_config: &prefs,
        };
        assert!(d.gate_new_session(&host, gate).is_none());
        assert!(d.env_pinned_options(&env).is_none());
        assert!(!d.never_replays_option(AgentType::Cline, "provider"));
        let source = SelectorSource {
            session_id: "s1",
            meta: None,
            models: None,
            modes: None,
            preferred_mode_id: None,
            preferred_config_values: &prefs,
            initial_config_options: &[],
        };
        assert!(d.preferences(&state, &prefs, &[]).is_none());
        assert!(d.source_refusal(&state, Ok(&[])).is_none());
        let refused = agent_client_protocol::Error::internal_error();
        assert!(d.source_refusal(&state, Err(&refused)).is_none());
        assert_eq!(d.model_name("some/model"), "some/model");
        assert!(d.establish_selectors(&host, source).is_none());
        assert!(d.set_config_option(&host, "s1", "model", "fast").is_none());
        assert!(d
            .shape_config_options(&mut state, &[], Vec::new(), true)
            .is_none());
        assert!(d.mode_option_id().is_none());
        for flag in [
            SelectorFlag::ReadsSessionMeta,
            SelectorFlag::CapturesLoadModels,
            SelectorFlag::AnnouncesGatedMode,
            SelectorFlag::NoModeReplayAfterGate,
            SelectorFlag::ModeAlsoViaSetMode,
            SelectorFlag::ModelListOffersValues,
            SelectorFlag::AlwaysSetsModel,
        ] {
            assert!(!d.selector_flag(flag), "{flag:?}");
        }

        // updates and tools
        let mut memory = DialectState::default();
        let chunk = ChunkFrame {
            agent: launch.agent,
            stream: ChunkStream::Message,
            text: "[MODE_UPDATE] plan",
            message_id: Some("m1"),
            meta: None,
        };
        assert!(d.chunk_frame(chunk, host.state(), &mut memory).is_none());
        let mut raw_input = Some(serde_json::json!({"command": "ls"}));
        let mut raw_output = None;
        let mut meta = Some(Map::new());
        let frame = ToolFrame {
            agent: launch.agent,
            tool_call_id: "t1",
            opening: true,
            name: Some("shell"),
            title: Some("ls"),
            kind: Some("execute"),
            status: Some("pending"),
            content: None,
            locations: None,
            raw_input: &mut raw_input,
            raw_output: &mut raw_output,
            meta: &mut meta,
        };
        assert!(d.tool_frame(frame, host.state(), &mut memory).is_none());
        // An edit left at its default keeps the shared handling.
        let edit = ToolEdit::default();
        assert!(edit.events.is_empty() && edit.events_after.is_empty());
        assert!(edit.title.is_none() && edit.frame_title.is_none() && edit.shown_title.is_none());
        assert!(edit.status.is_none());
        assert_eq!(raw_input, Some(serde_json::json!({"command": "ls"})));
        assert_eq!(raw_output, None);
        assert_eq!(meta, Some(Map::new()));
        let output = Some(serde_json::json!({"stdout": "ok"}));
        assert!(d.tool_output("t1", Some("ok"), &output, &mut memory).is_none());
        assert_eq!(d.tool_text("{\"type\":\"text\"}".to_string()), "{\"type\":\"text\"}");
        assert!(!d.is_subagent_tool(Some("{\"subagent_type\":\"explore\"}")));
        assert!(!d.is_subagent_tool(None));
        assert!(d.codeg_tool_spelling().is_none());
        assert!(!d.hides_command("goal"));
        let info_meta = Map::new();
        assert!(d.session_info(&info_meta, host.state(), &mut memory).is_none());
        assert!(d.goal_report(Some(&info_meta), &mut memory).is_none());
        let params = serde_json::json!({"update": {"sessionUpdate": "turn_completed"}});
        let raw = RawFrame {
            method: "_x.ai/session/update",
            params: &params,
        };
        let notice = SessionNotice {
            severity: "warning".to_string(),
            title: "Model request failed; retrying".to_string(),
            description: None,
        };
        assert!(d.session_notice(&notice).is_none());
        assert!(d.ext_notification(&raw, true, &mut memory).is_none());
        assert!(d.connection_frame(raw, &host).is_none());
        assert!(d.background_task(&raw).is_none());
        for flag in [
            FrameFlag::TurnOutput,
            FrameFlag::Internal,
            FrameFlag::SkippedOnReplay,
        ] {
            assert!(!d.frame_flag(flag, &raw), "{flag:?}");
        }
        assert!(d.compaction_frame(&raw).is_none());

        // requests
        let mut tool_call = serde_json::json!({"rawInput": {"command": "ls"}});
        assert!(d.permission_tool_call(host.state(), &mut tool_call).is_none());
        assert_eq!(tool_call, serde_json::json!({"rawInput": {"command": "ls"}}));
        assert!(d.elicitation_peer().is_none());
        assert!(!d.answers_questions_in_stream());
        assert!(d.stopped_call_result().is_none());
        assert!(d
            .answer_agent_request("cursor/update_todos", &serde_json::json!({}))
            .is_none());
        let blocks = vec![PromptInputBlock::Text {
            text: "hello".to_string(),
        }];
        assert_eq!(d.prompt_blocks(blocks.clone()), blocks);

        // steering, rewinding and forking
        assert!(d.steer(&host, "s1", &blocks).is_none());
        assert!(d.rewind(&host, "s1", "u1").is_none());
        assert!(!d.rewinds_by_command("undo", &state));
        let fork = SessionFork {
            session_id: "s1",
            cwd: "/work/project",
            point: None,
        };
        assert!(d.fork(&host, fork).is_none());
        assert!(d.fork_point(&[], "turn-1").is_none());

        // turns
        assert!(d.turn_frame(&raw).is_none());
        assert!(!d.observe_turn_frame(&raw, "s1", &mut memory));
        d.turn_started(&mut memory);
        assert!(d.agent_turns(&mut memory).is_none());
        assert!(d.turn_metrics(&memory).is_none());
        let stop = StopContext {
            meta: None,
            last_reply_chunk: Some("turn failed"),
            earlier_reply: false,
            finished: true,
        };
        assert!(d.stop_reason("end_turn", &stop).is_none());
        assert!(d.unreported_stop(host.state(), "s1", 1_700_000_000_000).is_none());
        assert!(d.quiet_turn_card(host.state(), "s1", 1_700_000_000_000).is_none());
        let mut response_meta = Map::new();
        response_meta.insert("promptId".to_string(), Value::from("p1"));
        assert!(d.response_prompt_id(Some(&response_meta)).is_none());
        assert!(d.response_prompt_id(None).is_none());
        for flag in [
            TurnFlag::JournalsTurnTimings,
            TurnFlag::ResendsWhenBusy,
            TurnFlag::StopLeavesTail,
            TurnFlag::HoldsCancel,
            TurnFlag::RefusesWhileStopping,
            TurnFlag::KeepsFailedPrompt,
            TurnFlag::KeepsReplyTail,
            TurnFlag::TracksLastReplyChunk,
            TurnFlag::ReadsTurnFailure,
            TurnFlag::RecordsCompactionCard,
            TurnFlag::MaxTokensIsFullContext,
            TurnFlag::PromptOutlivesReply,
        ] {
            assert!(!d.turn_flag(flag), "{flag:?}");
        }

        // errors and usage
        let error = agent_client_protocol::Error::new(-32003, "usage limit");
        assert!(d.session_open_failure(&error).is_none());
        assert!(d.classify_failure(&error).is_none());
        assert!(!d.refuses_prompt_while_busy(&error));
        assert!(d.live_usage(&raw, &mut memory).is_none());
        assert!(d.turn_window_usage(host.state(), &mut memory).is_none());
        assert!(memory.get::<u32>().is_none());
    }

    /// A turn that is over never opens again, whether codeg started it or the
    /// agent did, and only one agent-initiated turn is open at a time.
    #[test]
    fn agent_turns_tell_a_new_turn_from_one_that_is_over() {
        let mut turns = AgentTurns::default();
        assert!(turns.may_start("p1"));
        assert!(!turns.finish(), "nothing was open");
        turns.note_ended("p1");
        turns.note_ended("p1");
        assert!(!turns.may_start("p1"));
        assert!(turns.may_start("p2"));
        turns.start("p2".to_string());
        assert_eq!(turns.open(), Some("p2"));
        assert!(!turns.may_start("p3"), "one at a time");
        assert!(turns.finish());
        assert_eq!(turns.open(), None);
        assert!(!turns.may_start("p2"));
        assert!(turns.may_start("p3"));
    }

    /// The turn of a message that came too late names the note it was sent as:
    /// by its words, the later of two that say the same first, and each once.
    #[test]
    fn a_turn_of_its_own_names_the_note_it_answers() {
        let now = chrono::Utc::now();
        let note = |id: &str, text: &str| {
            FeedbackItem::new_native(id.to_string(), text.to_string(), now, None, true)
        };
        let notes = [
            note("1", "go"),
            note("2", "go  on"),
            note("3", "go"),
            note("4", "Attached 1 attachment"),
        ];
        let mut turns = AgentTurns::default();
        let mut run = |prompt_id: &str, message: Option<&str>| {
            if let Some(message) = message {
                turns.announce(prompt_id, message.to_string());
            }
            turns.start(prompt_id.to_string());
            let note = turns.late_note(&notes).map(|note| note.id.clone());
            assert!(turns.late_note(&notes).is_none(), "{prompt_id} has one message");
            turns.finish();
            note
        };
        assert_eq!(run("p1", None), None, "a turn nobody announced");
        assert_eq!(run("p2", Some("go on\n\n[context]")).as_deref(), Some("2"));
        assert_eq!(run("p3", Some("go")).as_deref(), Some("3"));
        assert_eq!(run("p4", Some("go")).as_deref(), Some("1"));
        assert_eq!(run("p5", Some("")).as_deref(), Some("4"));
        assert_eq!(run("p6", Some("go")), None);

        // An announcement waits for its own turn.
        turns.announce("p8", "go".to_string());
        turns.start("p7".to_string());
        assert!(turns.late_note(&[note("5", "go")]).is_none());
        turns.finish();
        turns.start("p8".to_string());
        assert!(turns.late_note(&[note("5", "go")]).is_some());
    }
}
