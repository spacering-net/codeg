//! ACP dialect for GitHub Copilot (`copilot --acp`).
//!
//! What it changes from plain ACP:
//!
//! * **Turns.** Copilot answers a prompt only once all it left running in the
//!   background is over ([`TurnFlag::PromptOutlivesReply`]), and goes on by
//!   itself each time something is. The session events `initialize` asks it for
//!   ([`SESSION_EVENT_METHOD`]) say where a reply begins and ends
//!   ([`TurnFrame::IdleOutput`], [`TurnFrame::TurnEnd`]).
//! * **Background work.** What runs behind the conversation is read off the
//!   results of the calls that left it there, and that it is over off the
//!   results of the calls Copilot looks at it with ([`Background`]).
//! * **Sub-agents.** A launch is an Agent card. The updates of a sub-agent name
//!   it, and go into the card of its launch while that is on screen. What it
//!   does later is in no card, here as in the history.
//! * **Its own words.** What Copilot itself says, a failure among it, is a
//!   reply chunk without a message id ([`own_words`]).
//! * **Results.** A result is an object, whose text the card shows, and the
//!   last line of a command's has its exit code.
//! * **Model providers.** One is all in the environment, and its model stands
//!   beside those of a GitHub account ([`run_on_provider`]).
//! * **MCP.** Copilot reads the servers in its own `~/.copilot/mcp-config.json`,
//!   which codeg's MCP settings UI manages, so codeg forwards none of the
//!   file's.

use std::collections::{BTreeMap, HashMap};

use agent_client_protocol::schema::v1::{ErrorCode, SessionConfigOption};
use serde_json::{json, Map, Value};

use super::selectors::{model_selector, MODEL_OPTION_ID};
use super::{
    AcpDialect, BoxFuture, ChunkEdit, ChunkFrame, ChunkStream, ClientCapabilityExtras,
    DialectState, HandshakeFlag, InitInfo, RawFrame, SelectorFlag, SharedState, Spawn, ToolEdit,
    ToolFrame, TurnFlag, TurnFrame,
};
use crate::acp::connection::agent_error_text;
use crate::acp::model_capacity;
use crate::acp::provider_binding::{models_and_first, LaunchProvider, ResolvedBinding};
use crate::acp::session_state::SessionState;
use crate::acp::types::{
    AcpEvent, BackgroundOutstandingTask, BackgroundSettledInfo, BackgroundTaskKind,
    SessionConfigKindInfo, SessionConfigOptionInfo, SessionFailureRecord, SessionNotice,
    BACKGROUND_TASK_DESCRIPTION_MAX_CHARS,
};
use crate::models::agent::AgentType;
use crate::models::model_provider::ProviderProtocol;
use crate::parsers::claude::background_task_marker;
use crate::parsers::copilot::{
    background_agent, background_result, background_shell, is_refused_key, shell_exit,
    shell_read_input, subagent_input, SHELL_READ_TOOL,
};
use crate::parsers::truncate_str;

/// Copilot's name for its own part of a `_meta`.
const META_KEY: &str = "github.com/copilot";

/// The notification a session event comes as: `{sessionId, type, data,
/// agentId?}`, with `agentId` for a sub-agent's.
const SESSION_EVENT_METHOD: &str = "github.com/copilot/sessionEvent";

/// A round of a reply begins. A sub-agent's names its launch.
const TURN_START: &str = "assistant.turn_start";
/// A reply is over, whatever it left running.
const REPLY_IDLE: &str = "assistant.idle";
/// A reply is over and nothing runs any more.
const SESSION_IDLE: &str = "session.idle";

/// The title of a look at a background command's output, a tool call with no
/// name of its own on the wire.
const SHELL_READ_TITLE: &str = "Reading shell output";
/// How the look at a background sub-agent that is through starts.
const AGENT_IS_IDLE: &str = "Agent is idle ";

/// What Copilot says while it makes a failed model call again.
const RETRYING: &str = "Info: Request failed due to a transient API error. Retrying...";
/// What Copilot says in a turn a Stop, or another prompt, ended.
const STOPPED: &str = "Info: Operation cancelled by user";
/// How it starts to say that it counts the tokens of a model it doesn't know
/// roughly: before the first reply of a session on another vendor's model.
const COUNTS_ROUGHLY: &str = "Warning: No token count multiplier is known for ";

pub struct Copilot;

