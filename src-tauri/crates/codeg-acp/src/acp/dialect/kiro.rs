//! ACP dialect for Kiro CLI (`kiro-cli acp`).
//!
//! - **Launch**: the Kiro panel's permission mode is `--trust-all-tools`, a
//!   codeg-side knob (`KIRO_TRUST_ALL_TOOLS`; the CLI reads no such env var),
//!   appended after the recipe on every channel.
//! - **MCP**: `kiro-cli acp` loads `<KIRO_HOME>/settings/mcp.json`, which
//!   codeg's MCP page manages, so nothing is forwarded over the wire.
//! - **Commands**: its slash-command list comes as `_kiro.dev/commands/available`
//!   instead of the standard `available_commands_update`, right after
//!   `session/new` answers — before any session router exists, so it is taken
//!   on the connection-level chain.
//! - **Tools**: its frames name the tool only in the opening frame's
//!   `_meta.kiro.toolName` and send the arguments in Kiro's own shape; each
//!   frame is rewritten into the canonical form the history parser gives the
//!   call (`crate::parsers::kiro::canonical_tool`), and its result envelope is
//!   unwrapped. A permission request's `toolCall` is rewritten the same way.
//! - **Selectors**: its agent, model, thinking and effort selectors are all
//!   codeg's own ([`selectors`]). `session/load` is sent untyped so its legacy
//!   `models` can be read; `_kiro.dev/metadata` and `_kiro.dev/agent/switched`
//!   move them, taken on the connection-level chain like the command list (the
//!   first metadata races the `session/new` reply the same way).

use std::collections::HashMap;

use serde_json::{Map, Value};

use super::{
    AcpDialect, BoxFuture, ConnectionFrame, DialectHost, DialectState, HandshakeFlag, InitInfo,
    Launch, RawFrame, SelectorFlag, SelectorSource, SessionEvents, SetterOutcome, SharedState,
    ToolEdit, ToolFrame,
};
use crate::acp::types::{AcpEvent, AvailableCommandInfo, KiroReasoning};
use crate::models::agent::AgentType;
use crate::parsers::kiro::CanonicalTool;

pub(crate) mod selectors;

/// The flag the panel's permission mode turns on: every tool call is
/// auto-approved instead of reaching the permission card.
const TRUST_ALL_TOOLS_FLAG: &str = "--trust-all-tools";

/// Kiro's slash-command list.
const COMMANDS_AVAILABLE_METHOD: &str = "_kiro.dev/commands/available";

/// Kiro's per-session status: `{sessionId, contextUsagePercentage, reasoning}`,
/// sent after `session/new` and after every model or effort change.
const METADATA_METHOD: &str = "_kiro.dev/metadata";

/// Kiro's report that the session's agent config (its ACP mode) changed:
/// `{sessionId, agentName, previousAgentName, …}`. `/plan`, `/guide` and
/// `/agent swap` switch it from inside a prompt, and Kiro says so here rather
/// than in a `current_mode_update`.
const AGENT_SWITCHED_METHOD: &str = "_kiro.dev/agent/switched";

/// `_meta` namespace Kiro stamps on its tool calls (`{"toolName", "mcpServerName"?}`).
const KIRO_META_KEY: &str = "kiro";

/// Kiro's mode selector id: the id the composer and
/// `order_preferred_config_values` already treat as the session mode.
pub(crate) const KIRO_MODE_OPTION_ID: &str = "mode";

pub struct Kiro;

impl AcpDialect for Kiro {
    /// `--trust-all-tools` after the recipe, unless the recipe already passes
    /// it (a custom agent's recipe is hand-edited). The other end-of-recipe and
    /// root flags codeg adds are other families', so the launch is handled.
    fn launch_args(&self, launch: &Launch<'_>, args: &mut Vec<String>) -> bool {
        let wanted = crate::acp::connection::kiro_trust_all_tools_enabled(
            launch
                .knob_env
                .get(crate::acp::connection::KIRO_TRUST_ALL_TOOLS_ENV)
                .map(String::as_str),
        );
        if wanted && !crate::acp::connection::args_carry_flag(args, TRUST_ALL_TOOLS_FLAG) {
            args.push(TRUST_ALL_TOOLS_FLAG.to_string());
        }
        true
    }

    /// The CLI's fact, so a custom agent that launches kiro-cli has it too.
    fn handshake_flag(
        &self,
        flag: HandshakeFlag,
        _agent: AgentType,
        _init: Option<&InitInfo<'_>>,
    ) -> bool {
        flag == HandshakeFlag::ReadsOwnMcpConfig
    }

    /// Kiro reports its model catalog only in the reply's top-level `models`
    /// ([`selectors::synthesize_kiro_model_option`]), which the typed
    /// `session/load` drops.
    fn selector_flag(&self, flag: SelectorFlag) -> bool {
        flag == SelectorFlag::CapturesLoadModels
    }

