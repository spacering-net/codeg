//! ACP dialect for Kimi Code (`kimi acp`).
//!
//! What it changes from plain ACP:
//!
//! * **Notices.** `session.notices` is advertised, and the one notice Kimi
//!   sends with it, a model request it is about to retry, becomes the retry
//!   banner ([`retry_event`]). Every other notice keeps its toast, links and
//!   all.
//! * **MCP.** Kimi reads the servers in its own `~/.kimi-code/mcp.json`, which
//!   codeg's MCP settings UI manages, so codeg forwards none of the file's.
//! * **Tool titles.** A title-only update is a progress status standing in for
//!   the call's title (the URL to open for an MCP server's sign-in among
//!   them); it shows as sent, and the frame that settles the call brings the
//!   call's own title back ([`KimiToolTitles`]). An answered plan review Kimi
//!   misreports `failed` settles `completed`
//!   ([`plan_review_misreported_failure`]).
//! * **Turns of its own.** Kimi runs turns nobody prompted and streams them
//!   outside any `session/prompt` ([`TurnFrame::IdleOutput`], ended by
//!   [`TurnFrame::TurnEnd`]). A prompt sent meanwhile waits behind it from
//!   2.12.0; before, Kimi refuses it ([`is_turn_busy`]) and it is sent again
//!   once that turn ends. A turn told to stop keeps streaming its tail. From
//!   2.12.0 `session/cancel` stops one of these too; before, Kimi ran it to its
//!   end.
//! * **Cut-off replies.** Through 2.11.1, a turn whose reply the output token
//!   limit cut off is answered with a bare `end_turn`; the reason is read off
//!   Kimi's session log ([`cut_off_stop`]).
//! * **Questions.** `AskUserQuestion` comes as a form, all of its questions at
//!   once ([`ElicitationPeer::KimiCode`]), and its call shows the answers.
//! * **A session keeps to its folder.** From 2.12.0 Kimi opens a session only
//!   in the folder it was made in ([`belongs_to_another_folder`]).
//! * **Taking messages back.** Kimi has no request to rewind: its `/undo` does
//!   it (2.12.0), sent as a prompt with the number of messages, which its
//!   session log tells ([`take_back`]). The session rewinds once the command
//!   is on Kimi's list.
//! * **A model provider of codeg's** is one model Kimi takes from its
//!   environment ([`run_on_provider`]), beside those of the user's own
//!   `config.toml`. A session goes on with the model it was last set to, so the
//!   one of the environment is set at every open, and is the only one shown.

use std::collections::{BTreeMap, HashMap};

use agent_client_protocol::schema::v1::{
    ContentBlock, ErrorCode, SessionConfigOption, ToolCallContent,
};
use serde_json::Value;

use super::selectors::{model_selector, MODEL_OPTION_ID};
use super::{
    AcpDialect, BoxFuture, ClientCapabilityExtras, ConnectionFrame, DialectHost, DialectState,
    HandshakeFlag, InitInfo, OpenFailure, RawFrame, SessionEvents, SetterOutcome, SharedState,
    Spawn, ToolEdit, ToolFrame, TurnFlag, TurnFrame,
};
use crate::acp::connection::agent_error_text;
use crate::acp::model_capacity;
use crate::acp::provider_binding::{models_and_first, LaunchProvider, ResolvedBinding};
use crate::acp::question::ElicitationPeer;
use crate::acp::rewind::{RewindOutcome, REASON_UNAVAILABLE};
use crate::acp::session_state::SessionState;
use crate::acp::types::{
    AcpEvent, SessionConfigKindInfo, SessionConfigOptionInfo, SessionNotice,
};
use crate::models::agent::AgentType;
use crate::models::model_provider::{host_of, ProviderProtocol};

pub struct KimiCode;

/// What Kimi calls the model of its `KIMI_MODEL_*` variables, whichever it is
/// (`agent-core-v2/src/features/providerCatalog/config/envOverlay.ts`, 2.11.0).
const ENV_MODEL: &str = "__kimi_env_model__";

/// Have a launch run on a model provider of codeg's: the model of its
/// `KIMI_MODEL_*` variables, one for each source. Kimi writes none of them
/// down.
pub(crate) fn run_on_provider(
    env: &mut BTreeMap<String, String>,
    binding: &ResolvedBinding,
    default_model: Option<&str>,
) {
    let base_url = binding.base_url.trim_end_matches('/');
    for (name, value) in [
        ("KIMI_MODEL_PROVIDER_TYPE", provider_type(binding)),
        ("KIMI_MODEL_BASE_URL", base_url),
        ("KIMI_MODEL_API_KEY", binding.api_key.as_str()),
    ] {
        env.insert(name.to_string(), value.to_string());
    }
    let Some((_, model)) = models_and_first(binding, default_model) else {
        return;
    };
    let shown = model.name.as_deref().unwrap_or(&model.id);
    env.insert("KIMI_MODEL_DISPLAY_NAME".to_string(), shown.to_string());
    let window = model
        .context_window
        .or_else(|| model_capacity::context_window(&model.id));
    if let Some(window) = window {
        // What the source's own environment says of its model stands.
        env.entry("KIMI_MODEL_MAX_CONTEXT_SIZE".to_string())
            .or_insert_with(|| window.to_string());
    }
    env.insert("KIMI_MODEL_NAME".to_string(), model.id.clone());
    LaunchProvider {
        name: binding.name.clone(),
        model: model.id,
    }
    .tell(env);
}

/// Kimi's client for `binding`: its own at Moonshot's services, which take a
/// few things nobody else does.
fn provider_type(binding: &ResolvedBinding) -> &'static str {
    const MOONSHOT: [&str; 3] = ["moonshot.ai", "moonshot.cn", "kimi.com"];
    if binding.protocol == ProviderProtocol::AnthropicMessages {
        return "anthropic";
    }
    let host = host_of(&binding.base_url).unwrap_or_default();
    let own = MOONSHOT.iter().any(|domain| {
        host.strip_suffix(domain)
            .is_some_and(|sub| sub.is_empty() || sub.ends_with('.'))
    });
    if own {
        "kimi"
    } else {
        "openai"
    }
}

/// The model to set where a session goes on with one that isn't there any more
/// (it ran on a provider's, or the user took it out of `config.toml`): Kimi
/// opens it all the same and fails the next message. The first it offers;
/// `None` when it has its model, or offers the `saved` one.
///
/// From 2.12.0 Kimi lists the missing model too, first and marked
/// [`UNAVAILABLE_MODEL`] (`buildModelOption` in its `config-options.ts`), or an
/// empty value to say that no model is set.
fn stand_in(
    saved: &BTreeMap<String, String>,
    options: &[SessionConfigOptionInfo],
) -> Option<String> {
    let selector = model_selector(options)?;
    let mut offered = selector
        .options
        .iter()
        .filter(|option| !option.value.is_empty() && !option.name.ends_with(UNAVAILABLE_MODEL))
        .map(|option| &option.value);
    let offers = |model: &String| offered.clone().any(|value| value == model);
    if offers(&selector.current_value) || saved.get(MODEL_OPTION_ID).is_some_and(offers) {
        return None;
    }
    offered.next().cloned()
}

/// How Kimi 2.12.0 ends the name of a session's model that it no longer has.
const UNAVAILABLE_MODEL: &str = " (unavailable)";

impl AcpDialect for KimiCode {
    /// Where this launch keeps its sessions, for [`cut_off_stop`] and
    /// [`take_back`]: the built-in only, as codeg knows no custom agent's own
    /// store.
    fn seed_session_state(&self, spawn: &Spawn<'_>, state: &mut SessionState) -> bool {
        if spawn.agent.is_custom() {
            return false;
        }
        state.kimi_sessions_dir = Some(
            crate::parsers::kimi_code::resolve_kimi_code_home_dir_for_env(
                &crate::parsers::AgentEnv::from_overrides(spawn.runtime_env.clone()),
            )
            .join("sessions"),
        );
        state.launch_provider = LaunchProvider::of(spawn.runtime_env);
        true
    }