/// Have a launch run on a model provider of codeg's: the one of Copilot's
/// `COPILOT_PROVIDER_*` variables, with one model. It writes none of them down,
/// and needs no GitHub account beside them.
pub(crate) fn run_on_provider(
    env: &mut BTreeMap<String, String>,
    binding: &ResolvedBinding,
    default_model: Option<&str>,
) {
    let (client, wire_api) = match binding.protocol {
        ProviderProtocol::AnthropicMessages => ("anthropic", ""),
        ProviderProtocol::OpenaiResponses => ("openai", "responses"),
        ProviderProtocol::OpenaiChat | ProviderProtocol::Gemini => ("openai", "completions"),
    };
    for (name, value) in [
        ("COPILOT_PROVIDER_TYPE", client),
        ("COPILOT_PROVIDER_WIRE_API", wire_api),
        ("COPILOT_PROVIDER_BASE_URL", binding.base_url.trim_end_matches('/')),
        ("COPILOT_PROVIDER_API_KEY", binding.api_key.as_str()),
    ] {
        env.insert(name.to_string(), value.to_string());
    }
    let Some((_, model)) = models_and_first(binding, default_model) else {
        return;
    };
    let window = model
        .context_window
        .or_else(|| model_capacity::context_window(&model.id));
    if let Some(window) = window {
        // What the source's own environment says of its model stands.
        env.entry("COPILOT_PROVIDER_MAX_PROMPT_TOKENS".to_string())
            .or_insert_with(|| window.to_string());
    }
    env.insert("COPILOT_MODEL".to_string(), model.id.clone());
    LaunchProvider {
        name: binding.name.clone(),
        model: model.id,
    }
    .tell(env);
}

impl AcpDialect for Copilot {
    /// The built-in's only: a custom agent has no model provider of codeg's.
    fn seed_session_state(&self, spawn: &Spawn<'_>, state: &mut SessionState) -> bool {
        if spawn.agent.is_custom() {
            return false;
        }
        state.launch_provider = LaunchProvider::of(spawn.runtime_env);
        state.launch_provider.is_some()
    }

    fn client_capabilities(&self, extras: &mut ClientCapabilityExtras) {
        // From 1.0.127 on there is `approveReadOnlyShellCommands` as well, to
        // run read-only commands unasked. The mode that asks is to ask.
        extras.meta.insert(
            META_KEY.to_string(),
            json!({
                "interactive": true,
                "events": [TURN_START, REPLY_IDLE, SESSION_IDLE],
            }),
        );
    }

    fn handshake_flag(
        &self,
        flag: HandshakeFlag,
        _agent: AgentType,
        _init: Option<&InitInfo<'_>>,
    ) -> bool {
        // A custom agent of the family has no file codeg manages for it, so it
        // is sent none either way.
        flag == HandshakeFlag::ReadsOwnMcpConfig
    }

    /// A session that is opened again reports the model of the launch
    /// (`COPILOT_MODEL`), and goes on with the last one in its own log until one
    /// is set (1.0.129).
    fn selector_flag(&self, flag: SelectorFlag) -> bool {
        flag == SelectorFlag::AlwaysSetsModel
    }

    fn preferences(
        &self,
        state: &SessionState,
        saved: &BTreeMap<String, String>,
        _options: &[SessionConfigOptionInfo],
    ) -> Option<BTreeMap<String, String>> {
        let provider = state.launch_provider.as_ref()?;
        let mut preferences = saved.clone();
        preferences.insert(MODEL_OPTION_ID.to_string(), provider.model.clone());
        Some(preferences)
    }

    /// Any other model is one of a GitHub account's. The report alone doesn't
    /// say what the next turn runs on (see `selector_flag`).
    fn source_refusal(
        &self,
        state: &SessionState,
        opened: Result<&[SessionConfigOptionInfo], &agent_client_protocol::Error>,
    ) -> Option<String> {
        let provider = state.launch_provider.as_ref()?;
        let why = match opened {
            Ok(options) => match model_selector(options) {
                Some(selector) if selector.current_value != provider.model => {
                    format!("the conversation is on {}", selector.current_value)
                }
                Some(_) if state.asserted_config_values.contains_key(MODEL_OPTION_ID) => {
                    return None;
                }
                Some(_) => format!("{} could not be set for the conversation", provider.model),
                None => "it names no model".to_string(),
            },
            Err(error) if matches!(error.code, ErrorCode::AuthRequired) => agent_error_text(error),
            Err(_) => return None,
        };
        Some(provider.not_in_effect(state.agent_type, &why))
    }

    fn shape_config_options(
        &self,
        state: &mut SessionState,
        _visible: &[SessionConfigOption],
        mut options: Vec<SessionConfigOptionInfo>,
        _update: bool,
    ) -> Option<Vec<SessionConfigOptionInfo>> {
        let model = &state.launch_provider.as_ref()?.model;
        let option = options.iter_mut().find(|option| option.id == MODEL_OPTION_ID);
        if let Some(SessionConfigKindInfo::Select(select)) = option.map(|option| &mut option.kind) {
            select.options.retain(|option| option.value == *model);
            select.groups.clear();
        }
        Some(options)
    }