    /// Kiro's own selectors, once the answer lists its models. Without that
    /// list the standard path, which is what an older or future Kiro that
    /// speaks config options would want anyway.
    fn establish_selectors<'a>(
        &'a self,
        host: &'a dyn DialectHost,
        source: SelectorSource<'a>,
    ) -> Option<BoxFuture<'a, ()>> {
        let model = selectors::synthesize_kiro_model_option(source.models)?;
        Some(Box::pin(selectors::establish_kiro_selectors(
            host, source, model,
        )))
    }

    /// Each on the channel Kiro takes it on; any other option the standard way.
    fn set_config_option<'a>(
        &'a self,
        host: &'a dyn DialectHost,
        session_id: &'a str,
        config_id: &'a str,
        value_id: &'a str,
    ) -> Option<BoxFuture<'a, Result<SetterOutcome, agent_client_protocol::Error>>> {
        Some(Box::pin(selectors::set_kiro_config_option(
            host, session_id, config_id, value_id,
        )))
    }

    /// Kiro's ACP modes are the synthesized `mode` selector.
    fn mode_option_id(&self) -> Option<&'static str> {
        Some(KIRO_MODE_OPTION_ID)
    }

    /// The command list, and the two reports that move the selectors on screen
    /// (see [`selectors`]).
    fn connection_frame<'a>(
        &'a self,
        frame: RawFrame<'a>,
        events: &'a dyn SessionEvents,
    ) -> Option<BoxFuture<'a, ConnectionFrame>> {
        match frame.method {
            COMMANDS_AVAILABLE_METHOD => Some(Box::pin(std::future::ready(
                ConnectionFrame::Taken(commands_available_events(frame.params)),
            ))),
            METADATA_METHOD => {
                let reasoning = metadata_reasoning(frame.params);
                Some(Box::pin(async move {
                    if let Some(reasoning) = reasoning {
                        selectors::apply_kiro_metadata(events, reasoning).await;
                    }
                    ConnectionFrame::Taken(Vec::new())
                }))
            }
            AGENT_SWITCHED_METHOD => {
                let mode_id = switched_agent(frame.params);
                Some(Box::pin(async move {
                    if let Some(mode_id) = mode_id {
                        selectors::follow_kiro_agent_switch(events, mode_id).await;
                    }
                    ConnectionFrame::Taken(Vec::new())
                }))
            }
            _ => None,
        }
    }

    /// Each frame's canonical input (and its card's `canonicalToolName` on the
    /// opening one), from the tool remembered for the call.
    fn tool_frame<'a>(
        &'a self,
        frame: ToolFrame<'a>,
        _state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, ToolEdit>> {
        let memory = memory.get_or_default::<KiroMemory>();
        let tool = memory.note_frame(
            frame.tool_call_id,
            frame.meta.as_ref(),
            frame.raw_input.as_ref(),
        );
        let mut edit = ToolEdit::default();
        if let Some(tool) = &tool {
            // Kiro's `write` ships the edit as a `Diff` too (a create's with
            // old == new); the canonical input already carries it.
            edit.omit_diffs = true;
            // An update without input keeps the reducer's prior one.
            if frame.opening || frame.raw_input.is_some() {
                edit.input_text = Some(tool.input.to_string());
            }
        }
        if frame.opening {
            if let Some(kiro) = stamped_kiro_meta(tool.as_ref(), frame.meta.as_ref()) {
                edit.meta.insert(KIRO_META_KEY.to_string(), kiro);
            }
        }
        memory.frame = Some((frame.tool_call_id.to_string(), tool));
        // Dropped at a final status; never on the opening frame (a replay opens
        // a call already settled).
        if !frame.opening
            && matches!(
                frame.status,
                Some("completed" | "failed" | "cancelled" | "error")
            )
        {
            memory.calls.remove(frame.tool_call_id);
        }
        Some(Box::pin(std::future::ready(edit)))
    }

    /// Kiro delivers every result on the completion update, wrapped.
    fn tool_output(
        &self,
        tool_call_id: &str,
        _content: Option<&str>,
        raw_output: &Option<Value>,
        memory: &mut DialectState,
    ) -> Option<Option<String>> {
        let tool = memory.get_or_default::<KiroMemory>().tool_for(tool_call_id);
        Some(live_tool_output(raw_output, tool.as_ref()))
    }

    /// Kiro's permission `toolCall` names no tool (no `_meta`), and in its raw
    /// shape a `write` reads as the shell command `create` / `strReplace` and
    /// shows no diff. Rewritten like the live frames, telling the tool by its
    /// arguments — only when they are all the built-in's own, so an MCP call
    /// that shares an argument name keeps every argument on the card (see
    /// `tool_name_from_input`).
    fn permission_tool_call<'a>(
        &'a self,
        _state: &'a SharedState,
        tool_call: &'a mut Value,
    ) -> Option<BoxFuture<'a, ()>> {
        rewrite_permission_tool_call(tool_call);
        Some(Box::pin(std::future::ready(())))
    }

    /// A call the turn left open is not live any more.
    fn turn_started(&self, memory: &mut DialectState) {
        let memory = memory.get_or_default::<KiroMemory>();
        memory.calls.clear();
        memory.frame = None;
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// `_kiro.dev/commands/available {sessionId, commands: [{name: "/compact",
/// description, meta?}, …], prompts}` (verified against 2.24.1). Kiro runs a
/// command it receives as prompt TEXT (`/usage`, `/model <id>`, `/compact`, …
/// each answer with an `agent_message_chunk` and `end_turn`), so listing them
/// is all the composer's `/` menu needs.
#[derive(Debug, serde::Deserialize)]
struct CommandsAvailable {
    /// Read only to hold the payload to its shape: a `sessionId` that is not
    /// a string makes the whole notification malformed.
    #[serde(default, rename = "sessionId")]
    _session_id: Option<String>,
    #[serde(default)]
    commands: Vec<Value>,
    /// Everything else a `/name` runs: skills (`serverName: "skill:…"`), file
    /// prompts from `.kiro/prompts` (`"local"`), and MCP prompts (the server's
    /// name), each `{name, description, arguments[], serverName}`.
    #[serde(default)]
    prompts: Vec<Value>,
}

/// What a `_kiro.dev/commands/available` shows: the composer's command list,
/// or — for a payload that does not decode (a `sessionId` that is not a
/// string, a `commands` that is not a list, …) — nothing, with a warning, so a
/// malformed frame never replaces the menu on screen.
fn commands_available_events(params: &Value) -> Vec<AcpEvent> {
    match serde_json::from_value::<CommandsAvailable>(params.clone()) {
        Ok(list) => vec![AcpEvent::AvailableCommands {
            commands: available_commands(&list),
        }],
        Err(error) => {
            tracing::warn!(target: "codeg_lib::acp::connection",
                "[ACP][Kiro] ignoring a malformed {COMMANDS_AVAILABLE_METHOD}: {error}"
            );
            Vec::new()
        }
    }
}

/// See [`METADATA_METHOD`].
#[derive(Debug, serde::Deserialize)]
struct Metadata {
    /// Read only to hold the payload to its shape, like
    /// [`CommandsAvailable`]'s.
    #[serde(default, rename = "sessionId")]
    _session_id: Option<String>,
    #[serde(default)]
    reasoning: Option<Value>,
}

/// The reasoning state a [`METADATA_METHOD`] reports; `None` when it says
/// nothing of it, or does not decode.
fn metadata_reasoning(params: &Value) -> Option<KiroReasoning> {
    match serde_json::from_value::<Metadata>(params.clone()) {
        Ok(metadata) => metadata
            .reasoning
            .as_ref()
            .map(selectors::parse_kiro_reasoning),
        Err(error) => {
            tracing::warn!(target: "codeg_lib::acp::connection",
                "[ACP][Kiro] ignoring a malformed {METADATA_METHOD}: {error}"
            );
            None
        }
    }
}

/// See [`AGENT_SWITCHED_METHOD`].
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentSwitched {
    /// Read only to hold the payload to its shape, like
    /// [`CommandsAvailable`]'s.
    #[serde(default, rename = "sessionId")]
    _session_id: Option<String>,
    #[serde(default)]
    agent_name: Option<String>,
}

/// The agent config a [`AGENT_SWITCHED_METHOD`] names; `None` when it names
/// none, or does not decode.
fn switched_agent(params: &Value) -> Option<String> {
    match serde_json::from_value::<AgentSwitched>(params.clone()) {
        Ok(switched) => switched
            .agent_name
            .filter(|name| !name.trim().is_empty()),
        Err(error) => {
            tracing::warn!(target: "codeg_lib::acp::connection",
                "[ACP][Kiro] ignoring a malformed {AGENT_SWITCHED_METHOD}: {error}"
            );
            None
        }
    }
}

/// Commands the composer should offer for Kiro, named WITHOUT the leading `/`
/// (the standard ACP spelling the `/` menu prefixes itself).
///
/// Left out: the ones only Kiro's own terminal UI can carry out — `local`
/// commands (`/chat`, `/quit`: they act on the TUI process), the few that open
/// an editor, the clipboard or the microphone of the machine Kiro runs on, and
/// the two that answer a prompt with nothing (checked against 2.24.1):
/// `/prompts` needs the TUI's selection menu, and `/rewind` forks into a new
/// Kiro session codeg would never see. So is any `$`-named entry, which the
/// composer can only send as `$name`. Everything else answers in the
/// conversation.
///
/// The hint is Kiro's own when it has one, else its subcommand list — the
/// commands that take one (`/code`, `/knowledge`, …) print nothing bare, so the
/// menu should say what to type after them.
fn available_commands(list: &CommandsAvailable) -> Vec<AvailableCommandInfo> {
    const TUI_ONLY: &[&str] = &["reply", "paste", "voice", "quit", "prompts", "rewind"];
    let mut seen = std::collections::HashSet::new();
    let mut available: Vec<AvailableCommandInfo> = list
        .commands
        .iter()
        .filter_map(|command| {
            let raw = command.get("name")?.as_str()?.trim();
            let name = raw.strip_prefix('/').unwrap_or(raw).trim();
            let meta = command.get("meta");
            let local = meta
                .and_then(|m| m.get("local"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            // Every built-in's name is reserved, offered here or not: a prompt
            // by that name never runs, because Kiro runs the command.
            if name.is_empty()
                || !seen.insert(name.to_string())
                || local
                || TUI_ONLY.contains(&name)
            {
                return None;
            }
            let input_hint = meta
                .and_then(|m| m.get("hint"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|hint| !hint.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    let subcommands: Vec<&str> = meta?
                        .get("subcommands")?
                        .as_array()?
                        .iter()
                        .filter_map(Value::as_str)
                        .collect();
                    (!subcommands.is_empty()).then(|| subcommands.join(" | "))
                });
            Some(AvailableCommandInfo {
                name: name.to_string(),
                description: command
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                input_hint,
                skill: false,
                skill_path: None,
            })
        })
        .collect();
    // Skills, `.kiro/prompts` files and MCP prompts. Kiro resolves a prompt
    // text of `/name args` against the same list, local files first, then
    // skills, then MCP (verified against kiro-cli 2.24.1: each kind answers
    // when sent as plain prompt text), so they are offered as commands. A
    // name a built-in command already took is skipped, as Kiro itself would
    // run the command.
    available.extend(list.prompts.iter().filter_map(|prompt| {
        let name = prompt.get("name")?.as_str()?.trim();
        let name = name.strip_prefix('/').unwrap_or(name).trim();
        if name.is_empty() || !seen.insert(name.to_string()) {
            return None;
        }
        let description = prompt
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| prompt_source_label(prompt));
        Some(AvailableCommandInfo {
            name: name.to_string(),
            description,
            input_hint: prompt_input_hint(prompt),
            skill: false,
            skill_path: None,
        })
    }));
    // The composer sends a command named `$x` as `$x`, the token codex-acp
    // gives its skills (`commandInvocationToken` in invocation-reference.ts),
    // and Kiro runs only `/x`: picked from the menu, such an entry never runs.
    available.retain(|command| !command.name.starts_with('$'));
    available
}

/// What a prompt with no description of its own says in the slash menu: where
/// it comes from.
fn prompt_source_label(prompt: &Value) -> String {
    match prompt.get("serverName").and_then(Value::as_str) {
        Some(server) if server.starts_with("skill:") => "Skill".to_string(),
        Some("local") | None => "Prompt".to_string(),
        Some(server) => format!("MCP prompt ({server})"),
    }
}

/// The argument hint for a prompt: the names of its declared arguments. A skill
/// or file prompt declares only Kiro's catch-all `args` ("All arguments"),
/// which says nothing a user doesn't already know, so it gets none.
fn prompt_input_hint(prompt: &Value) -> Option<String> {
    let names: Vec<String> = prompt
        .get("arguments")?
        .as_array()?
        .iter()
        .filter_map(|arg| {
            let name = arg.get("name")?.as_str()?.trim();
            if name.is_empty() {
                return None;
            }
            let required = arg.get("required").and_then(Value::as_bool) == Some(true);
            Some(if required { format!("<{name}>") } else { format!("[{name}]") })
        })
        .collect();
    match names.as_slice() {
        [] => None,
        [only] if only == "[args]" => None,
        _ => Some(names.join(" ")),
    }
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

/// What the Kiro dialect remembers across a connection's frames.
#[derive(Debug, Default)]
struct KiroMemory {
    /// tool_call_id → which tool the call is. Only the opening frame names
    /// it, and every later frame re-sends the raw arguments, which must be
    /// rewritten the same way. Dropped at a final status and cleared at turn
    /// start.
    calls: HashMap<String, LiveCall>,
    /// The frame `tool_frame` just read and the tool it read it as, for
    /// `tool_output` on the same frame (its call may already have
    /// been dropped from `calls` at its final status).
    frame: Option<(String, Option<CanonicalTool>)>,
}

/// What [`KiroMemory`] remembers about one live Kiro tool call.
#[derive(Debug, Default)]
struct LiveCall {
    /// `_meta.kiro.toolName` from the opening frame.
    name: Option<String>,
    /// Set by `_meta.kiro.mcpServerName`: an MCP tool is never one of Kiro's
    /// own, whatever it is called.
    mcp: bool,
    /// The last frame's canonical form, for a frame that carries no input.
    tool: Option<CanonicalTool>,
}

impl KiroMemory {
    /// The canonical form of a live Kiro tool call (see
    /// [`crate::parsers::kiro::canonical_tool`]), shared by every frame of it.
    ///
    /// The name is remembered by id, and each frame that carries input is
    /// rewritten from it. A frame without input gets the last canonical form
    /// back (its output may still need it). `None` for MCP tools and for tools
    /// with no canonical form.
    fn note_frame(
        &mut self,
        tool_call_id: &str,
        meta: Option<&Map<String, Value>>,
        raw_input: Option<&Value>,
    ) -> Option<CanonicalTool> {
        let call = self.calls.entry(tool_call_id.to_string()).or_default();
        if let Some(kiro) = meta.and_then(|m| m.get(KIRO_META_KEY)) {
            if let Some(name) = kiro.get("toolName").and_then(Value::as_str) {
                call.name = Some(name.to_string());
            }
            call.mcp |= kiro.get("mcpServerName").is_some();
        }
        if call.mcp {
            return None;
        }
        if let Some(input) = raw_input.filter(|input| !input.is_null()) {
            let name = call
                .name
                .as_deref()
                .or_else(|| crate::parsers::kiro::tool_name_from_input(input));
            call.tool = name.and_then(|name| crate::parsers::kiro::canonical_tool(name, input));
        }
        call.tool.clone()
    }

    /// The tool the frame being emitted was read as.
    fn tool_for(&mut self, tool_call_id: &str) -> Option<CanonicalTool> {
        match self.frame.take() {
            Some((id, tool)) if id == tool_call_id => tool,
            _ => self.calls.get(tool_call_id).and_then(|call| call.tool.clone()),
        }
    }
}

/// The opening frame's `_meta.kiro` with `canonicalToolName` added: the name
/// the frontend classifies the call by (`extractKiroToolName`), ahead of its
/// input-shape rules — which cannot tell `glob`'s `{pattern}` from `grep`'s, or
/// a directory listing's `{path}` from a file read. An MCP call gets the
/// `mcp__<server>__<tool>` form the frontend already resolves (codeg-mcp's
/// companions included), since its title — `Running: @<server>/<tool>` — names
/// no tool any rule can recover. `None` leaves `_meta` as it is.
fn stamped_kiro_meta(
    tool: Option<&CanonicalTool>,
    meta: Option<&Map<String, Value>>,
) -> Option<Value> {
    let kiro = meta.and_then(|m| m.get(KIRO_META_KEY));
    let mcp_name = || {
        let kiro = kiro?;
        let server = kiro.get("mcpServerName")?.as_str()?;
        let tool = kiro.get("toolName")?.as_str()?;
        Some(format!("mcp__{server}__{tool}"))
    };
    let name = tool.map(|t| t.name.to_string()).or_else(mcp_name)?;
    let mut kiro = kiro.cloned().unwrap_or_else(|| Value::Object(Map::new()));
    kiro.as_object_mut()?
        .insert("canonicalToolName".to_string(), name.into());
    Some(kiro)
}

/// The live `raw_output` string for a Kiro tool call.
///
/// Kiro wraps every result as `{"items":[{"Text":…} | {"Json":…}]}`, which no
/// card reads — a finished `read` showed that envelope as its body. Unwrap it
/// into the same text the history parser gives the result, and number a read
/// that started past line 1. An empty result emits nothing, so a shell's
/// streamed `content` is not replaced by a blank; anything else stringifies as
/// before.
fn live_tool_output(raw_output: &Option<Value>, tool: Option<&CanonicalTool>) -> Option<String> {
    let raw = raw_output.as_ref()?;
    match crate::parsers::kiro::live_tool_output_text(raw) {
        Some(text) if text.trim().is_empty() => None,
        Some(text) => Some(crate::parsers::kiro::structure_tool_output(tool, text)),
        None => crate::acp::connection::json_value_to_text(raw_output).map(|text| {
            // Numbered lines (`   115→content`) become `{"start_line", "content"}`,
            // as on the history path.
            crate::parsers::strip_numbered_lines(&text).unwrap_or(text)
        }),
    }
}

/// A permission request's `rawInput` in its canonical form, when its arguments
/// tell the tool.
fn rewrite_permission_tool_call(tool_call: &mut Value) {
    if let Some(raw_input) = tool_call.get_mut("rawInput") {
        let canonical = crate::parsers::kiro::tool_name_from_input(raw_input)
            .and_then(|name| crate::parsers::kiro::canonical_tool(name, raw_input));
        if let Some(tool) = canonical {
            *raw_input = tool.input;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::dialect::selectors::testing::FakeHost;
    use crate::acp::dialect::{dialect_for, LaunchChannel};
    use crate::acp::session_state::SessionState;
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::Arc;
    use tokio::sync::RwLock;

    fn shared_state() -> SharedState {
        Arc::new(RwLock::new(SessionState::new(
            "conn-kiro".to_string(),
            AgentType::Kiro,
            None,
            "main".to_string(),
            None,
        )))
    }

    // -- launch ------------------------------------------------------------

    /// `args` after the Kiro dialect saw a launch on `channel` with `knobs`.
    fn launched(channel: LaunchChannel, recipe: &[&str], knobs: &[(&str, &str)]) -> Vec<String> {
        let knob_env: BTreeMap<String, String> = knobs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        let launch = Launch {
            agent: AgentType::Kiro,
            family: AgentType::Kiro,
            channel,
            knob_env: &knob_env,
            runtime_env: &knob_env,
            cwd: Path::new("/work/project"),
        };
        let mut args: Vec<String> = recipe.iter().map(|a| (*a).to_string()).collect();
        assert!(dialect_for(AgentType::Kiro).launch_args(&launch, &mut args));
        args
    }

    #[test]
    fn the_permission_knob_trusts_all_tools_on_every_channel() {
        for channel in [
            LaunchChannel::Npx,
            LaunchChannel::Binary,
            LaunchChannel::Uvx,
            LaunchChannel::System,
        ] {
            assert_eq!(
                launched(channel, &["acp"], &[("KIRO_TRUST_ALL_TOOLS", "1")]),
                ["acp", "--trust-all-tools"],
                "{channel:?}"
            );
            assert_eq!(
                launched(channel, &["acp"], &[("KIRO_TRUST_ALL_TOOLS", " true ")]),
                ["acp", "--trust-all-tools"],
                "{channel:?}"
            );
        }
    }

    #[test]
    fn an_unset_or_off_knob_leaves_kiro_asking() {
        for knobs in [
            &[][..],
            &[("KIRO_TRUST_ALL_TOOLS", "0")][..],
            &[("KIRO_TRUST_ALL_TOOLS", "")][..],
            &[("KIRO_TRUST_ALL_TOOLS", "yes please")][..],
        ] {
            assert_eq!(launched(LaunchChannel::System, &["acp"], knobs), ["acp"], "{knobs:?}");
        }
    }

    /// A recipe that already passes the flag, in either spelling, keeps its own.
    #[test]
    fn a_recipe_that_trusts_all_tools_is_not_given_a_second_flag() {
        let on = [("KIRO_TRUST_ALL_TOOLS", "1")];
        assert_eq!(
            launched(LaunchChannel::Npx, &["acp", "--trust-all-tools"], &on),
            ["acp", "--trust-all-tools"]
        );
        assert_eq!(
            launched(LaunchChannel::Binary, &["acp", "--trust-all-tools=true"], &on),
            ["acp", "--trust-all-tools=true"]
        );
        // A longer flag that merely starts the same is not it.
        assert_eq!(
            launched(LaunchChannel::Uvx, &["acp", "--trust-all-tools-x"], &on),
            ["acp", "--trust-all-tools-x", "--trust-all-tools"]
        );
    }

    // -- flags -------------------------------------------------------------

    #[test]
    fn kiro_reads_its_own_mcp_file_and_captures_load_models() {
        let kiro = dialect_for(AgentType::Kiro);
        for agent in [AgentType::Kiro, AgentType::Custom("my-kiro")] {
            assert!(kiro.handshake_flag(HandshakeFlag::ReadsOwnMcpConfig, agent, None));
            // Kiro takes wire MCP servers (it just does not need codeg's copy).
            assert!(!kiro.handshake_flag(HandshakeFlag::NoWireMcp, agent, None));
        }
        assert!(kiro.selector_flag(SelectorFlag::CapturesLoadModels));
        for flag in [
            SelectorFlag::ReadsSessionMeta,
            SelectorFlag::AnnouncesGatedMode,
            SelectorFlag::NoModeReplayAfterGate,
            SelectorFlag::ModeAlsoViaSetMode,
            SelectorFlag::ModelListOffersValues,
        ] {
            assert!(!kiro.selector_flag(flag), "{flag:?}");
        }
        assert_eq!(kiro.mode_option_id(), Some("mode"));
    }

    // -- commands ----------------------------------------------------------

    fn commands_of(params: Value) -> Vec<AvailableCommandInfo> {
        serde_json::from_value::<CommandsAvailable>(params)
            .map(|list| available_commands(&list))
            .expect("parses")
    }

    #[test]
    fn kiro_commands_map_to_the_slash_menu() {
        let commands = commands_of(serde_json::json!({
            "sessionId": "s1",
            "commands": [
                {"name": "/compact", "description": "Compact conversation history"},
                {"name": "/context", "description": "Manage context files",
                 "meta": {"inputType": "panel", "hint": "add <path>, remove <path>, clear"}},
                {"name": "/model", "description": "Select a model", "meta": {"hint": ""}},
                {"name": "/code", "description": "Code intelligence",
                 "meta": {"inputType": "panel", "subcommands": ["status", "init"]}},
                {"name": "/chat", "description": "Load a session", "meta": {"local": true}},
                {"name": "/paste", "description": "Paste image from clipboard"},
                {"name": "/rewind", "description": "Rewind (forks into a new session)"},
                {"name": "/compact", "description": "duplicate"},
                {"description": "nameless"}
            ]
        }));
        let names: Vec<_> = commands.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["compact", "context", "model", "code"]);
        assert_eq!(commands[0].description, "Compact conversation history");
        assert_eq!(
            commands[1].input_hint.as_deref(),
            Some("add <path>, remove <path>, clear")
        );
        assert_eq!(commands[2].input_hint, None, "an empty hint is no hint");
        assert_eq!(commands[3].input_hint.as_deref(), Some("status | init"));
    }

    /// `prompts` as kiro-cli 2.24.1 sends it: an MCP prompt, a `.kiro/prompts`
    /// file and a skill, each answered by Kiro when sent as `/name args`.
    #[test]
    fn kiro_skills_and_prompts_join_the_slash_menu() {
        let commands = commands_of(serde_json::json!({
            "sessionId": "s1",
            "commands": [{"name": "/compact", "description": "Compact conversation history"}],
            "prompts": [
                {"name": "mcp_probe", "description": "MCP probe prompt",
                 "arguments": [{"name": "topic", "description": null, "required": false}],
                 "serverName": "stub"},
                {"name": "probe-prompt", "description": null,
                 "arguments": [{"name": "args", "description": "All arguments", "required": false}],
                 "serverName": "local"},
                {"name": "verify-wechat-links", "description": "帮我上班作业手册",
                 "arguments": [{"name": "args", "description": "All arguments", "required": false}],
                 "serverName": "skill:config"},
                {"name": "release", "description": "Cut a release",
                 "arguments": [{"name": "version", "required": true}, {"name": "notes"}],
                 "serverName": "deploy"},
                {"name": "compact", "description": "shadowed by the built-in", "serverName": "local"},
                {"name": "verify-wechat-links", "description": "duplicate", "serverName": "skill:config"},
                {"description": "nameless", "serverName": "local"}
            ]
        }));
        let rows: Vec<_> = commands
            .iter()
            .map(|c| (c.name.as_str(), c.description.as_str(), c.input_hint.as_deref()))
            .collect();
        assert_eq!(
            rows,
            [
                ("compact", "Compact conversation history", None),
                ("mcp_probe", "MCP probe prompt", Some("[topic]")),
                ("probe-prompt", "Prompt", None),
                ("verify-wechat-links", "帮我上班作业手册", None),
                ("release", "Cut a release", Some("<version> [notes]")),
            ]
        );
    }

    /// A prompt that shares its name with a built-in Kiro keeps out of the
    /// menu (the TUI-only and client-local ones included), so picking it can
    /// never run the command instead.
    #[test]
    fn a_prompt_named_like_a_hidden_builtin_stays_out_of_the_slash_menu() {
        let names: Vec<_> = commands_of(serde_json::json!({
            "sessionId": "s1",
            "commands": [
                {"name": "/compact", "description": "Compact conversation history"},
                {"name": "/quit", "description": "Quit the application"},
                {"name": "/clear", "description": "Clear the screen", "meta": {"local": true}}
            ],
            "prompts": [
                {"name": "quit", "description": "A file prompt", "serverName": "local"},
                {"name": "/clear", "description": "A skill", "serverName": "skill:config"},
                {"name": "review", "description": "Review the diff", "serverName": "local"}
            ]
        }))
        .into_iter()
        .map(|c| c.name)
        .collect();
        assert_eq!(names, ["compact", "review"]);
    }

    /// The composer sends a `$`-named command as `$name` (codex-acp's skill
    /// token), which Kiro reads as plain text, so the entry could never run.
    #[test]
    fn a_dollar_named_prompt_stays_out_of_the_slash_menu() {
        let names: Vec<_> = commands_of(serde_json::json!({
            "sessionId": "s1",
            "commands": [
                {"name": "/compact", "description": "Compact conversation history"}
            ],
            "prompts": [
                {"name": "$report", "description": "Weekly report", "serverName": "reports"},
                {"name": "review", "description": "Review the diff", "serverName": "local"}
            ]
        }))
        .into_iter()
        .map(|c| c.name)
        .collect();
        assert_eq!(names, ["compact", "review"]);
    }

    /// The command list is taken on the connection-level chain as the
    /// composer's command list; every other frame goes on.
    #[tokio::test]
    async fn the_command_list_is_taken_as_available_commands() {
        let kiro = dialect_for(AgentType::Kiro);
        let host = FakeHost::new(AgentType::Kiro);
        let params = serde_json::json!({
            "sessionId": "s1",
            "commands": [{"name": "/compact", "description": "Compact conversation history"}]
        });
        let frame = RawFrame {
            method: "_kiro.dev/commands/available",
            params: &params,
        };
        let taken = kiro.connection_frame(frame, &host).expect("Kiro's").await;
        match taken {
            ConnectionFrame::Taken(events) => match events.as_slice() {
                [AcpEvent::AvailableCommands { commands }] => {
                    assert_eq!(commands.len(), 1);
                    assert_eq!(commands[0].name, "compact");
                }
                other => panic!("unexpected events {other:?}"),
            },
            other => panic!("unexpected {other:?}"),
        }
        // A payload that does not decode is taken with nothing shown, so the
        // menu on screen stays as it was.
        for broken in [
            serde_json::json!({"sessionId": "s1", "commands": "nope"}),
            serde_json::json!({"sessionId": 7, "commands": []}),
            serde_json::json!({"sessionId": "s1", "prompts": {"name": "x"}}),
            serde_json::json!(["not", "an", "object"]),
        ] {
            let frame = RawFrame {
                method: "_kiro.dev/commands/available",
                params: &broken,
            };
            match kiro.connection_frame(frame, &host).expect("Kiro's").await {
                ConnectionFrame::Taken(events) => {
                    assert!(events.is_empty(), "{broken}")
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        // A missing `sessionId` (or a null one) is no error, as before.
        let bare = serde_json::json!({"commands": [{"name": "/compact"}]});
        assert!(matches!(
            commands_available_events(&bare).as_slice(),
            [AcpEvent::AvailableCommands { commands }] if commands.len() == 1
        ));
        assert!(host.take_events().is_empty(), "the caller emits the list");
        let update = serde_json::json!({"sessionId": "s1"});
        let frame = RawFrame {
            method: "session/update",
            params: &update,
        };
        assert!(kiro.connection_frame(frame, &host).is_none());
    }

    async fn take(host: &FakeHost, method: &str, params: Value) {
        let frame = RawFrame {
            method,
            params: &params,
        };
        let taken = dialect_for(AgentType::Kiro)
            .connection_frame(frame, host)
            .expect("Kiro's")
            .await;
        assert!(
            matches!(&taken, ConnectionFrame::Taken(events) if events.is_empty()),
            "{method}: {taken:?}"
        );
    }

    /// The first metadata races the `session/new` reply: stored while there is
    /// no selector to move, folded into the ones on screen afterwards. One
    /// that says nothing new, or cannot be read, changes nothing.
    #[tokio::test]
    async fn a_metadata_is_stored_and_moves_the_reasoning_selectors() {
        let host = FakeHost::new(AgentType::Kiro);
        let reasoning = |effort: &str| {
            serde_json::json!({
                "sessionId": "s1",
                "contextUsagePercentage": 3.5,
                "reasoning": {
                    "support": "alwaysOn", "effort": effort, "effortLevels": ["low", "high"]
                }
            })
        };
        take(&host, METADATA_METHOD, reasoning("low")).await;
        assert!(host.take_events().is_empty(), "no selectors yet");
        let stored = host.state().read().await.kiro_reasoning.clone();
        assert_eq!(stored.and_then(|r| r.current).as_deref(), Some("low"));

        let models = serde_json::json!({"availableModels": [{"modelId": "auto"}]});
        host.state().write().await.config_options =
            selectors::synthesize_kiro_model_option(Some(&models)).map(|model| vec![model]);
        take(&host, METADATA_METHOD, reasoning("high")).await;
        let events = host.take_events();
        let [AcpEvent::SessionConfigOptions { config_options }] = events.as_slice() else {
            panic!("one list expected: {events:?}");
        };
        let current = crate::acp::connection::current_config_option_values(config_options);
        assert_eq!(
            current.get("reasoning_effort").map(String::as_str),
            Some("high")
        );

        take(&host, METADATA_METHOD, reasoning("high")).await;
        take(&host, METADATA_METHOD, serde_json::json!({"sessionId": "s1"})).await;
        let broken = serde_json::json!({"sessionId": 7, "reasoning": {"effort": "low"}});
        take(&host, METADATA_METHOD, broken).await;
        assert!(host.take_events().is_empty());
    }

    /// `/plan` and its like switch the agent config from inside a prompt: the
    /// selector on screen and the session's mode both follow.
    #[tokio::test]
    async fn an_agent_switch_names_the_new_mode() {
        let host = FakeHost::new(AgentType::Kiro);
        let modes = serde_json::from_value(serde_json::json!({
            "currentModeId": "kiro_default",
            "availableModes": [
                {"id": "kiro_default", "name": "kiro_default"},
                {"id": "kiro_planner", "name": "kiro_planner"}
            ]
        }))
        .expect("modes");
        host.state().write().await.config_options =
            selectors::kiro_mode_option(&modes).map(|mode| vec![mode]);
        let switched = |name: &str| {
            serde_json::json!({
                "sessionId": "s1",
                "agentName": name,
                "previousAgentName": "kiro_default",
                "welcomeMessage": "hi"
            })
        };
        take(&host, AGENT_SWITCHED_METHOD, switched("kiro_planner")).await;
        let events = host.take_events();
        let [AcpEvent::SessionConfigOptions { config_options }, AcpEvent::ModeChanged { mode_id }] =
            events.as_slice()
        else {
            panic!("the selector, then the mode: {events:?}");
        };
        let current = crate::acp::connection::current_config_option_values(config_options);
        assert_eq!(current.get("mode").map(String::as_str), Some("kiro_planner"));
        assert_eq!(mode_id, "kiro_planner");

        take(&host, AGENT_SWITCHED_METHOD, switched("  ")).await;
        take(&host, AGENT_SWITCHED_METHOD, serde_json::json!({"agentName": 7})).await;
        assert!(host.take_events().is_empty());
    }

    // -- tools -------------------------------------------------------------

    #[test]
    fn an_mcp_tool_named_like_a_builtin_is_not_rewritten() {
        let mut memory = KiroMemory::default();
        let meta = serde_json::json!({"kiro": {"toolName": "read", "mcpServerName": "fs"}});
        let tool = memory.note_frame(
            "x",
            meta.as_object(),
            Some(&serde_json::json!({"operations": [{"mode": "Line", "path": "/a"}]})),
        );
        assert_eq!(tool, None);
    }

    /// Run one frame through `tool_frame` and then `tool_output`, as the
    /// connection does, and return the edit and the output text.
    async fn through_the_dialect(
        memory: &mut DialectState,
        opening: bool,
        status: Option<&str>,
        mut raw_input: Option<Value>,
        mut raw_output: Option<Value>,
        mut meta: Option<Map<String, Value>>,
    ) -> (ToolEdit, Option<String>) {
        let kiro = dialect_for(AgentType::Kiro);
        let state = shared_state();
        let edit = kiro
            .tool_frame(
                ToolFrame {
                    agent: AgentType::Kiro,
                    tool_call_id: "t1",
                    opening,
                    name: None,
                    title: None,
                    kind: None,
                    status,
                    content: None,
                    locations: None,
                    raw_input: &mut raw_input,
                    raw_output: &mut raw_output,
                    meta: &mut meta,
                },
                &state,
                memory,
            )
            .expect("Kiro reads every tool frame")
            .await;
        let output = kiro
            .tool_output("t1", None, &raw_output, memory)
            .expect("Kiro's output");
        (edit, output)
    }

    #[tokio::test]
    async fn a_str_replace_is_an_edit_on_every_frame_that_resends_it() {
        let raw_input = serde_json::json!({
            "__tool_use_purpose": "Fix it",
            "command": "strReplace",
            "path": "/w/a.txt",
            "oldStr": "line two",
            "newStr": "line 2"
        });
        let canonical = serde_json::json!({
            "file_path": "/w/a.txt",
            "old_string": "line two",
            "new_string": "line 2",
            "description": "Fix it"
        });
        let mut memory = DialectState::default();
        let meta = serde_json::json!({"kiro": {"toolName": "write"}});
        let (edit, output) = through_the_dialect(
            &mut memory,
            true,
            Some("pending"),
            Some(raw_input.clone()),
            None,
            meta.as_object().cloned(),
        )
        .await;
        assert_eq!(
            edit.input_text
                .as_deref()
                .map(|text| serde_json::from_str::<Value>(text).unwrap()),
            Some(canonical.clone())
        );
        assert!(edit.omit_diffs, "the Diff is the same edit again");
        assert_eq!(
            edit.meta.get("kiro"),
            Some(&serde_json::json!({"toolName": "write", "canonicalToolName": "edit"}))
        );
        assert_eq!(output, None);

        // A streamed chunk without input keeps the reducer's prior input.
        let (edit, _) =
            through_the_dialect(&mut memory, false, None, None, None, None).await;
        assert_eq!(edit.input_text, None);
        assert!(edit.omit_diffs);
        assert!(edit.meta.is_empty(), "only the opening frame is stamped");

        // The completion re-sends the raw input and carries the result.
        let (edit, output) = through_the_dialect(
            &mut memory,
            false,
            Some("completed"),
            Some(raw_input),
            Some(serde_json::json!({"items": [{"Text": "Successfully replaced 1 occurrence(s) in /w/a.txt."}]})),
            None,
        )
        .await;
        assert_eq!(
            edit.input_text
                .as_deref()
                .map(|text| serde_json::from_str::<Value>(text).unwrap()),
            Some(canonical)
        );
        assert_eq!(
            output.as_deref(),
            Some("Successfully replaced 1 occurrence(s) in /w/a.txt.")
        );
        // Settled: forgotten.
        assert!(memory.get::<KiroMemory>().unwrap().calls.is_empty());
    }

    #[tokio::test]
    async fn an_mcp_call_is_named_for_the_frontend_and_left_as_sent() {
        let mut memory = DialectState::default();
        let meta = serde_json::json!({"kiro": {"toolName": "get_session_info", "mcpServerName": "codeg-mcp"}});
        let (edit, _) = through_the_dialect(
            &mut memory,
            true,
            Some("pending"),
            Some(serde_json::json!({"__tool_use_purpose": "Look up", "session_id": 7})),
            None,
            meta.as_object().cloned(),
        )
        .await;
        assert_eq!(edit.input_text, None);
        assert!(!edit.omit_diffs);
        assert_eq!(
            edit.meta
                .get("kiro")
                .and_then(|kiro| kiro.get("canonicalToolName")),
            Some(&serde_json::json!("mcp__codeg-mcp__get_session_info"))
        );
        // The MCP text result, not its `{content:[…]}` envelope.
        let (_, output) = through_the_dialect(
            &mut memory,
            false,
            Some("completed"),
            None,
            Some(serde_json::json!({"items": [{"Json": {"content": [{"type": "text", "text": "{\"found\":false}"}]}}]})),
            None,
        )
        .await;
        assert_eq!(output.as_deref(), Some(r#"{"found":false}"#));
    }

    #[test]
    fn a_result_kiro_does_not_wrap_stringifies_as_before() {
        assert_eq!(live_tool_output(&None, None), None);
        assert_eq!(
            live_tool_output(&Some(serde_json::json!("plain")), None).as_deref(),
            Some("plain")
        );
        assert_eq!(
            live_tool_output(&Some(serde_json::json!({"items": [{"Text": "  "}]})), None),
            None,
            "an empty result emits nothing"
        );
    }

    #[test]
    fn a_new_turn_forgets_the_calls_the_last_one_left_open() {
        let kiro = dialect_for(AgentType::Kiro);
        let mut memory = DialectState::default();
        memory.get_or_default::<KiroMemory>().note_frame(
            "t1",
            serde_json::json!({"kiro": {"toolName": "shell"}}).as_object(),
            Some(&serde_json::json!({"command": "ls"})),
        );
        assert_eq!(memory.get::<KiroMemory>().unwrap().calls.len(), 1);
        kiro.turn_started(&mut memory);
        let memory = memory.get::<KiroMemory>().unwrap();
        assert!(memory.calls.is_empty() && memory.frame.is_none());
    }

    // -- permissions -------------------------------------------------------

    /// The rewrite is the Kiro dialect's alone: another agent's permission
    /// call that happens to look like a Kiro `write` (Cursor's, a native
    /// kind's, an agent codeg cannot identify) is shown as it was sent.
    #[tokio::test]
    async fn only_kiro_calls_are_rewritten() {
        let state = shared_state();
        let sent = serde_json::json!({
            "toolCallId": "p1",
            "rawInput": {"command": "create", "path": "/a", "content": "x"}
        });
        for agent in [
            AgentType::Cursor,
            AgentType::Codex,
            AgentType::Custom("no-such-agent"),
        ] {
            let mut tool_call = sent.clone();
            if let Some(rewrite) =
                dialect_for(agent).permission_tool_call(&state, &mut tool_call)
            {
                rewrite.await;
            }
            assert_eq!(tool_call, sent, "{agent:?}");
        }
        // The same call from Kiro is the edit it is.
        let mut tool_call = sent.clone();
        dialect_for(AgentType::Kiro)
            .permission_tool_call(&state, &mut tool_call)
            .expect("Kiro's")
            .await;
        assert_ne!(tool_call, sent);
    }

    #[tokio::test]
    async fn a_permission_write_shows_as_the_edit_it_is() {
        let kiro = dialect_for(AgentType::Kiro);
        let state = shared_state();
        let mut tool_call = serde_json::json!({
            "toolCallId": "p1",
            "rawInput": {"command": "strReplace", "path": "/w/a.txt", "oldStr": "a", "newStr": "b"}
        });
        kiro.permission_tool_call(&state, &mut tool_call)
            .expect("Kiro rewrites its permission calls")
            .await;
        assert_eq!(
            tool_call.pointer("/rawInput/file_path"),
            Some(&serde_json::json!("/w/a.txt"))
        );
        assert_eq!(tool_call["toolCallId"], "p1");
        // Arguments that are not all a built-in's own are left as sent.
        let mut mcp = serde_json::json!({"rawInput": {"path": "/a", "server_only": true}});
        let before = mcp.clone();
        kiro.permission_tool_call(&state, &mut mcp).expect("Kiro's").await;
        assert_eq!(mcp, before);
    }
}