    fn client_capabilities(&self, extras: &mut ClientCapabilityExtras) {
        // Kimi reads `session.notices` alone of `clientCapabilities.session`
        // (2.9.0, `AcpSession`'s `notices` flag), and uses it for a model
        // request it is about to retry (from 2.11.0 also to say that its
        // experimental `auto_review` is unavailable). With it, each retry is a
        // `warning` notice, which `session_notice` turns into the retry
        // banner; without it, the same text is a reply chunk ("Model request
        // failed; retrying (attempt N) · in 1s · rate_limit · 429 · …"),
        // spliced into the live reply and absent from `wire.jsonl`, so gone
        // again on reopen (`retryingToSessionUpdate` in its
        // `acp-server/src/events-map.ts`). Kimi implements no compaction
        // capability.
        extras.session_notices = true;
        // Without it Kimi asks a question as a permission request: only the
        // first of a call through 2.11.1, one card after another from 2.12.0,
        // and never one that takes the user's own words.
        extras.elicitation_form = true;
    }

    fn elicitation_peer(&self) -> Option<ElicitationPeer> {
        Some(ElicitationPeer::KimiCode)
    }

    /// The `AskUserQuestion` call completes with `{"answers": {…}}`.
    fn answers_questions_in_stream(&self) -> bool {
        true
    }

    fn session_open_failure(&self, error: &agent_client_protocol::Error) -> Option<OpenFailure> {
        belongs_to_another_folder(error).then_some(OpenFailure::Classified("session_other_folder"))
    }

    fn handshake_flag(
        &self,
        flag: HandshakeFlag,
        _agent: AgentType,
        _init: Option<&InitInfo<'_>>,
    ) -> bool {
        // Kimi loads `~/.kimi-code/mcp.json` (`mcpServers`) at launch, which
        // codeg's MCP settings UI manages, so forwarding the same servers on
        // the wire would register them twice. A custom agent of the family
        // has no file codeg manages for it, so it was sent none either way.
        flag == HandshakeFlag::ReadsOwnMcpConfig
    }

    fn preferences(
        &self,
        state: &SessionState,
        saved: &BTreeMap<String, String>,
        options: &[SessionConfigOptionInfo],
    ) -> Option<BTreeMap<String, String>> {
        let model = match &state.launch_provider {
            Some(_) => ENV_MODEL.to_string(),
            None => stand_in(saved, options)?,
        };
        let mut preferences = saved.clone();
        preferences.insert(MODEL_OPTION_ID.to_string(), model);
        Some(preferences)
    }

    /// On any other model the next message would go to the user's own login.
    fn source_refusal(
        &self,
        state: &SessionState,
        opened: Result<&[SessionConfigOptionInfo], &agent_client_protocol::Error>,
    ) -> Option<String> {
        let provider = state.launch_provider.as_ref()?;
        let why = match opened {
            Ok(options) => match model_selector(options) {
                Some(selector) if selector.current_value == ENV_MODEL => return None,
                Some(selector) => format!("the conversation is on {}", selector.current_value),
                None => "it names no model".to_string(),
            },
            Err(error) if matches!(error.code, ErrorCode::AuthRequired) => agent_error_text(error),
            Err(_) => return None,
        };
        Some(provider.not_in_effect(state.agent_type, &why))
    }

    /// Kimi knows the provider's model by a name that is the same for every
    /// provider, and lists the user's own beside it: the menu has that one
    /// alone, by its real name.
    fn shape_config_options(
        &self,
        state: &mut SessionState,
        _visible: &[SessionConfigOption],
        mut options: Vec<SessionConfigOptionInfo>,
        _update: bool,
    ) -> Option<Vec<SessionConfigOptionInfo>> {
        let model = &state.launch_provider.as_ref()?.model;
        let real_name = |value: &mut String| {
            if *value == ENV_MODEL {
                value.clone_from(model);
            }
        };
        if let Some(chosen) = state.agent_chosen_config_values.get_mut(MODEL_OPTION_ID) {
            real_name(chosen);
        }
        let option = options.iter_mut().find(|option| option.id == MODEL_OPTION_ID);
        if let Some(SessionConfigKindInfo::Select(select)) = option.map(|option| &mut option.kind) {
            select.options.retain(|option| option.value == ENV_MODEL);
            select.groups.clear();
            for option in &mut select.options {
                real_name(&mut option.value);
            }
            real_name(&mut select.current_value);
        }
        Some(options)
    }

    /// The model a provider's session is set to is always the provider's, by
    /// the name Kimi has for it.
    fn set_config_option<'a>(
        &'a self,
        host: &'a dyn DialectHost,
        session_id: &'a str,
        config_id: &'a str,
        value_id: &'a str,
    ) -> Option<BoxFuture<'a, Result<SetterOutcome, agent_client_protocol::Error>>> {
        if config_id != MODEL_OPTION_ID {
            return None;
        }
        Some(Box::pin(async move {
            let provider = host.state().read().await.launch_provider.clone();
            let Some(provider) = provider else {
                return host
                    .set_standard_option(session_id, config_id, value_id)
                    .await;
            };
            let set = host
                .set_standard_option(session_id, config_id, ENV_MODEL)
                .await?;
            Ok(match set {
                SetterOutcome::Confirmed { current } if current == ENV_MODEL => {
                    SetterOutcome::Confirmed {
                        current: provider.model,
                    }
                }
                other => other,
            })
        }))
    }

    fn tool_frame<'a>(
        &'a self,
        frame: ToolFrame<'a>,
        _state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, ToolEdit>> {
        // The end of a call Kimi asked approval for on a sub-agent's behalf
        // (from 2.12.0). Kimi never opens such a call, and the sub-agent's
        // calls aren't shown one by one: there is no card for it.
        if !frame.opening && is_subagents_call(frame.tool_call_id) {
            return Some(Box::pin(std::future::ready(ToolEdit {
                drop: true,
                ..ToolEdit::default()
            })));
        }
        let titles = memory.get_or_default::<KimiToolTitles>();
        let edit = if frame.opening {
            if let (Some(title), Some(status)) = (frame.title, frame.status) {
                titles.open(frame.tool_call_id, title, status);
            }
            ToolEdit::default()
        } else {
            update_edit(titles, &frame)
        };
        Some(Box::pin(std::future::ready(edit)))
    }

    /// A rich output (an image `Read`, an MCP result) is a list of parts, shown
    /// as history shows it. Its images come in the frame's content.
    fn tool_output(
        &self,
        _tool_call_id: &str,
        _content: Option<&str>,
        raw_output: &Option<Value>,
        _memory: &mut DialectState,
    ) -> Option<Option<String>> {
        crate::parsers::kimi_code::tool_output_text(raw_output.as_ref()?).map(Some)
    }

    fn hides_command(&self, name: &str) -> bool {
        name == UNDO_COMMAND
    }

    fn rewinds_by_command(&self, name: &str, state: &SessionState) -> bool {
        name == UNDO_COMMAND && state.kimi_sessions_dir.is_some()
    }

    fn rewind<'a>(
        &'a self,
        host: &'a dyn DialectHost,
        session_id: &'a str,
        message_id: &'a str,
    ) -> Option<BoxFuture<'a, Result<RewindOutcome, agent_client_protocol::Error>>> {
        Some(Box::pin(take_back(host, session_id, message_id)))
    }

    /// What Kimi answers codeg's own `/undo` is no message of the conversation.
    fn connection_frame<'a>(
        &'a self,
        frame: RawFrame<'a>,
        events: &'a dyn SessionEvents,
    ) -> Option<BoxFuture<'a, ConnectionFrame>> {
        let text = command_answer(&frame)?;
        Some(Box::pin(async move {
            if let Some(answer) = events.state().write().await.kimi_undo_answer.as_mut() {
                answer.push_str(text);
                return ConnectionFrame::Taken(Vec::new());
            }
            ConnectionFrame::Rewritten {
                method: frame.method.to_string(),
                params: frame.params.clone(),
            }
        }))
    }

    fn session_notice(&self, notice: &SessionNotice) -> Option<AcpEvent> {
        retry_event(notice)
    }

    fn turn_frame(&self, frame: &RawFrame<'_>) -> Option<TurnFrame> {
        // Kimi 2.9.0 runs a turn of its own for a background task's
        // notification, a cron job (one missed while it was closed included)
        // or a system trigger, and streams it over ACP outside any
        // `session/prompt`. Nothing marks its start — the first frame is its
        // first output — and it ends with a `usage_update` (`onTurnEnded`), as
        // every turn does. Outside a prompt Kimi streams no other turn's
        // output (`dispatchTurnEvent` drops it), and it finishes a
        // `session/load` replay before answering the load.
        //
        // A `tool_call_update` starts none: between turns it is the late end
        // of an earlier turn's call (from 2.12.0, a background command that is
        // done, or a sub-agent's call Kimi asked approval for), which may have
        // no turn after it to end the one it would open.
        //
        // From 2.12.0 a `usage_update` also follows a compaction and a change
        // of model. One in the middle of a turn of Kimi's own ends what is on
        // screen, and the rest of that turn opens another.
        match frame.session_update_kind()? {
            "agent_message_chunk" | "agent_thought_chunk" | "tool_call" | "plan" => {
                Some(TurnFrame::IdleOutput)
            }
            "usage_update" => Some(TurnFrame::TurnEnd),
            _ => None,
        }
    }

    fn turn_started(&self, memory: &mut DialectState) {
        // A call the canceled turn never settled is not kept for good; a
        // report of it that still arrives after the next turn started keeps
        // the status it shows.
        memory.get_or_default::<KimiToolTitles>().clear();
    }

    fn unreported_stop<'a>(
        &'a self,
        state: &'a SharedState,
        session_id: &'a str,
        turn_started_at_ms: u64,
    ) -> Option<BoxFuture<'a, Option<&'static str>>> {
        Some(Box::pin(cut_off_stop(state, session_id, turn_started_at_ms)))
    }

    fn refuses_prompt_while_busy(&self, error: &agent_client_protocol::Error) -> bool {
        is_turn_busy(error)
    }

    fn turn_flag(&self, flag: TurnFlag) -> bool {
        // A prompt refused for a turn of Kimi's own goes again once that turn
        // ends; and Kimi does not stop a turn on `session/cancel` until it
        // gets there, so what it streams after a Stop is that turn's tail.
        matches!(flag, TurnFlag::ResendsWhenBusy | TurnFlag::StopLeavesTail)
    }

    /// To Kimi, a command in the background that a Stop ended has failed, and
    /// the notification of that starts a turn.
    fn stops_its_own_turns(&self, version: &str) -> bool {
        crate::acp::connection::version_at_least(version, "2.12.0")
    }
}