    fn chunk_frame<'a>(
        &'a self,
        chunk: ChunkFrame<'a>,
        state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, ChunkEdit>> {
        let reply = chunk.stream == ChunkStream::Message;
        if let Some(agent) = sub_agent(chunk.meta) {
            let live = memory.get_or_default::<Live>();
            if reply {
                live.heard(agent, chunk.message_id, chunk.text);
            }
            return Some(Box::pin(async move {
                let card = live.card_of(agent, state).await;
                ChunkEdit {
                    drop: card.is_none(),
                    parent_tool_call_id: card,
                    ..ChunkEdit::default()
                }
            }));
        }
        if !reply || chunk.message_id.is_some() {
            return None;
        }
        let edit = ChunkEdit {
            drop: true,
            events: own_words(chunk.text)?,
            ..ChunkEdit::default()
        };
        Some(Box::pin(std::future::ready(edit)))
    }

    fn tool_frame<'a>(
        &'a self,
        frame: ToolFrame<'a>,
        state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, ToolEdit>> {
        let live = memory.get_or_default::<Live>();
        Some(Box::pin(tool_edit(frame, state, live)))
    }

    fn tool_output(
        &self,
        tool_call_id: &str,
        content: Option<&str>,
        raw_output: &Option<Value>,
        memory: &mut DialectState,
    ) -> Option<Option<String>> {
        if let Some(marker) = memory.get_or_default::<Live>().launched.get(tool_call_id) {
            return Some(Some(marker.clone()));
        }
        // The same text the frame has for its content, when it has one.
        let text = result_text(raw_output.as_ref())?;
        Some(content.is_none().then(|| text.to_string()))
    }

    fn is_subagent_tool(&self, raw_input: Option<&str>) -> bool {
        let input = raw_input.and_then(|raw| serde_json::from_str::<Value>(raw).ok());
        input.is_some_and(|input| {
            let kind = input.get("subagent_type").and_then(Value::as_str);
            kind.is_some_and(|kind| !kind.trim().is_empty()) || subagent_input(&input).is_some()
        })
    }

    fn ext_notification(
        &self,
        frame: &RawFrame<'_>,
        _turn_active: bool,
        memory: &mut DialectState,
    ) -> Option<Vec<AcpEvent>> {
        let event = SessionEvent::of(frame)?;
        let live = memory.get_or_default::<Live>();
        let mut events = Vec::new();
        match (event.kind, event.agent) {
            (TURN_START, Some(agent)) => {
                if let Some(launch) = event.data.get("parentToolCallId").and_then(Value::as_str) {
                    live.launches.insert(agent.to_string(), launch.to_string());
                }
            }
            (SESSION_IDLE, None) => {
                let settled = live.background.settle(|_| true);
                let session = frame.params.get("sessionId").and_then(Value::as_str);
                if let Some(session) = session.filter(|_| !settled.is_empty()) {
                    events.push(live.background.report(session.to_string(), settled));
                }
            }
            _ => {}
        }
        Some(events)
    }

    fn turn_frame(&self, frame: &RawFrame<'_>) -> Option<TurnFrame> {
        if let Some(event) = SessionEvent::of(frame) {
            return match (event.kind, event.agent) {
                (TURN_START, None) => Some(TurnFrame::IdleOutput),
                (REPLY_IDLE | SESSION_IDLE, None) => Some(TurnFrame::TurnEnd),
                _ => None,
            };
        }
        // Copilot goes on after background work with a look at it, ahead of
        // the reply's first round.
        looks_at_background_work(frame).then_some(TurnFrame::IdleOutput)
    }

    fn turn_started(&self, memory: &mut DialectState) {
        let live = memory.get_or_default::<Live>();
        live.asked.clear();
        live.launched.clear();
    }

    fn turn_flag(&self, flag: TurnFlag) -> bool {
        flag == TurnFlag::PromptOutlivesReply
    }
}

/// A session event, borrowed from its notification.
struct SessionEvent<'a> {
    kind: &'a str,
    data: &'a Value,
    /// The sub-agent it is of.
    agent: Option<&'a str>,
}

impl<'a> SessionEvent<'a> {
    fn of(frame: &RawFrame<'a>) -> Option<Self> {
        if frame.method != SESSION_EVENT_METHOD {
            return None;
        }
        Some(Self {
            kind: frame.params.get("type")?.as_str()?,
            data: frame.params.get("data")?,
            agent: frame.params.get("agentId").and_then(Value::as_str),
        })
    }
}

/// The sub-agent an update is of; `None` for the conversation's own.
fn sub_agent(meta: Option<&Map<String, Value>>) -> Option<&str> {
    meta?.get(META_KEY)?.get("agentId")?.as_str()
}

