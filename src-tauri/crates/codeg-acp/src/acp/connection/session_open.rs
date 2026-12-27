//! Session open: `session/new` / `session/load` / `session/resume` requests and their retry.

use super::*;
use crate::acp::opencode_source::NO_MODELS;

/// Total extra time `retry_session_establishment` may spend waiting for an
/// agent that is still bringing its services up.
pub(super) const AGENT_STARTUP_RETRY_BUDGET: std::time::Duration = std::time::Duration::from_secs(20);
/// First pause between two attempts; doubles up to
/// [`AGENT_STARTUP_RETRY_MAX_DELAY`].
pub(super) const AGENT_STARTUP_RETRY_FIRST_DELAY: std::time::Duration = std::time::Duration::from_millis(500);
pub(super) const AGENT_STARTUP_RETRY_MAX_DELAY: std::time::Duration = std::time::Duration::from_millis(4_000);
/// The budget `run_connection` grants a handshake: [`AGENT_STARTUP_RETRY_BUDGET`],
/// shortened under test so a handshake test that spends it runs in real time
/// (the handshake harness drives codeg on a thread of its own, out of reach of
/// tokio's paused clock).
pub(super) const HANDSHAKE_STARTUP_RETRY_BUDGET: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_secs(2)
} else {
    AGENT_STARTUP_RETRY_BUDGET
};

/// Whether `e` is an agent reporting that the session request arrived before
/// it finished starting.
///
/// OpenCode 2.x is the case this exists for: until a location's plugins have
/// activated, its server answers the catalog reads `session/new`, `session/load`
/// and `session/resume` depend on with HTTP 503 `ServiceUnavailableError`
/// ("Location plugins did not finish activating", `server/src/location.ts`).
/// The ACP bridge turns that defect into `Internal service failure` with
/// `data: {"errorName": "ServiceUnavailableError"}`, dropping the sentence that
/// explains it (`cli/src/acp/error.ts` `fromUnknown`).
///
/// Only that error name counts. A free-text "service unavailable" would match
/// whatever an arbitrary agent wraps in that phrase, and OpenCode 1.x's
/// "OpenCode service failure" was its catch-all for every failure — including
/// permanent ones like a proxy misrouting its loopback server (see
/// `network::proxy`) — besides 1.x being refused before launch. The name is
/// looked up in the rendered error and in `data`: ACP renders `data` into
/// `Display`, but not every adapter puts the name there.
///
/// Its bridge waits five seconds for the plugins and as long again for the
/// first model, and on a busy or slow computer then says [`NO_MODELS`]
/// (`cli/src/acp/catalog.ts` `load`, 2.6.7), which is also what it says when
/// it will never have any. It forgets that answer, so asking again waits anew.
pub(super) fn agent_still_starting(e: &agent_client_protocol::Error) -> bool {
    const STARTING: [&str; 2] = ["ServiceUnavailableError", NO_MODELS];
    let (shown, data) = (e.to_string(), e.data.as_ref().map(ToString::to_string));
    STARTING.iter().any(|starting| {
        shown.contains(starting) || data.as_ref().is_some_and(|data| data.contains(starting))
    })
}

/// Whether a session-establishing request the agent refused may succeed if
/// asked again shortly: the agent is still starting ([`agent_still_starting`]),
/// or the session is still held by the codex process that had it a moment ago
/// ([`codex_session_has_active_writer`]).
pub(super) fn session_establishment_is_retryable(e: &agent_client_protocol::Error) -> bool {
    agent_still_starting(e) || codex_session_has_active_writer(e)
}

/// Whether codex-acp refused to open the session because another codex process
/// still holds it as its writer (`data.reason == "thread_active_writer"`, shown
/// as "This Codex session is in use by another Codex client").
///
/// Most of the time that other process is codeg's own: the connection that ran
/// the session a moment ago, which was disconnected but has not exited yet.
/// Disconnecting only signals the agent's process tree, and the codex
/// app-server that holds the session can take seconds to exit. A work task hits
/// this every time: its run disconnects at the turn's end, and "open the
/// conversation" resumes the same session right after. Once that process exits
/// the session opens normally, so the request is retried within the startup
/// budget. A session that is still held when the budget runs out — open in
/// another Codex client, say — ends as `session_busy`
/// ([`classify_session_load_error`]), whose banner offers to reload it.
///
/// Only the structured reason counts, not the English sentence.
pub(super) fn codex_session_has_active_writer(e: &agent_client_protocol::Error) -> bool {
    e.data
        .as_ref()
        .and_then(|data| data.get("reason"))
        .and_then(|reason| reason.as_str())
        == Some("thread_active_writer")
}