/// Whether a tool call id is a sub-agent's: `<agent>:<turn>:<call>`, where one
/// of the conversation's own is `<turn>:<call>` (`buildPermissionToolCallUpdate`
/// in Kimi's `approval.ts`, 2.12.0).
fn is_subagents_call(tool_call_id: &str) -> bool {
    tool_call_id
        .split_once(':')
        .is_some_and(|(owner, _)| !owner.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Whether Kimi refused to open a session because it was made in another
/// folder: -32602 with `data: {sessionId, cwd, sessionCwd}` (2.12.0,
/// `assertSessionDirectory`; before, the session opened and worked in its old
/// folder). It is still there, so a new one must not take its place.
fn belongs_to_another_folder(error: &agent_client_protocol::Error) -> bool {
    matches!(error.code, ErrorCode::InvalidParams)
        && error
            .data
            .as_ref()
            .is_some_and(|data| data.get("sessionCwd").is_some_and(Value::is_string))
}

/// Kimi's command that takes back the last messages and everything after them.
/// On its list since 2.12.0; before, `/undo` was an unknown command over ACP.
const UNDO_COMMAND: &str = "undo";

/// Cut the session back to just before the user's message `message_id` with
/// Kimi's `/undo`, which takes the number of messages to take back. It answers
/// with a message of its own kind ([`command_answer`]) and a plain `end_turn`,
/// whether it did it or not.
async fn take_back(
    host: &dyn DialectHost,
    session_id: &str,
    message_id: &str,
) -> Result<RewindOutcome, agent_client_protocol::Error> {
    let dir = host.state().read().await.kimi_sessions_dir.clone();
    let Some(dir) = dir else {
        return Ok(RewindOutcome::refused(REASON_UNAVAILABLE));
    };
    let (session, message) = (session_id.to_string(), message_id.to_string());
    let messages = tokio::task::spawn_blocking(move || {
        crate::parsers::kimi_code::messages_to_take_back(&dir, &session, &message)
    })
    .await
    .unwrap_or(Err(REASON_UNAVAILABLE));
    let messages = match messages {
        Ok(messages) => messages,
        Err(reason) => return Ok(RewindOutcome::refused(reason)),
    };
    host.state().write().await.kimi_undo_answer = Some(String::new());
    let command = serde_json::json!({
        "sessionId": session_id,
        "prompt": [{"type": "text", "text": format!("/{UNDO_COMMAND} {messages}")}],
    });
    let sent = host.request("session/prompt", command).await;
    let answer = host.state().write().await.kimi_undo_answer.take();
    match sent {
        Ok(_) => Ok(undo_outcome(&answer.unwrap_or_default())),
        Err(e) if is_turn_busy(&e) => Ok(RewindOutcome::refused("busy")),
        Err(e) => Err(e),
    }
}

/// What Kimi's answer to `/undo` says it did.
fn undo_outcome(answer: &str) -> RewindOutcome {
    if answer.starts_with("Took back") {
        return RewindOutcome::done();
    }
    tracing::info!(target: "codeg_lib::acp::dialect::kimi_code",
        "[ACP] Kimi took no message back: {answer}"
    );
    RewindOutcome::refused(if answer.contains("Cannot undo while") {
        "busy"
    } else {
        REASON_UNAVAILABLE
    })
}

/// The text of a frame that answers one of Kimi's own commands: the model's
/// messages have other ids.
fn command_answer<'a>(frame: &RawFrame<'a>) -> Option<&'a str> {
    if frame.session_update_kind()? != "agent_message_chunk" {
        return None;
    }
    let update = frame.params.get("update")?;
    let id = update.get("messageId").and_then(Value::as_str)?;
    if !id.starts_with("local_") {
        return None;
    }
    update.pointer("/content/text").and_then(Value::as_str)
}

/// How long [`cut_off_stop`] waits for Kimi Code to log the end of a turn it has
/// already answered, and how often it looks. Measured on 2.11.0: under 20 ms.
const TURN_LOG_WAIT: std::time::Duration = std::time::Duration::from_millis(300);
const TURN_LOG_POLL: std::time::Duration = std::time::Duration::from_millis(10);

/// `max_tokens` for a turn whose reply the output token limit cut off, else
/// `None`.
///
/// Kimi 2.11 answers such a prompt with a bare `end_turn`, so a reply that
/// stops mid-sentence read as a finished one, to the user and to a delegation
/// alike. Its session log has the reason
/// (`parsers::kimi_code::newest_turn_was_cut_off`). 2.12.0 answers `max_tokens`
/// itself.
async fn cut_off_stop(
    state: &SharedState,
    session_id: &str,
    turn_started_at_ms: u64,
) -> Option<&'static str> {
    let dir = state.read().await.kimi_sessions_dir.clone()?;
    let since = i64::try_from(turn_started_at_ms)
        .ok()
        .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)?;
    let session = session_id.to_string();
    let cut_off = tokio::task::spawn_blocking(move || {
        let deadline = std::time::Instant::now() + TURN_LOG_WAIT;
        loop {
            let answer = crate::parsers::kimi_code::newest_turn_was_cut_off(&dir, &session, since);
            if answer.is_some() || std::time::Instant::now() >= deadline {
                return answer;
            }
            std::thread::sleep(TURN_LOG_POLL);
        }
    })
    .await;
    matches!(cut_off, Ok(Some(true))).then_some("max_tokens")
}

/// Kimi Code's refusal of a prompt while another turn runs: -32600 with
/// `data.code: "turn.agent_busy"`. The prompt never reached the model. From
/// 2.9.0 through 2.11.1 the other turn can be one Kimi started itself (see
/// [`TurnFrame::IdleOutput`]), or one codeg stopped but Kimi has not wound
/// down yet; 2.12.0 queues the prompt behind either.
pub fn is_turn_busy(e: &agent_client_protocol::Error) -> bool {
    e.data
        .as_ref()
        .and_then(|data| data.get("code"))
        .and_then(Value::as_str)
        == Some("turn.agent_busy")
}