/// The conversation's own call that looks at a background command or a
/// sub-agent.
fn looks_at_background_work(frame: &RawFrame<'_>) -> bool {
    if frame.method != "session/update" || frame.session_update_kind() != Some("tool_call") {
        return false;
    }
    let call = &frame.params["update"];
    let input = &call["rawInput"];
    call["kind"] == "read"
        && call["_meta"][META_KEY]["agentId"].is_null()
        && (input["shellId"].is_string() || input["agent_id"].is_string())
}

/// The text of a call's result, `{content, detailedContent, …}`.
fn result_text(raw_output: Option<&Value>) -> Option<&str> {
    raw_output?.get("content")?.as_str()
}

/// What Copilot itself says in a reply chunk without a message id, as the
/// events that stand for it: a failed model call, which ends the turn
/// `end_turn` all the same, one it makes again, a warning. `None`: a chunk that
/// is none of them, and shows as it is.
fn own_words(text: &str) -> Option<Vec<AcpEvent>> {
    let text = text.trim();
    if text == STOPPED || text.starts_with(COUNTS_ROUGHLY) {
        return Some(Vec::new());
    }
    if text == RETRYING {
        return Some(vec![AcpEvent::TurnRetrying {
            message: text.trim_start_matches("Info: ").to_string(),
            error_status: None,
            attempt: None,
            max_retries: None,
            retry_delay_ms: None,
            echoed_in_reply: false,
            echoed_text: None,
        }]);
    }
    if let Some(warning) = text.strip_prefix("Warning: ") {
        return Some(vec![AcpEvent::SessionNotice {
            notice: SessionNotice {
                severity: "warning".to_string(),
                title: warning.to_string(),
                description: None,
            },
        }]);
    }
    let error = text.strip_prefix("Error: ")?;
    let (title, details) = error.split_once('\n').unwrap_or((error, ""));
    let details = details.trim();
    let category = if is_refused_key(error) { "access" } else { "unknown" };
    Some(vec![AcpEvent::SessionFailure {
        record: SessionFailureRecord {
            id: format!("copilot:{}", uuid::Uuid::new_v4()),
            revision: 1,
            category: category.to_string(),
            severity: "error".to_string(),
            title: title.trim().to_string(),
            details: (!details.is_empty()).then(|| details.to_string()),
            actions: Vec::new(),
            resolved: false,
            echoed_in_reply: false,
            echoed_text: None,
        },
    }])
}

/// What the dialect remembers from frame to frame.
#[derive(Default)]
struct Live {
    /// The call that launched each sub-agent, by the sub-agent's id.
    launches: HashMap<String, String>,
    background: Background,
    /// What the turn's own calls were asked: a result comes without it.
    asked: HashMap<String, Asked>,
    /// What each launch in the background shows for a result, by its call.
    launched: HashMap<String, String>,
    /// The calls of sub-agents that are in a card without a result, by the
    /// launch that card is of.
    nested: HashMap<String, String>,
}

#[derive(Default)]
struct Asked {
    description: Option<String>,
    /// The sub-agent the call looks at.
    agent: Option<String>,
}

/// What Copilot left running behind the conversation, in the order it did.
#[derive(Default)]
struct Background {
    running: Vec<Running>,
}

struct Running {
    /// The shell's or the sub-agent's own id.
    id: String,
    task: BackgroundOutstandingTask,
    /// A sub-agent's last words, with the id of the message they are in.
    said: Option<(Option<String>, String)>,
}

impl Background {
    fn started(&mut self, id: &str, kind: BackgroundTaskKind, call: &str, asked: Option<&Asked>) {
        let task_id = match kind {
            BackgroundTaskKind::Agent => id,
            // A shell's is a number, which says little outside its session.
            BackgroundTaskKind::Shell => call,
        };
        let description = asked.and_then(|asked| asked.description.as_deref());
        self.running.push(Running {
            id: id.to_string(),
            task: BackgroundOutstandingTask {
                task_id: task_id.to_string(),
                kind,
                tool_use_id: Some(call.to_string()),
                description: description
                    .map(|text| truncate_str(text, BACKGROUND_TASK_DESCRIPTION_MAX_CHARS)),
                started_at_ms: chrono::Utc::now().timestamp_millis(),
            },
            said: None,
        });
    }

    /// Take out what `is_over`.
    fn settle(&mut self, is_over: impl FnMut(&Running) -> bool) -> Vec<BackgroundSettledInfo> {
        let (over, running): (Vec<_>, Vec<_>) = std::mem::take(&mut self.running)
            .into_iter()
            .partition(is_over);
        self.running = running;
        over.into_iter()
            .map(|it| BackgroundSettledInfo {
                task_id: it.task.task_id,
                status: "completed".to_string(),
                summary: None,
                tool_use_id: it.task.tool_use_id,
                result: it.said.map(|(_, text)| background_result(&text)),
                interim: false,
            })
            .collect()
    }