/// Run a session-establishing RPC, retrying while the agent says it is still
/// starting. Session establishment is safe to repeat: a request the agent
/// rejected as unavailable did not create or mutate a session.
///
/// The delay doubles from [`AGENT_STARTUP_RETRY_FIRST_DELAY`] to
/// [`AGENT_STARTUP_RETRY_MAX_DELAY`], and no attempt is made once `deadline`
/// would be exceeded. The outer `Result` is the handshake cancellation
/// ([`HANDSHAKE_CANCELLED_SENTINEL`]), the inner one is the agent's answer —
/// the same split `unless_cancelled(...).await?` produces. One `deadline`
/// shared by resume, load and new bounds the extra wait for the whole
/// establishment instead of granting each step its own budget.
pub(super) async fn retry_session_establishment<F, Fut, T>(
    handshake: &CancellationToken,
    deadline: tokio::time::Instant,
    mut call: F,
) -> Result<Result<T, agent_client_protocol::Error>, agent_client_protocol::Error>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, agent_client_protocol::Error>>,
{
    let mut delay = AGENT_STARTUP_RETRY_FIRST_DELAY;
    let mut attempt = 1u32;
    loop {
        match unless_cancelled(handshake, call()).await? {
            Ok(value) => return Ok(Ok(value)),
            Err(e)
                if session_establishment_is_retryable(&e)
                    && tokio::time::Instant::now() + delay <= deadline =>
            {
                tracing::info!(target: "codeg_lib::acp::connection", 
                    "[ACP] agent cannot serve the session yet; retrying session request \
                     in {delay:?} (attempt {attempt}): {e}"
                );
                attempt += 1;
                if handshake
                    .run_until_cancelled(tokio::time::sleep(delay))
                    .await
                    .is_none()
                {
                    return Err(agent_client_protocol::util::internal_error(
                        HANDSHAKE_CANCELLED_SENTINEL,
                    ));
                }
                delay = (delay * 2).min(AGENT_STARTUP_RETRY_MAX_DELAY);
            }
            Err(e) => return Ok(Err(e)),
        }
    }
}

/// Settle a new session before its first prompt, where its dialect gates one
/// ([`crate::acp::dialect::AcpDialect::gate_new_session`]: ZCode's
/// `session/new` is a lazy placeholder that must confirm a mode first). Loaded
/// sessions do not pass through here. Without a gate the session's own options
/// and the saved preferences come back as they are.
///
/// `dialect` is the one the connection resolved at its start: a custom
/// agent's recipe changed mid-startup must not move the gate to another
/// dialect than the steps around it.
pub(super) async fn configure_new_session(
    dialect: &dyn crate::acp::dialect::AcpDialect,
    cx: &ConnectionTo<Agent>,
    session: &AgentSession,
    handshake: &CancellationToken,
    preferred_mode: Option<&str>,
    preferred_config: &BTreeMap<String, String>,
    initial_options: Option<Vec<SessionConfigOption>>,
) -> Result<
    (Option<Vec<SessionConfigOption>>, BTreeMap<String, String>),
    agent_client_protocol::Error,
> {
    let available = session
        .modes()
        .as_ref()
        .map(|modes| {
            modes
                .available_modes
                .iter()
                .map(|mode| mode.id.to_string())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let gate = crate::acp::dialect::SessionGate {
        session_id: session.session_id().0.as_ref(),
        available_modes: &available,
        preferred_mode,
        preferred_config,
    };
    let Some(gated) = dialect.gate_new_session(cx, gate) else {
        return Ok((initial_options, preferred_config.clone()));
    };
    let gated = unless_cancelled(handshake, gated).await??;
    let options = match gated.config_options {
        Some(raw) => Some(
            serde_json::from_value::<Vec<SessionConfigOption>>(raw).map_err(|e| {
                agent_client_protocol::util::internal_error(format!(
                    "the new session's gate answered unreadable config options: {e}"
                ))
            })?,
        ),
        None => initial_options,
    };
    Ok((options, gated.preferred_config))
}

/// The saved mode a new session still replays once established. ZCode's gate
/// has already applied and confirmed it, while the session's mode list is
/// still the placeholder's, so replaying would only send set_mode again.
pub(super) fn mode_to_replay_after_gate(
    dialect: &dyn crate::acp::dialect::AcpDialect,
    preferred_mode_id: Option<String>,
) -> Option<String> {
    let gate_applied_it =
        dialect.selector_flag(crate::acp::dialect::SelectorFlag::NoModeReplayAfterGate);
    preferred_mode_id.filter(|_| !gate_applied_it)
}

pub(super) fn resolve_working_dir(working_dir: Option<&str>) -> PathBuf {
    match working_dir {
        Some(dir) => {
            let path = PathBuf::from(dir);
            if path.is_absolute() {
                path
            } else {
                std::env::current_dir().unwrap_or_default().join(path)
            }
        }
        None => std::env::current_dir()
            .unwrap_or_else(|_| dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))),
    }
}

pub(super) fn build_new_session_request(
    cwd: &Path,
    mcp_servers: Vec<McpServer>,
) -> NewSessionRequest {
    let mut req = NewSessionRequest::new(cwd.to_path_buf());
    if !mcp_servers.is_empty() {
        req = req.mcp_servers(mcp_servers);
    }
    req
}