/// Kimi Code's retry notice as the shared retry banner
/// ([`AcpEvent::TurnRetrying`]), or `None` for any other notice.
///
/// Kimi (2.9.0) sends one `warning` notice per model request it is about to
/// retry (`retryingToSessionUpdate` in its `acp-server/src/events-map.ts`).
/// The others stay toasts: "Tool approval review unavailable" (2.11.0, with
/// the experimental `auto_review` on) and, from 2.12.0, "Configuration", "MCP
/// server not connected", "Model unavailable", "Model replaced", "Attachment
/// left out", "Managed policy", "<event> hook blocked" / "failed" and
/// "Earlier messages not shown". Retries as toasts would
/// stack one per attempt, since each title names its attempt; the banner is
/// where every other agent's retry goes, and it clears itself when the step
/// streams again.
/// The notice is built from structured fields, which are recovered here:
///
/// - title `Model request failed; retrying (attempt N)`, `N` being Kimi's
///   `nextAttempt`, which counts the first request as 1 — so the first retry
///   is attempt 2, and the banner, which numbers retries, gets `N - 1`;
/// - description: `" · "`-joined `immediately` or `in Ns` (the delay, rounded
///   up to seconds), then the error's name and HTTP status when it has them,
///   then the provider's message (whitespace collapsed, the whole description
///   cut at 240 characters).
///
/// The title is matched whole, so any other notice keeps its toast.
pub fn retry_event(notice: &SessionNotice) -> Option<AcpEvent> {
    let attempt = notice
        .title
        .trim()
        .strip_prefix("Model request failed; retrying (attempt ")?
        .strip_suffix(')')?
        .parse::<u32>()
        .ok()?;
    let description = notice.description.as_deref().unwrap_or_default();
    let mut parts: Vec<&str> = description.split(" · ").collect();
    let retry_delay_ms = match parts.first().copied() {
        Some("immediately") => Some(0),
        Some(delay) => delay
            .strip_prefix("in ")
            .and_then(|delay| delay.strip_suffix('s'))
            .and_then(|secs| secs.parse::<u64>().ok())
            .map(|secs| secs.saturating_mul(1000)),
        None => None,
    };
    if retry_delay_ms.is_some() {
        parts.remove(0);
    }
    // The error's name (an identifier such as `rate_limit`) and status (an
    // HTTP code), each present only when Kimi has it.
    let is_status = |part: &str| part.len() == 3 && part.bytes().all(|b| b.is_ascii_digit());
    let is_name = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-')
    };
    let mut name = None;
    if parts.len() > 1 && is_name(parts[0]) && !is_status(parts[0]) {
        name = Some(parts.remove(0));
    }
    let mut error_status = None;
    if parts.len() > 1 && is_status(parts[0]) {
        error_status = parts.remove(0).parse::<i64>().ok();
    }
    let message = parts.join(" · ").trim().to_string();
    let message = if message.is_empty() {
        name.unwrap_or_default().to_string()
    } else {
        message
    };
    Some(AcpEvent::TurnRetrying {
        message,
        error_status,
        attempt: Some(attempt.saturating_sub(1)),
        max_retries: None,
        retry_delay_ms,
        echoed_in_reply: false,
        echoed_text: None,
    })
}

/// The edit of a `tool_call_update`: the plan-review status fix, and the
/// call's own title back on the frame that settles a call a status stood in
/// for.
fn update_edit(titles: &mut KimiToolTitles, frame: &ToolFrame<'_>) -> ToolEdit {
    let mut edit = ToolEdit::default();
    // Read before anything else looks at the frame.
    let status_frame = is_status_frame(frame);
    let mut status = frame.status;
    // An answered plan review settles `failed` whatever the user chose,
    // through 2.7.3; from 2.8.0 only a non-approval does.
    if plan_review_misreported_failure(titles.own(frame.tool_call_id), frame) {
        edit.status = Some("completed");
        status = Some("completed");
    }
    let title = titles.update(
        frame.tool_call_id,
        status_frame,
        frame.title.map(str::to_string),
        status,
    );
    // A frame with a title keeps it (a status shows as sent); only a frame
    // without one is given the call's own back.
    if frame.title.is_none() {
        edit.shown_title = title;
    }
    edit
}

/// Whether a Kimi Code `tool_call_update` reports the call's progress rather
/// than revising the call.
///
/// Kimi's ACP server sends each `status` progress report of a tool as an
/// update that carries a `title` and nothing else, the status text standing in
/// for the call's own title (`toolProgressToSessionUpdate` in its
/// `events-map.ts`, which "refreshes the tool card title"). Every other update
/// it sends for a call carries a status as well, and the one that settles the
/// call carries no title at all. These statuses come from an MCP call that has
/// to reconnect ("MCP connection lost — reconnecting…", which 2.5.2 sends on
/// every call to a tool whose server came back with a changed definition),
/// from an MCP server's `authenticate` tool (the URL to open, then
/// "Authorized — reconnecting <server>…"), and from a `TaskOutput` call that
/// waits for a background task ("Waiting 5s / 20s · 1 background task still
/// running", once a second; 2.11.0, before it `WaitFor` behind a flag).
pub fn is_status_frame(frame: &ToolFrame<'_>) -> bool {
    !frame.opening
        && frame.title.is_some()
        && frame.status.is_none()
        && frame.kind.is_none()
        && frame.name.is_none()
        && frame.content.is_none()
        && frame.locations.is_none()
        && frame.raw_input.is_none()
        && frame.raw_output.is_none()
}

/// A Kimi Code tool call's own title, and whether a status shows on its card
/// in its place.
struct KimiToolTitle {
    own: String,
    status_shown: bool,
}

/// The titles of the Kimi Code tool calls in flight on a connection, kept in
/// the connection's [`DialectState`].
///
/// A status (see [`is_status_frame`]) still shows on the card while the call
/// runs: it can be the only place Kimi says what the call waits for, such as
/// the URL to open for an MCP server's sign-in. But Kimi never puts the call's
/// own title back, so the card would keep the status once the call was done,
/// and the frontend, which tells a live call's tool from its title
/// (`inferLiveToolName`), would stop recognising it: an MCP call that had to
/// reconnect ended as a generic card titled "MCP connection lost —
/// reconnecting…" until the conversation was reopened. So the frame that
/// settles such a call brings its own title back.
///
/// Dropped at a final status, and cleared at turn start, so a call the
/// canceled turn never settled is not kept for good.
#[derive(Default)]
pub struct KimiToolTitles {
    calls: HashMap<String, KimiToolTitle>,
}

impl KimiToolTitles {
    /// The opening `tool_call` of a call: its title is the call's own.
    fn open(&mut self, tool_call_id: &str, title: &str, status: &str) {
        if is_settled_status(Some(status)) {
            self.calls.remove(tool_call_id);
        } else {
            self.calls.insert(
                tool_call_id.to_string(),
                KimiToolTitle {
                    own: title.to_string(),
                    status_shown: false,
                },
            );
        }
    }

    /// The title to send with a call's `tool_call_update`: the frame's own,
    /// except that a frame settling a call whose card shows a status brings
    /// the call's own title back.
    fn update(
        &mut self,
        tool_call_id: &str,
        status_frame: bool,
        title: Option<String>,
        status: Option<&str>,
    ) -> Option<String> {
        let settled = is_settled_status(status);
        let title = match title {
            Some(text) if status_frame => {
                if let Some(call) = self.calls.get_mut(tool_call_id) {
                    call.status_shown = true;
                }
                Some(text)
            }
            Some(own) => {
                if let Some(call) = self.calls.get_mut(tool_call_id) {
                    call.own.clone_from(&own);
                    call.status_shown = false;
                } else if !settled {
                    self.calls.insert(
                        tool_call_id.to_string(),
                        KimiToolTitle {
                            own: own.clone(),
                            status_shown: false,
                        },
                    );
                }
                Some(own)
            }
            None if settled => self
                .calls
                .get(tool_call_id)
                .filter(|call| call.status_shown)
                .map(|call| call.own.clone()),
            None => None,
        };
        if settled {
            self.calls.remove(tool_call_id);
        }
        title
    }