    /// What runs now, with what has just `settled`.
    fn report(&self, session_id: String, settled: Vec<BackgroundSettledInfo>) -> AcpEvent {
        AcpEvent::BackgroundActivity {
            session_id,
            turns: Vec::new(),
            outstanding: u32::try_from(self.running.len()).unwrap_or(u32::MAX),
            outstanding_tasks: self.running.iter().map(|it| it.task.clone()).collect(),
            settled,
            watermark: 0,
        }
    }
}

impl Live {
    /// The sub-agent `agent`, when it runs in the background.
    fn in_background(&mut self, agent: &str) -> Option<&mut Running> {
        let launch = self.launches.get(agent)?.as_str();
        self.background
            .running
            .iter_mut()
            .find(|it| it.task.tool_use_id.as_deref() == Some(launch))
    }

    fn heard(&mut self, agent: &str, message_id: Option<&str>, text: &str) {
        let Some(running) = self.in_background(agent) else {
            return;
        };
        match &mut running.said {
            Some((message, said)) if message.as_deref() == message_id => said.push_str(text),
            said => *said = Some((message_id.map(str::to_string), text.to_string())),
        }
    }

    /// The launch whose card shows what `agent` does; `None` when its turn is
    /// over.
    async fn card_of(&self, agent: &str, state: &SharedState) -> Option<String> {
        let launch = self.launches.get(agent)?;
        let state = state.read().await;
        let on_screen = state.active_tool_calls.contains_key(launch);
        on_screen.then(|| launch.clone())
    }

    /// Read the result of one of the conversation's own calls. What settled
    /// with it, or `None` when it says nothing about background work.
    fn result(&mut self, call: &str, result: &str) -> Option<Vec<BackgroundSettledInfo>> {
        let asked = self.asked.get(call);
        if let Some(agent) = background_agent(result) {
            let marker = background_task_marker(agent, None, None, None, false);
            self.launched.insert(call.to_string(), marker);
            self.background
                .started(agent, BackgroundTaskKind::Agent, call, asked);
            return Some(Vec::new());
        }
        if let Some(shell) = background_shell(result) {
            self.background
                .started(shell, BackgroundTaskKind::Shell, call, asked);
            return Some(Vec::new());
        }
        let (kind, id) = match shell_exit(result) {
            Some((shell, _)) => (BackgroundTaskKind::Shell, shell),
            None if result.starts_with(AGENT_IS_IDLE) => {
                (BackgroundTaskKind::Agent, asked?.agent.as_deref()?)
            }
            None => return None,
        };
        let settled = self
            .background
            .settle(|it| it.task.kind == kind && it.id == id);
        (!settled.is_empty()).then_some(settled)
    }
}