pub(super) fn build_load_session_request(
    session_id: SessionId,
    cwd: &Path,
    mcp_servers: Vec<McpServer>,
) -> LoadSessionRequest {
    let mut req = LoadSessionRequest::new(session_id, cwd.to_path_buf());
    if !mcp_servers.is_empty() {
        req = req.mcp_servers(mcp_servers);
    }
    req
}

/// Build a `session/resume` request. Mirrors `build_load_session_request`
/// (same fields + non-empty mcp_servers); the only wire difference is that
/// `ResumeSessionRequest.mcp_servers` is `skip_serializing_if = Vec::is_empty`,
/// so an empty list is omitted from the payload rather than emitted as `[]`.
pub fn build_resume_session_request(
    session_id: SessionId,
    cwd: &Path,
    mcp_servers: Vec<McpServer>,
) -> ResumeSessionRequest {
    let mut req = ResumeSessionRequest::new(session_id, cwd.to_path_buf());
    if !mcp_servers.is_empty() {
        req = req.mcp_servers(mcp_servers);
    }
    req
}

/// Extension seam (§7.2, D69): `session/new` naming the launch's extension
/// instructions in `systemPrompt` (append mode), for an agent that
/// advertised `sessionCapabilities.systemPrompt`. `None` leaves the request
/// exactly as built.
pub(super) fn new_request_with_system_prompt(
    req: NewSessionRequest,
    system_prompt: Option<&agent_client_protocol::schema::v1::SystemPrompt>,
) -> NewSessionRequest {
    match system_prompt {
        Some(system_prompt) => req.system_prompt(system_prompt.clone()),
        None => req,
    }
}

/// [`new_request_with_system_prompt`] for `session/load`.
pub(super) fn load_request_with_system_prompt(
    req: LoadSessionRequest,
    system_prompt: Option<&agent_client_protocol::schema::v1::SystemPrompt>,
) -> LoadSessionRequest {
    match system_prompt {
        Some(system_prompt) => req.system_prompt(system_prompt.clone()),
        None => req,
    }
}

/// [`new_request_with_system_prompt`] for `session/resume` (also the resume
/// after a fork, with the fork's own value).
pub(super) fn resume_request_with_system_prompt(
    req: ResumeSessionRequest,
    system_prompt: Option<&agent_client_protocol::schema::v1::SystemPrompt>,
) -> ResumeSessionRequest {
    match system_prompt {
        Some(system_prompt) => req.system_prompt(system_prompt.clone()),
        None => req,
    }
}

/// Send a session-establishing request UNTYPED and parse the reply into its
/// typed response, handing back the raw top-level `models` alongside it.
///
/// That field is the one reason these requests are untyped: grok puts its
/// per-model reasoning-effort data there, Kiro and Hermes their whole model
/// catalogs, TRAE CLI the variant its model runs in, and the typed responses
/// have no field for it (the stable schema carries no session-model API), so it
/// has to be read off the raw JSON before the typed parse drops it. Everything
/// else is exactly the typed exchange —
/// `UntypedMessage::new` serializes the very same request, the reply goes
/// through the same serde impl (whose `configOptions` already skips an option
/// kind this build does not know, one entry at a time), and a JSON-RPC error
/// comes back as the same `Err(agent_client_protocol::Error)` with `.code` /
/// `.to_string()` intact. `session/load` goes through here for Kiro, Hermes
/// and TRAE CLI, and where the request carries the saved options
/// (`open_with_options`); every other load is a plain typed send.
///
/// `models` is `None` when the reply carries none. Other agents can send one too
/// (codex-acp reports its model state there), but only the readers above use
/// it, each in its own dialect's selector establishment
/// (`AcpDialect::establish_selectors`), plus Antigravity's flat model list
/// (`session_model_list_offers`).
pub async fn send_capturing_models<Resp: serde::de::DeserializeOwned>(
    cx: &ConnectionTo<Agent>,
    method: &str,
    params: impl serde::Serialize,
) -> Result<(Resp, Option<serde_json::Value>), agent_client_protocol::Error> {
    let request = UntypedMessage::new(method, params).map_err(|e| {
        agent_client_protocol::util::internal_error(format!(
            "Failed to build {method} request: {e}"
        ))
    })?;
    let raw_response = cx.send_request_to(Agent, request).block_task().await?;
    let models = raw_response.get("models").cloned();
    let response = serde_json::from_value(raw_response).map_err(|e| {
        agent_client_protocol::util::internal_error(format!(
            "Failed to parse {method} response: {e}"
        ))
    })?;
    Ok((response, models))
}

/// Wire-level half of the `session/resume` that follows a fork; see
/// [`send_capturing_models`].
pub(super) async fn send_resume_session(
    cx: &ConnectionTo<Agent>,
    req: ResumeSessionRequest,
) -> Result<(ResumeSessionResponse, Option<serde_json::Value>), agent_client_protocol::Error> {
    send_capturing_models(cx, AGENT_METHOD_NAMES.session_resume, req).await
}