    /// The own title of a Kimi call still in flight.
    fn own(&self, tool_call_id: &str) -> Option<&str> {
        self.calls.get(tool_call_id).map(|call| call.own.as_str())
    }

    fn clear(&mut self) {
        self.calls.clear();
    }

    /// How many calls are tracked.
    #[cfg(test)]
    pub(crate) fn in_flight(&self) -> usize {
        self.calls.len()
    }
}

/// Whether a tool call's (lower-cased) status ends it.
fn is_settled_status(status: Option<&str>) -> bool {
    matches!(status, Some("completed" | "failed" | "cancelled" | "error"))
}

/// The title Kimi Code gives an `ExitPlanMode` call once its plan is shown
/// for review (the opening frame is titled with the tool's name).
pub const EXIT_PLAN_MODE_REVIEW_TITLE: &str = "Presenting plan and exiting plan mode";

/// Whether a Kimi Code frame settles an `ExitPlanMode` call `failed` although
/// the review's own answer was not an error.
///
/// 2.6.0 and 2.6.1 (and, by its unchanged source, 2.6.2) settle every
/// answered plan review `failed`: their tool executor turns the review's
/// answer into a veto, so approving the plan,
/// dismissing the review or asking for a revision ends the call exactly like
/// a rejection, and the plan card would show an approved plan as an error.
/// Only the wording of the result still tells them apart (see
/// [`crate::parsers::kimi_code::kimi_plan_review_kept_ok`], which history
/// applies to the same calls), so such a frame is forwarded as `completed`.
/// From 2.8.0 an approved plan settles `completed` by itself; a dismissed
/// review still settles `failed`.
/// `own_title` is the call's own title as [`KimiToolTitles`] tracks it.
pub fn plan_review_misreported_failure(own_title: Option<&str>, frame: &ToolFrame<'_>) -> bool {
    if frame.status != Some("failed")
        || !matches!(
            own_title,
            Some(crate::parsers::kimi_code::KIMI_EXIT_PLAN_MODE_TOOL | EXIT_PLAN_MODE_REVIEW_TITLE)
        )
    {
        return false;
    }
    let content_text = || {
        frame.content?.iter().find_map(|item| match item {
            ToolCallContent::Content(c) => match &c.content {
                ContentBlock::Text(t) => Some(t.text.as_str()),
                _ => None,
            },
            _ => None,
        })
    };
    frame
        .raw_output
        .as_ref()
        .and_then(Value::as_str)
        .or_else(content_text)
        .is_some_and(crate::parsers::kimi_code::kimi_plan_review_kept_ok)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::dialect::{dialect_for, Generic};
    use serde_json::Map;

    #[test]
    fn a_kimi_agent_speaks_this_dialect() {
        assert_eq!(
            dialect_for(AgentType::KimiCode).name(),
            std::any::type_name::<KimiCode>()
        );
    }

    #[test]
    fn notices_and_forms_are_asked_for_and_nothing_else() {
        let mut extras = ClientCapabilityExtras::default();
        KimiCode.client_capabilities(&mut extras);
        assert!(extras.session_notices);
        assert!(!extras.session_compaction);
        assert!(extras.elicitation_form);
        assert!(extras.meta.is_empty());
        assert_eq!(KimiCode.elicitation_peer(), Some(ElicitationPeer::KimiCode));
        assert!(KimiCode.answers_questions_in_stream());
    }

    /// The bodies 2.12.0 sent for a session of another folder, one that still
    /// exists and one that doesn't, next to its other refusals.
    #[test]
    fn a_session_of_another_folder_is_told_apart() {
        let refused = |code: i32, message: &str, data: Value| {
            KimiCode
                .session_open_failure(&agent_client_protocol::Error::new(code, message).data(data))
        };
        let elsewhere = Some(OpenFailure::Classified("session_other_folder"));
        let data = serde_json::json!({
            "sessionId": "session_1", "cwd": "/work/new", "sessionCwd": "/work/app",
        });
        for message in [
            "Invalid params: Session session_1 belongs to /work/app, not /work/new. Load it with \
             cwd set to /work/app.",
            "Invalid params: Session session_1 belongs to /work/app, which no longer exists. If \
             that folder was moved or renamed, create a link at /work/app that points to its new \
             location and load the session again.",
        ] {
            assert_eq!(refused(-32602, message, data.clone()), elsewhere, "{message}");
        }
        let unknown = "Resource not found: Unknown sessionId: session_1";
        assert_eq!(
            refused(-32002, unknown, serde_json::json!({"sessionId": "session_1"})),
            None
        );
        let no_folder = "Invalid params: cwd is not an existing directory: /work/new";
        assert_eq!(
            refused(-32602, no_folder, serde_json::json!({"cwd": "/work/new"})),
            None
        );
        let held = "Invalid request: This session is in use by another Kimi Code CLI instance.";
        assert_eq!(
            refused(-32600, held, serde_json::json!({"code": "session.occupied"})),
            None
        );
    }

    #[test]
    fn kimi_reads_its_own_mcp_file_and_takes_the_wire() {
        for agent in [AgentType::KimiCode, AgentType::Custom("my-kimi")] {
            assert!(KimiCode.handshake_flag(HandshakeFlag::ReadsOwnMcpConfig, agent, None));
            assert!(!KimiCode.handshake_flag(HandshakeFlag::NoWireMcp, agent, None));
        }
    }

    fn notice(title: &str, description: Option<&str>) -> SessionNotice {
        SessionNotice {
            severity: "warning".to_string(),
            title: title.to_string(),
            description: description.map(str::to_string),
        }
    }

    /// Kimi Code 2.9.0's retry notices, as captured from a fake gateway
    /// answering 429 and 500, become the retry banner; anything else Kimi
    /// might send as a notice stays a notice.
    #[test]
    fn kimi_retry_notice_becomes_the_retry_banner() {
        let banner = |n: &SessionNotice| match KimiCode.session_notice(n) {
            Some(AcpEvent::TurnRetrying {
                message,
                error_status,
                attempt,
                max_retries,
                retry_delay_ms,
                ..
            }) => (message, error_status, attempt, max_retries, retry_delay_ms),
            other => panic!("retry banner expected, got {other:?}"),
        };

        let rate_limited = notice(
            "Model request failed; retrying (attempt 2)",
            Some(
                "in 1s · rate_limit · 429 · Rate limit reached for requests per min. \
                 Please try again in 1s.",
            ),
        );
        assert_eq!(
            banner(&rate_limited),
            (
                "Rate limit reached for requests per min. Please try again in 1s.".to_string(),
                Some(429),
                Some(1),
                None,
                Some(1000),
            )
        );

        // No status, an immediate retry, and a message that itself holds the
        // separator.
        let bare = notice(
            "Model request failed; retrying (attempt 4)",
            Some("immediately · api_error · upstream · reset"),
        );
        assert_eq!(
            banner(&bare),
            ("upstream · reset".to_string(), None, Some(3), None, Some(0))
        );

        // Only the name: it stands in for the message.
        let named = notice(
            "Model request failed; retrying (attempt 2)",
            Some("in 3s · network"),
        );
        assert_eq!(
            banner(&named),
            ("network".to_string(), None, Some(1), None, Some(3000))
        );

        // Not a retry, or not Kimi: the notice keeps its toast.
        assert!(KimiCode.session_notice(&notice("Config warning", None)).is_none());
        assert!(dialect_for(AgentType::Codex).session_notice(&rate_limited).is_none());
        assert!(Generic.session_notice(&rate_limited).is_none());
    }

    /// A notice that carries a sign-in link (an MCP server's OAuth URL, say)
    /// is no retry: it stays a notice, which the frontend shows with the link
    /// clickable.
    #[test]
    fn a_sign_in_notice_keeps_its_link_as_a_notice() {
        let sign_in = notice(
            "Open this URL in your browser to authorize \"linear\"",
            Some("https://mcp.linear.app/authorize?client_id=codeg&state=abc"),
        );
        assert!(KimiCode.session_notice(&sign_in).is_none());
    }

    fn update<'a>(params: &'a Value) -> RawFrame<'a> {
        RawFrame {
            method: "session/update",
            params,
        }
    }

    #[test]
    fn kimi_frames_read_as_turns_of_its_own() {
        let frame = |kind: &str| {
            serde_json::json!({"sessionId": "s1", "update": {"sessionUpdate": kind}})
        };
        for kind in [
            "agent_message_chunk",
            "agent_thought_chunk",
            "tool_call",
            "plan",
        ] {
            let params = frame(kind);
            assert_eq!(
                KimiCode.turn_frame(&update(&params)),
                Some(TurnFrame::IdleOutput),
                "{kind}"
            );
        }
        let usage = frame("usage_update");
        assert_eq!(KimiCode.turn_frame(&update(&usage)), Some(TurnFrame::TurnEnd));
        // The late end of an earlier turn's call opens nothing.
        for kind in ["tool_call_update", "available_commands_update"] {
            let params = frame(kind);
            assert_eq!(KimiCode.turn_frame(&update(&params)), None, "{kind}");
        }
        let bare = serde_json::json!({"sessionId": "s1"});
        assert_eq!(KimiCode.turn_frame(&update(&bare)), None);
        assert_eq!(Generic.turn_frame(&update(&usage)), None);
    }

    #[test]
    fn a_busy_refusal_is_resent_and_a_stopped_turn_leaves_a_tail() {
        let busy = agent_client_protocol::Error::new(
            -32600,
            "Invalid request: another turn is already in progress",
        )
        .data(serde_json::json!({"code": "turn.agent_busy"}));
        let stale =
            agent_client_protocol::Error::new(-32600, "Session was updated by another client.")
                .data(serde_json::json!({"code": "session.stale"}));
        assert!(KimiCode.refuses_prompt_while_busy(&busy));
        assert!(!KimiCode.refuses_prompt_while_busy(&stale));
        assert!(!KimiCode.refuses_prompt_while_busy(&agent_client_protocol::Error::new(
            -32600, "busy"
        )));
        assert!(!Generic.refuses_prompt_while_busy(&busy));

        assert!(KimiCode.turn_flag(TurnFlag::ResendsWhenBusy));
        assert!(KimiCode.turn_flag(TurnFlag::StopLeavesTail));
        assert!(KimiCode.stops_its_own_turns("2.12.0"));
        assert!(!KimiCode.stops_its_own_turns("2.11.1"));
        for flag in [
            TurnFlag::JournalsTurnTimings,
            TurnFlag::HoldsCancel,
            TurnFlag::KeepsReplyTail,
            TurnFlag::ReadsTurnFailure,
        ] {
            assert!(!KimiCode.turn_flag(flag), "{flag:?}");
        }
    }

    /// The fields of one tool-call frame, owned, for building a
    /// [`ToolFrame`] over.
    #[derive(Default)]
    struct Fields {
        opening: bool,
        name: Option<&'static str>,
        title: Option<&'static str>,
        kind: Option<&'static str>,
        status: Option<&'static str>,
        content: Option<Vec<ToolCallContent>>,
        raw_input: Option<Value>,
        raw_output: Option<Value>,
        meta: Option<Map<String, Value>>,
    }

    impl Fields {
        fn frame(&mut self, tool_call_id: &'static str) -> ToolFrame<'_> {
            ToolFrame {
                agent: AgentType::KimiCode,
                tool_call_id,
                opening: self.opening,
                name: self.name,
                title: self.title,
                kind: self.kind,
                status: self.status,
                content: self.content.as_deref(),
                locations: None,
                raw_input: &mut self.raw_input,
                raw_output: &mut self.raw_output,
                meta: &mut self.meta,
            }
        }
    }

    fn text(text: &str) -> ToolCallContent {
        serde_json::from_value(serde_json::json!({
            "type": "content",
            "content": {"type": "text", "text": text},
        }))
        .expect("a text content block")
    }

    fn state() -> SharedState {
        std::sync::Arc::new(tokio::sync::RwLock::new(
            crate::acp::session_state::SessionState::new(
                "conn-kimi".to_string(),
                AgentType::KimiCode,
                None,
                "main".to_string(),
                None,
            ),
        ))
    }

    async fn edit_of(fields: &mut Fields, id: &'static str, memory: &mut DialectState) -> ToolEdit {
        let state = state();
        let frame = fields.frame(id);
        let edit = KimiCode
            .tool_frame(frame, &state, memory)
            .expect("Kimi edits every tool-call frame");
        edit.await
    }

    /// Only an update carrying a title and nothing else is a Kimi status.
    #[test]
    fn a_kimi_status_frame_carries_a_title_alone() {
        let mut status = Fields {
            title: Some("MCP connection lost — reconnecting…"),
            ..Fields::default()
        };
        assert!(is_status_frame(&status.frame("c1")));
        let mut revision = Fields {
            title: Some("mcp__resp__ping"),
            status: Some("inprogress"),
            ..Fields::default()
        };
        assert!(!is_status_frame(&revision.frame("c1")));
        let mut settle = Fields {
            status: Some("completed"),
            ..Fields::default()
        };
        assert!(!is_status_frame(&settle.frame("c1")));
        let mut with_output = Fields {
            title: Some("Waiting…"),
            raw_output: Some(Value::from("partial")),
            ..Fields::default()
        };
        assert!(!is_status_frame(&with_output.frame("c1")));
        let mut empty_content = Fields {
            title: Some("Waiting…"),
            content: Some(Vec::new()),
            ..Fields::default()
        };
        assert!(
            !is_status_frame(&empty_content.frame("c1")),
            "an empty content is still content"
        );
        let mut opening = Fields {
            opening: true,
            title: Some("mcp__resp__ping"),
            ..Fields::default()
        };
        assert!(!is_status_frame(&opening.frame("c1")));
    }

    /// A status shown after the call's own title was revised gives way to the
    /// revised title, and a call still open keeps whatever the agent sent.
    #[test]
    fn kimi_tool_titles_follow_the_latest_own_title() {
        let mut titles = KimiToolTitles::default();
        // Opened lazily under the tool's name, then upgraded to its
        // description once the call was dispatched.
        titles.open("c1", "tool", "pending");
        assert_eq!(
            titles.update(
                "c1",
                false,
                Some("Ping the server".to_string()),
                Some("in_progress")
            ),
            Some("Ping the server".to_string())
        );
        assert_eq!(
            titles.update("c1", true, Some("Waiting…".to_string()), None),
            Some("Waiting…".to_string())
        );
        // A frame that carries neither a title nor a final status keeps the
        // status on the card.
        assert_eq!(titles.update("c1", false, None, Some("in_progress")), None);
        assert_eq!(
            titles.update("c1", false, None, Some("failed")),
            Some("Ping the server".to_string())
        );
        // A call opened already settled (a `session/load` replay) is not kept.
        titles.open("c2", "mcp__resp__ping", "completed");
        assert!(titles.calls.is_empty());
    }

    /// The sign-in status of an MCP server's `authenticate` call shows as
    /// sent (the link the card offers is in it), and the frame that settles
    /// the call shows the call's own title again, unrecorded.
    #[tokio::test]
    async fn a_status_shows_as_sent_and_the_settling_frame_brings_the_own_title_back() {
        let mut memory = DialectState::default();
        let mut opening = Fields {
            opening: true,
            title: Some("mcp__linear__authenticate"),
            kind: Some("other"),
            status: Some("pending"),
            content: Some(Vec::new()),
            ..Fields::default()
        };
        let edit = edit_of(&mut opening, "1:call_1", &mut memory).await;
        assert!(edit.shown_title.is_none() && edit.title.is_none() && edit.status.is_none());

        let mut sign_in = Fields {
            title: Some(
                "Open this URL in your browser to authorize \"linear\":\n\nhttps://mcp.linear.app/authorize?state=abc",
            ),
            ..Fields::default()
        };
        let edit = edit_of(&mut sign_in, "1:call_1", &mut memory).await;
        assert!(edit.shown_title.is_none(), "the status shows as sent");
        assert!(edit.title.is_none() && edit.status.is_none() && !edit.drop);

        let mut settle = Fields {
            status: Some("completed"),
            raw_output: Some(Value::from("authorized")),
            ..Fields::default()
        };
        let edit = edit_of(&mut settle, "1:call_1", &mut memory).await;
        assert_eq!(edit.shown_title.as_deref(), Some("mcp__linear__authenticate"));
        assert!(edit.title.is_none(), "never recorded as an override");
        assert_eq!(
            memory.get::<KimiToolTitles>().map(KimiToolTitles::in_flight),
            Some(0)
        );

        // A call no status stood in for settles without a title.
        let mut quiet_open = Fields {
            opening: true,
            title: Some("Bash"),
            status: Some("pending"),
            ..Fields::default()
        };
        edit_of(&mut quiet_open, "1:call_2", &mut memory).await;
        let mut quiet_settle = Fields {
            status: Some("completed"),
            ..Fields::default()
        };
        let edit = edit_of(&mut quiet_settle, "1:call_2", &mut memory).await;
        assert!(edit.shown_title.is_none());
    }

    /// What 2.12.0 sends once a sub-agent's approved command is done, for the
    /// call only its permission request named. A background command's own end
    /// goes on to the card of the turn that started it.
    #[tokio::test]
    async fn the_end_of_a_sub_agents_approved_call_makes_no_card() {
        let mut memory = DialectState::default();
        for (id, drop) in [
            ("agent-0:0:call_2", true),
            ("0:call_1", false),
            ("12:call:3", false),
        ] {
            let mut settle = Fields {
                status: Some("completed"),
                ..Fields::default()
            };
            assert_eq!(edit_of(&mut settle, id, &mut memory).await.drop, drop, "{id}");
        }
    }

    /// An image `Read` of 2.12.0, whose output wraps the image in tags; text
    /// alone is left to the shared handling.
    #[test]
    fn a_list_of_parts_reads_as_its_text() {
        let shown = |output: Value| {
            KimiCode.tool_output("0:call_1", None, &Some(output), &mut DialectState::default())
        };
        let image = serde_json::json!([
            {"type": "text", "text": "<image path=\"/w/p.png\">"},
            {"type": "image_url", "imageUrl": {"url": "kimi-file://f_1"}},
            {"type": "text", "text": "</image>"},
        ]);
        assert_eq!(shown(image), Some(Some(String::new())));
        assert_eq!(
            shown(serde_json::json!([{"type": "text", "text": "pong"}])),
            Some(Some("pong".to_string()))
        );
        assert_eq!(shown(Value::from("done")), None);
        assert_eq!(shown(serde_json::json!([1, 2])), None);
    }

    #[tokio::test]
    async fn a_new_turn_forgets_the_calls_in_flight() {
        let mut memory = DialectState::default();
        let mut opening = Fields {
            opening: true,
            title: Some("mcp__resp__ping"),
            status: Some("pending"),
            ..Fields::default()
        };
        edit_of(&mut opening, "1:call_1", &mut memory).await;
        assert_eq!(
            memory.get::<KimiToolTitles>().map(KimiToolTitles::in_flight),
            Some(1)
        );
        KimiCode.turn_started(&mut memory);
        assert_eq!(
            memory.get::<KimiToolTitles>().map(KimiToolTitles::in_flight),
            Some(0)
        );
    }

    /// An answered plan review that settles `failed` is forwarded
    /// `completed` when its result reads as a success, and kept `failed`
    /// otherwise; another tool keeps its failure.
    #[tokio::test]
    async fn an_answered_plan_review_settles_completed() {
        let approved = "Exited plan mode. Plan mode deactivated. All tools are now available.\nPlan saved to: /p/plan.md\n\n## Approved Plan:\n# Plan\n";
        let rejected = "Plan rejected by user. Plan mode remains active.";
        for (opening_title, result, via_content, expected) in [
            ("ExitPlanMode", approved, false, Some("completed")),
            ("ExitPlanMode", approved, true, Some("completed")),
            (EXIT_PLAN_MODE_REVIEW_TITLE, approved, false, Some("completed")),
            ("ExitPlanMode", rejected, false, None),
            ("Bash", approved, false, None),
        ] {
            let mut memory = DialectState::default();
            let mut opening = Fields {
                opening: true,
                title: Some(opening_title),
                status: Some("pending"),
                ..Fields::default()
            };
            edit_of(&mut opening, "5:call_1", &mut memory).await;
            let mut settle = Fields {
                status: Some("failed"),
                content: Some(vec![text(result)]),
                raw_output: (!via_content).then(|| Value::from(result)),
                ..Fields::default()
            };
            let edit = edit_of(&mut settle, "5:call_1", &mut memory).await;
            assert_eq!(edit.status, expected, "{opening_title}: {result}");
        }
    }

    /// Kimi answers a cut-off reply with a bare `end_turn` and logs the reason
    /// just after, so the turn's end waits for the log.
    #[tokio::test]
    async fn a_cut_off_kimi_reply_ends_the_turn_on_max_tokens() {
        const STARTED_AT_MS: u64 = 1_798_043_904_000;
        let dir = tempfile::tempdir().unwrap();
        let state = state();
        // Not a built-in Kimi: nothing to read, nothing changes.
        assert_eq!(cut_off_stop(&state, "sess", STARTED_AT_MS).await, None);
        state.write().await.kimi_sessions_dir = Some(dir.path().to_path_buf());

        let log = dir.path().join("wd_app/sess/agents/main");
        std::fs::create_dir_all(&log).unwrap();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            std::fs::write(
                log.join("wire.jsonl"),
                concat!(
                    r#"{"type":"context.append_loop_event","agentId":"main","event":{"type":"step.end","turnId":"0","step":1,"finishReason":"max_tokens"},"time":1798043904120}"#,
                    "\n",
                    r#"{"type":"turn.ended","agentId":"main","turnId":0,"reason":"completed","time":1798043904126}"#,
                    "\n",
                ),
            )
            .unwrap();
        });
        let told = KimiCode
            .unreported_stop(&state, "sess", STARTED_AT_MS)
            .expect("Kimi's log is read");
        assert_eq!(told.await, Some("max_tokens"));
        writer.join().unwrap();
        // A later turn that logs nothing keeps its own end.
        assert_eq!(
            cut_off_stop(&state, "sess", STARTED_AT_MS + 1_000).await,
            None
        );
    }

    /// The built-in's own launch decides where its log is; a custom agent of the
    /// family has none codeg knows.
    #[test]
    fn only_the_built_in_kimi_has_a_session_log() {
        let env = std::collections::BTreeMap::from([(
            "KIMI_CODE_HOME".to_string(),
            "/srv/kimi".to_string(),
        )]);
        let seeded = |agent| {
            let mut state = SessionState::new(
                "conn-kimi".to_string(),
                agent,
                None,
                "main".to_string(),
                None,
            );
            KimiCode.seed_session_state(
                &Spawn {
                    agent,
                    family: AgentType::KimiCode,
                    knob_env: &env,
                    runtime_env: &env,
                    cwd: std::path::Path::new("/w"),
                    session_id: None,
                },
                &mut state,
            );
            state.kimi_sessions_dir
        };
        assert_eq!(
            seeded(AgentType::KimiCode),
            Some(std::path::PathBuf::from("/srv/kimi/sessions"))
        );
        assert_eq!(seeded(AgentType::Custom("my-kimi")), None);
    }

    // -- a model provider of codeg's ----------------------------------------

    use crate::acp::dialect::selectors::testing::FakeHost;
    use crate::acp::dialect::SessionEvents;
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
    fn session(on_provider: bool) -> SessionState {
        let gateway = binding(ProviderProtocol::OpenaiChat, "https://gw.example/v1");
        let env = if on_provider {
            launch_env(&gateway, None, &[])
        } else {
            BTreeMap::new()
        };
        let agent = AgentType::KimiCode;
        let mut state =
            SessionState::new("conn-kimi".to_string(), agent, None, "main".to_string(), None);
        KimiCode.seed_session_state(
            &Spawn {
                agent,
                family: agent,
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
            ("mode".to_string(), "yolo".to_string()),
        ])
    }

    #[test]
    fn a_provider_is_the_model_of_the_environment() {
        let gateway = binding(ProviderProtocol::OpenaiChat, "https://gw.example/v1/");
        let env = launch_env(&gateway, None, &[]);
        let expected = [
            ("CODEG_LAUNCH_PROVIDER", r#"{"name":"My gateway","model":"m1"}"#),
            ("KIMI_MODEL_API_KEY", "sk-secret"),
            ("KIMI_MODEL_BASE_URL", "https://gw.example/v1"),
            ("KIMI_MODEL_DISPLAY_NAME", "Model One"),
            ("KIMI_MODEL_MAX_CONTEXT_SIZE", "400000"),
            ("KIMI_MODEL_NAME", "m1"),
            ("KIMI_MODEL_PROVIDER_TYPE", "openai"),
        ];
        let env: Vec<(&str, &str)> = env
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        assert_eq!(env, expected);
    }

    #[test]
    fn each_format_and_service_has_its_client() {
        use ProviderProtocol::{AnthropicMessages, OpenaiChat};
        for (protocol, url, client) in [
            (AnthropicMessages, "https://gw.example", "anthropic"),
            (AnthropicMessages, "https://api.moonshot.ai/anthropic", "anthropic"),
            (OpenaiChat, "https://gw.example/v1", "openai"),
            (OpenaiChat, "https://notkimi.com/v1", "openai"),
            (OpenaiChat, "https://api.moonshot.ai/v1", "kimi"),
            (OpenaiChat, "https://api.moonshot.cn/v1", "kimi"),
            (OpenaiChat, "https://api.kimi.com/coding/v1", "kimi"),
        ] {
            assert_eq!(provider_type(&binding(protocol, url)), client, "{url}");
        }
    }

    /// The source's own model and window go before the provider's; a model
    /// nobody says anything about has neither a name nor a window.
    #[test]
    fn the_source_says_which_model_and_how_large() {
        let gateway = binding(ProviderProtocol::OpenaiChat, "https://gw.example/v1");
        let size = "KIMI_MODEL_MAX_CONTEXT_SIZE";
        let env = launch_env(&gateway, Some("m9"), &[]);
        assert_eq!(env["KIMI_MODEL_NAME"], "m9");
        assert_eq!(env["KIMI_MODEL_DISPLAY_NAME"], "m9");
        assert!(!env.contains_key(size));
        assert_eq!(LaunchProvider::of(&env).expect("a provider").model, "m9");
        assert_eq!(launch_env(&gateway, Some("kimi-k3"), &[])[size], "1048576");
        assert_eq!(launch_env(&gateway, None, &[(size, "64000")])[size], "64000");
    }

    /// A session keeps the model it was last set to, the user's own `mine`
    /// among them (recorded, 2.11.0): on a provider it is set to the
    /// provider's whatever it opened on, and used on nothing else.
    #[test]
    fn a_provider_s_session_runs_on_its_model_alone() {
        let state = session(true);
        let both = [ENV_MODEL, "mine"];
        for opened in [options("mine", &both), options(ENV_MODEL, &both)] {
            let preferences = KimiCode.preferences(&state, &saved("mine"), &opened);
            assert_eq!(preferences, Some(saved(ENV_MODEL)));
        }
        let refusal =
            |opened: &[SessionConfigOptionInfo]| KimiCode.source_refusal(&state, Ok(opened));
        assert_eq!(refusal(&options(ENV_MODEL, &both)), None);
        let refused = refusal(&options("mine", &["mine"])).expect("a refusal");
        assert!(refused.contains("My gateway") && refused.contains("mine"), "{refused}");
        assert!(refusal(&[]).is_some());

        let error = agent_client_protocol::Error::auth_required();
        assert!(KimiCode.source_refusal(&state, Err(&error)).is_some());
        let error = agent_client_protocol::Error::internal_error();
        assert_eq!(KimiCode.source_refusal(&state, Err(&error)), None);
        // On anything else any model will do.
        let elsewhere = session(false);
        let own = options("mine", &["mine"]);
        assert_eq!(KimiCode.source_refusal(&elsewhere, Ok(&own)), None);
    }

    /// A conversation that leaves a provider goes on with the first model of
    /// where it comes to: with the one it had, Kimi fails its next message
    /// (recorded, 2.11.0).
    #[test]
    fn a_model_that_is_gone_is_replaced() {
        let state = session(false);
        let model = |saved: &BTreeMap<String, String>, opened: &[SessionConfigOptionInfo]| {
            KimiCode
                .preferences(&state, saved, opened)
                .map(|mut preferences| preferences.remove("model").expect("a model"))
        };
        let left = options(ENV_MODEL, &["k3", "k2"]);
        assert_eq!(model(&saved("m1"), &left).as_deref(), Some("k3"));
        assert_eq!(model(&BTreeMap::new(), &left).as_deref(), Some("k3"));
        // The saved one is there, or the one it has: nothing to replace.
        assert_eq!(model(&saved("k2"), &left), None);
        assert_eq!(model(&saved("m1"), &options("k2", &["k3", "k2"])), None);
        assert_eq!(model(&saved("m1"), &[]), None);

        // 2.12.0 lists the one that is gone, or an empty value for none.
        let listed = |gone: &str, name: &str| {
            let mut opened = options(gone, &[gone, "k3", "k2"]);
            for option in &mut opened {
                if let SessionConfigKindInfo::Select(select) = &mut option.kind {
                    select.options[0].name = name.to_string();
                }
            }
            opened
        };
        for left in [listed("mine", "mine (unavailable)"), listed("", "Choose a model")] {
            assert_eq!(model(&saved("m1"), &left).as_deref(), Some("k3"));
            assert_eq!(model(&saved("mine"), &left).as_deref(), Some("k3"));
            assert_eq!(model(&saved("k2"), &left), None);
        }
        let alone = {
            let mut opened = listed("mine", "mine (unavailable)");
            if let SessionConfigKindInfo::Select(select) = &mut opened[0].kind {
                select.options.truncate(1);
            }
            opened
        };
        assert_eq!(model(&BTreeMap::new(), &alone), None, "nothing to take instead");
    }

    /// The menu has the provider's model alone and by its own name, so another
    /// provider's isn't taken for the same one.
    #[test]
    fn the_menu_names_the_provider_s_model() {
        let mut state = session(true);
        state.agent_chosen_config_values = saved(ENV_MODEL);
        let opened = options(ENV_MODEL, &[ENV_MODEL, "mine"]);
        let shown = KimiCode.shape_config_options(&mut state, &[], opened.clone(), false);
        assert_eq!(
            shown.as_deref().and_then(model_selector).map(|selector| {
                let offered = selector.options.iter().map(|option| option.value.as_str());
                (selector.current_value.as_str(), offered.collect())
            }),
            Some(("m1", vec!["m1"]))
        );
        assert_eq!(state.agent_chosen_config_values, saved("m1"));

        let mut elsewhere = session(false);
        let shown = KimiCode.shape_config_options(&mut elsewhere, &[], opened, false);
        assert_eq!(shown, None);
    }

    #[tokio::test]
    async fn a_provider_s_session_is_set_to_no_other_model() {
        let set = |on_provider: bool, id: &'static str, value: &'static str| async move {
            let host = FakeHost::new(AgentType::KimiCode);
            let provider = session(on_provider).launch_provider;
            host.state().write().await.launch_provider = provider;
            let kimi = dialect_for(AgentType::KimiCode);
            let set = kimi.set_config_option(&host, "s1", id, value)?;
            let outcome = set.await.expect("an outcome");
            let asked = host.standard_sets.lock().unwrap().join(",");
            Some((asked, outcome))
        };
        let current = |model: &str| SetterOutcome::Confirmed {
            current: model.to_string(),
        };
        let the_provider_s = Some((format!("model={ENV_MODEL}"), current("m1")));
        for value in ["m1", "mine"] {
            assert_eq!(set(true, "model", value).await, the_provider_s);
        }
        let own = Some(("model=mine".to_string(), current("mine")));
        assert_eq!(set(false, "model", "mine").await, own);
        assert_eq!(set(true, "mode", "yolo").await, None);
    }
}