/// [`AcpDialect::tool_frame`].
async fn tool_edit(frame: ToolFrame<'_>, state: &SharedState, live: &mut Live) -> ToolEdit {
    let mut edit = ToolEdit::default();
    let done = matches!(frame.status, Some("completed" | "failed"));
    let agent = sub_agent(frame.meta.as_ref());
    if let Some(agent) = agent {
        // What it said before it went on was not its answer.
        if let Some(running) = live.in_background(agent).filter(|_| frame.opening) {
            running.said = None;
        }
        let call = frame.tool_call_id;
        // A call that is in the card gets its result after the turn as well.
        let card = match live.nested.get(call).filter(|_| !frame.opening) {
            Some(card) => Some(card.clone()),
            None => live.card_of(agent, state).await,
        };
        let Some(card) = card else {
            edit.drop = true;
            return edit;
        };
        if done {
            live.nested.remove(call);
        } else {
            live.nested.insert(call.to_string(), card.clone());
        }
        edit.parent_tool_call_id = Some(card);
    }

    let input = frame.raw_input.as_ref();
    if let Some(launch) = input.and_then(subagent_input) {
        *frame.raw_input = Some(launch);
        edit.marks_subagent = true;
    } else if frame.title == Some(SHELL_READ_TITLE) {
        if let Some(read) = input.and_then(shell_read_input) {
            *frame.raw_input = Some(read);
            edit.title = Some(SHELL_READ_TOOL.to_string());
        }
    }
    if agent.is_none() && frame.opening {
        let text = |key: &str| {
            let value = frame.raw_input.as_ref()?.get(key)?.as_str()?;
            Some(value.to_string())
        };
        let asked = Asked {
            description: text("description"),
            agent: text("agent_id"),
        };
        live.asked.insert(frame.tool_call_id.to_string(), asked);
    }

    let Some(result) = result_text(frame.raw_output.as_ref()).filter(|_| done) else {
        return edit;
    };
    if let Some((_, code)) = shell_exit(result) {
        edit.meta.insert("codeg.exitCode".to_string(), json!(code));
    }
    if agent.is_none() {
        if let Some(settled) = live.result(frame.tool_call_id, result) {
            // Behind the frame: the launch's card is settled as one.
            if let Some(session) = state.read().await.external_id.clone() {
                edit.events_after
                    .push(live.background.report(session, settled));
            }
        }
    }
    edit
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::dialect::dialect_for;

    #[test]
    fn a_copilot_agent_speaks_this_dialect() {
        assert_eq!(
            dialect_for(AgentType::Copilot).name(),
            std::any::type_name::<Copilot>()
        );
    }

    #[test]
    fn the_events_around_a_reply_are_asked_for_and_nothing_else() {
        let mut extras = ClientCapabilityExtras::default();
        Copilot.client_capabilities(&mut extras);
        let asked = json!({
            "interactive": true,
            "events": ["assistant.turn_start", "assistant.idle", "session.idle"],
        });
        assert_eq!(
            extras,
            ClientCapabilityExtras {
                meta: Map::from_iter([("github.com/copilot".to_string(), asked)]),
                ..Default::default()
            }
        );
    }

    #[test]
    fn copilot_reads_its_own_mcp_file_and_takes_the_wire() {
        for agent in [AgentType::Copilot, AgentType::Custom("my-copilot")] {
            assert!(Copilot.handshake_flag(HandshakeFlag::ReadsOwnMcpConfig, agent, None));
            assert!(!Copilot.handshake_flag(HandshakeFlag::NoWireMcp, agent, None));
        }
    }

    // -- a model provider of codeg's ----------------------------------------

    use crate::acp::opencode_source::tests::options;
    use crate::models::model_provider::ProviderModelEntry;

    fn binding(protocol: ProviderProtocol, base_url: &str) -> ResolvedBinding {
        ResolvedBinding {
            id: "codeg-0123456789".to_string(),
            name: "My gateway".to_string(),
            protocol,
            base_url: base_url.to_string(),
            api_key: "sk-secret".to_string(),
            model: Some("m1".to_string()),
            models: vec![ProviderModelEntry {
                id: "m1".to_string(),
                name: Some("Model One".to_string()),
                context_window: Some(400_000),
            }],
        }
    }

    /// The environment of a launch on `binding`, over what the source has
    /// itself.
    fn launch_env(
        binding: &ResolvedBinding,
        model: Option<&str>,
        own: &[(&str, &str)],
    ) -> BTreeMap<String, String> {
        let mut env: BTreeMap<String, String> = own
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        run_on_provider(&mut env, binding, model);
        env
    }

    /// A session of a launch on My gateway's m1, or of one on something else.
    fn session(agent: AgentType, on_provider: bool) -> SessionState {
        let gateway = binding(ProviderProtocol::OpenaiChat, "https://gw.example/v1");
        let env = if on_provider {
            launch_env(&gateway, None, &[])
        } else {
            BTreeMap::new()
        };
        let mut state =
            SessionState::new("conn-copilot".to_string(), agent, None, "main".to_string(), None);
        Copilot.seed_session_state(
            &Spawn {
                agent,
                family: AgentType::Copilot,
                knob_env: &env,
                runtime_env: &env,
                cwd: std::path::Path::new("/w"),
                session_id: None,
            },
            &mut state,
        );
        state
    }

    fn saved(model: &str) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("model".to_string(), model.to_string()),
            ("allow_all".to_string(), "off".to_string()),
        ])
    }

    #[test]
    fn a_provider_is_all_in_the_environment() {
        use ProviderProtocol::{AnthropicMessages, OpenaiChat, OpenaiResponses};
        for (protocol, url, client, wire_api) in [
            (OpenaiChat, "https://gw.example/v1", "openai", "completions"),
            (OpenaiResponses, "https://gw.example/v1", "openai", "responses"),
            // Without the version; the variable that says no more is removed.
            (AnthropicMessages, "https://gw.example", "anthropic", ""),
        ] {
            let env = launch_env(&binding(protocol, &format!("{url}/")), None, &[]);
            let expected = [
                ("CODEG_LAUNCH_PROVIDER", r#"{"name":"My gateway","model":"m1"}"#),
                ("COPILOT_MODEL", "m1"),
                ("COPILOT_PROVIDER_API_KEY", "sk-secret"),
                ("COPILOT_PROVIDER_BASE_URL", url),
                ("COPILOT_PROVIDER_MAX_PROMPT_TOKENS", "400000"),
                ("COPILOT_PROVIDER_TYPE", client),
                ("COPILOT_PROVIDER_WIRE_API", wire_api),
            ];
            let env: Vec<(&str, &str)> = env
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str()))
                .collect();
            assert_eq!(env, expected);
        }
    }

    #[test]
    fn the_source_says_which_model_and_how_large() {
        let mut gateway = binding(ProviderProtocol::OpenaiChat, "https://gw.example/v1");
        let size = "COPILOT_PROVIDER_MAX_PROMPT_TOKENS";
        let env = launch_env(&gateway, Some("m9"), &[]);
        assert_eq!(env["COPILOT_MODEL"], "m9");
        assert!(!env.contains_key(size));
        assert_eq!(LaunchProvider::of(&env).expect("a provider").model, "m9");
        assert_eq!(launch_env(&gateway, None, &[(size, "64000")])[size], "64000");

        // None at all: the launch is refused before this, and only looked at.
        gateway.model = None;
        gateway.models.clear();
        let env = launch_env(&gateway, None, &[]);
        assert_eq!(env["COPILOT_PROVIDER_API_KEY"], "sk-secret");
        assert!(LaunchProvider::of(&env).is_none());
    }

    /// `auto`, and with an account the models of GitHub's, stand beside the
    /// provider's own (recorded, 1.0.129).
    #[test]
    fn a_provider_s_session_runs_on_its_model_alone() {
        let mut state = session(AgentType::Copilot, true);
        let both = ["auto", "m1"];
        for opened in [options("auto", &both), options("m1", &both)] {
            let preferences = Copilot.preferences(&state, &saved("auto"), &opened);
            assert_eq!(preferences, Some(saved("m1")));
        }
        assert!(Copilot.source_refusal(&state, Ok(&options("m1", &both))).is_some());
        state.asserted_config_values = saved("m1");
        let refusal =
            |opened: &[SessionConfigOptionInfo]| Copilot.source_refusal(&state, Ok(opened));
        assert_eq!(refusal(&options("m1", &both)), None);
        let refused = refusal(&options("auto", &["auto"])).expect("a refusal");
        assert!(refused.contains("My gateway") && refused.contains("auto"), "{refused}");
        assert!(refusal(&[]).is_some());
        let error = agent_client_protocol::Error::auth_required();
        assert!(Copilot.source_refusal(&state, Err(&error)).is_some());
        let error = agent_client_protocol::Error::internal_error();
        assert_eq!(Copilot.source_refusal(&state, Err(&error)), None);

        let shown = Copilot.shape_config_options(&mut state, &[], options("m1", &both), true);
        let selector = shown.as_deref().and_then(model_selector).expect("a menu");
        let offered: Vec<&str> = selector.options.iter().map(|row| row.value.as_str()).collect();
        assert_eq!(offered, ["m1"]);
    }

    #[test]
    fn a_session_on_anything_else_is_left_alone() {
        let own = options("auto", &["auto", "gpt-5.5"]);
        for mut state in [
            session(AgentType::Copilot, false),
            session(AgentType::Custom("my-copilot"), true),
        ] {
            assert_eq!(Copilot.preferences(&state, &saved("auto"), &own), None);
            assert_eq!(Copilot.source_refusal(&state, Ok(&own)), None);
            let shown = Copilot.shape_config_options(&mut state, &[], own.clone(), false);
            assert_eq!(shown, None);
        }
    }

    // -- what it says itself -------------------------------------------------

    /// As recorded with 1.0.129.
    #[test]
    fn a_refused_key_is_an_access_failure() {
        let category = |text: &str| match own_words(text).as_deref() {
            Some([AcpEvent::SessionFailure { record }]) => record.category.clone(),
            other => panic!("a failure expected, got {other:?}"),
        };
        let refused = "Error: Authentication failed with provider at https://gateway.invalid/v1 \
                       (HTTP 401).\n  Check your COPILOT_PROVIDER_API_KEY.";
        assert_eq!(category(refused), "access");
        assert_eq!(category("Error: No model (HTTP 404)."), "unknown");
    }

    #[test]
    fn what_copilot_itself_says_is_told_by_its_fixed_form() {
        assert!(own_words(STOPPED).is_some_and(|events| events.is_empty()));
        let roughly = "Warning: No token count multiplier is known for Anthropic model \"m1\". \
                       Token estimates will use the 1.0 fallback; configure a recognized \
                       canonical model ID to enable model-specific token counting.";
        assert!(own_words(roughly).is_some_and(|events| events.is_empty()));
        match own_words(RETRYING).as_deref() {
            Some([AcpEvent::TurnRetrying { message, .. }]) => assert_eq!(
                message,
                "Request failed due to a transient API error. Retrying..."
            ),
            other => panic!("the retry banner expected, got {other:?}"),
        }
        match own_words("Warning: the MCP server jira did not start").as_deref() {
            Some([AcpEvent::SessionNotice { notice }]) => {
                assert_eq!(notice.severity, "warning");
                assert_eq!(notice.title, "the MCP server jira did not start");
            }
            other => panic!("a notice expected, got {other:?}"),
        }
        match own_words("Error: No model (HTTP 404).\n  Check the name.").as_deref() {
            Some([AcpEvent::SessionFailure { record }]) => {
                assert_eq!(record.title, "No model (HTTP 404).");
                assert_eq!(record.details.as_deref(), Some("Check the name."));
                assert_eq!(record.severity, "error");
                assert!(!record.resolved);
            }
            other => panic!("a failure expected, got {other:?}"),
        }
        for reply in [
            "Info: the answer to a slash command",
            "There was an Error: a file is missing",
            "Error",
            "",
        ] {
            assert!(own_words(reply).is_none(), "{reply:?}");
        }
    }

    /// The model may well write such a sentence itself: its text has an id.
    #[tokio::test]
    async fn a_reply_that_reads_like_copilots_own_words_stays_a_reply() {
        let state: SharedState = std::sync::Arc::new(tokio::sync::RwLock::new(
            crate::acp::session_state::SessionState::new(
                "conn".to_string(),
                AgentType::Copilot,
                None,
                "win".to_string(),
                None,
            ),
        ));
        let mut memory = DialectState::default();
        for (message_id, stream, taken) in [
            (None, ChunkStream::Message, true),
            (Some("m1"), ChunkStream::Message, false),
            (None, ChunkStream::Thought, false),
        ] {
            let chunk = ChunkFrame {
                agent: AgentType::Copilot,
                stream,
                text: "Error: a file is missing",
                message_id,
                meta: None,
            };
            let edit = match Copilot.chunk_frame(chunk, &state, &mut memory) {
                Some(edit) => Some(edit.await),
                None => None,
            };
            assert_eq!(edit.is_some_and(|edit| edit.drop), taken, "{message_id:?}");
        }
    }

    #[test]
    fn a_turn_begins_and_ends_with_the_conversations_own_events() {
        let of = |method, params: Value| {
            Copilot.turn_frame(&RawFrame {
                method,
                params: &params,
            })
        };
        let event = |kind: &str| {
            let params = json!({"sessionId": "s1", "type": kind, "data": {}});
            of(SESSION_EVENT_METHOD, params)
        };
        assert_eq!(event(TURN_START), Some(TurnFrame::IdleOutput));
        assert_eq!(event(REPLY_IDLE), Some(TurnFrame::TurnEnd));
        assert_eq!(event(SESSION_IDLE), Some(TurnFrame::TurnEnd));
        assert_eq!(event("session.title_changed"), None);
        for kind in [TURN_START, REPLY_IDLE] {
            let sub_agents = json!({"sessionId": "s1", "type": kind, "data": {}, "agentId": "a1"});
            assert_eq!(of(SESSION_EVENT_METHOD, sub_agents), None, "{kind}");
        }

        let call = |kind: &str, input: Value, meta: Value| {
            let update = json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "c1",
                "title": "Reading shell output",
                "kind": kind,
                "rawInput": input,
                "_meta": meta,
            });
            of("session/update", json!({"sessionId": "s1", "update": update}))
        };
        let shell = json!({"shellId": "0", "delay": 0});
        assert_eq!(
            call("read", shell.clone(), Value::Null),
            Some(TurnFrame::IdleOutput)
        );
        assert_eq!(
            call("read", json!({"agent_id": "a1"}), Value::Null),
            Some(TurnFrame::IdleOutput)
        );
        assert_eq!(call("read", json!({"path": "a.rs"}), Value::Null), None);
        let sub_agents = json!({META_KEY: {"agentId": "a1"}});
        assert_eq!(call("read", shell, sub_agents), None);
    }

    #[test]
    fn a_launch_is_known_by_its_input() {
        for launch in [
            r#"{"agent_type":"explore","prompt":"look","description":"look"}"#,
            r#"{"subagent_type":"explore","prompt":"look"}"#,
        ] {
            assert!(Copilot.is_subagent_tool(Some(launch)), "{launch}");
        }
        for other in [
            Some(r#"{"command":"ls","description":"look"}"#),
            Some(r#"{"agent_id":"a1","since_turn":0}"#),
            Some("look"),
            None,
        ] {
            assert!(!Copilot.is_subagent_tool(other), "{other:?}");
        }
    }

    #[test]
    fn a_results_text_is_shown_once() {
        let mut memory = DialectState::default();
        let raw = Some(json!({"content": "hi", "detailedContent": "hi"}));
        let mut output = |content, raw: &Option<Value>| {
            Copilot.tool_output("c1", content, raw, &mut memory)
        };
        assert_eq!(output(Some("hi"), &raw), Some(None));
        assert_eq!(output(None, &raw), Some(Some("hi".to_string())));
        assert_eq!(output(Some("hi"), &None), None);
    }
}
