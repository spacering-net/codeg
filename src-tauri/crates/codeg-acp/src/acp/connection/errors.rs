//! Failure classification: sentinels, load / prompt failures, stable error codes.

use codeg_protocol::agent::{Failure, FailureClass};

use super::*;
use crate::acp::provider_binding::LaunchProvider;

/// Sentinel appended to a `session/new` failure when codeg had just forwarded
/// MCP servers to a *custom* agent, so the outer `.map_err(...)` can raise
/// `AcpError::McpRejectedByAgent` and point the user at the `supports_mcp`
/// switch. Same trick as [`INIT_TIMEOUT_SENTINEL`] — the inner future is typed
/// to `agent_client_protocol::Error`, which has nowhere to carry a codeg error kind.
pub(super) const MCP_SUSPECT_SENTINEL: &str = "__codeg_mcp_suspect__";

/// Sentinel appended to a failure to open a session the agent answered with ACP's
/// `authRequired`, so the outer `.map_err(...)` can raise
/// `AcpError::AgentAuthRequired`. Same trick as [`INIT_TIMEOUT_SENTINEL`]: the
/// typed error code does not survive the `agent_client_protocol::Error` the inner future is
/// typed to, and this is the one classification that has to be made while it
/// is still there — the wire text alone is the agent's own wording, which for
/// cursor-agent names a command that does not exist.
pub(super) const AUTH_REQUIRED_SENTINEL: &str = "__codeg_auth_required__";

/// Prefix of the `data` string a `session/new` or `session/load` failure is
/// replaced with when it is Cursor's workspace trust refusal, followed by the
/// refused folder, so the outer `.map_err(...)` can raise
/// `AcpError::CursorWorkspaceTrustRequired` with it. Same trick as
/// [`INIT_TIMEOUT_SENTINEL`], but carried in `data` unescaped: the path is the
/// payload, and the rendered message would JSON-escape it.
pub(super) const CURSOR_UNTRUSTED_SENTINEL: &str = "__codeg_cursor_workspace_untrusted__";

/// Prefix of the `data` string of the error a connection ends with when its
/// session doesn't run on its source ([`source_not_in_effect`]), followed by
/// the message for the user. Same trick as [`CURSOR_UNTRUSTED_SENTINEL`].
pub(super) const SOURCE_NOT_IN_EFFECT_SENTINEL: &str = "__codeg_source_not_in_effect__";

/// Prefix of the `data` string of the error a connection ends with when its
/// session has no model to run on ([`no_model_listed`]), followed by the
/// message for the user. Same trick as [`CURSOR_UNTRUSTED_SENTINEL`].
pub(super) const NO_MODEL_LISTED_SENTINEL: &str = "__codeg_no_model_listed__";

/// The error for a session whose agent lists no model
/// (`AcpDialect::needs_a_model`): the connection ends with it, since every
/// message on that session would fail, also once the agent has its models.
pub(super) fn no_model_listed(agent_type: AgentType) -> agent_client_protocol::Error {
    let message = format!(
        "{agent_type} listed no models for this session. It usually means it could not reach \
         its model service; try again in a moment."
    );
    tracing::warn!(target: "codeg_lib::acp::connection", "[ACP][{agent_type}] {message}");
    agent_client_protocol::util::internal_error(format!("{NO_MODEL_LISTED_SENTINEL}{message}"))
}

/// The message a [`no_model_listed`] error carries.
pub(super) fn no_model_listed_message(err: &agent_client_protocol::Error) -> Option<&str> {
    err.data
        .as_ref()?
        .as_str()?
        .strip_prefix(NO_MODEL_LISTED_SENTINEL)
}

/// The error for a session that doesn't run on what its launch says it does
/// (`AcpDialect::source_refusal`): the connection ends with it, since the next
/// message would go to another provider, with another key.
pub(super) fn source_not_in_effect(
    agent_type: AgentType,
    message: &str,
) -> agent_client_protocol::Error {
    tracing::warn!(target: "codeg_lib::acp::connection", "[ACP][{agent_type}] {message}");
    agent_client_protocol::util::internal_error(format!(
        "{SOURCE_NOT_IN_EFFECT_SENTINEL}{message}"
    ))
}

/// A failure to open a session as [`source_not_in_effect`], when the dialect
/// says the launch's source is why; any other error as it came.
pub(super) async fn tag_source_not_in_effect(
    err: agent_client_protocol::Error,
    agent_type: AgentType,
    state: &Arc<RwLock<SessionState>>,
) -> agent_client_protocol::Error {
    let refusal = crate::acp::dialect::dialect_for(agent_type)
        .source_refusal(&*state.read().await, Err(&err));
    match refusal {
        Some(message) => source_not_in_effect(agent_type, &message),
        None => err,
    }
}

/// The message a [`source_not_in_effect`] error carries.
pub(super) fn source_not_in_effect_message(err: &agent_client_protocol::Error) -> Option<&str> {
    err.data
        .as_ref()?
        .as_str()?
        .strip_prefix(SOURCE_NOT_IN_EFFECT_SENTINEL)
}

/// An agent's refusal to open a session in a folder it does not trust (the
/// dialect's [`crate::acp::dialect::OpenFailure::WorkspaceUntrusted`]: Cursor's
/// trust gate), carried out of the typed inner future on
/// [`CURSOR_UNTRUSTED_SENTINEL`]. Neither the session-load banner (the session
/// is fine) nor a `session/new` fallback (it is refused the same way) is the
/// answer: the folder has to be trusted.
pub(super) fn tag_cursor_workspace_untrusted(
    err: &agent_client_protocol::Error,
    agent_type: AgentType,
) -> Option<agent_client_protocol::Error> {
    let Some(crate::acp::dialect::OpenFailure::WorkspaceUntrusted { path }) =
        crate::acp::dialect::dialect_for(agent_type).session_open_failure(err)
    else {
        return None;
    };
    tracing::warn!(target: "codeg_lib::acp::connection", "[ACP][{agent_type}] the agent does not trust {path}; not opening a session there: {err}");
    Some(agent_client_protocol::util::internal_error(format!(
        "{CURSOR_UNTRUSTED_SENTINEL}{path}"
    )))
}

/// The folder a [`tag_cursor_workspace_untrusted`] error carries.
pub(super) fn cursor_untrusted_path(err: &agent_client_protocol::Error) -> Option<&str> {
    err.data
        .as_ref()?
        .as_str()?
        .strip_prefix(CURSOR_UNTRUSTED_SENTINEL)
}

/// Classify a `session/new` failure, or a `session/load` one that needs a
/// sign-in, while its typed code is still readable.
///
/// `authRequired` and an untrusted Cursor folder are checked first and return
/// on their own: each is a diagnosis, where the MCP tag below is only a hint,
/// and running both would leave a message carrying two markers and the weaker
/// reading.
///
/// A launch `on_provider` has nothing to sign in to, so its `authRequired`
/// stays for the dialect to read ([`tag_source_not_in_effect`]).
pub(super) fn tag_new_session_failure(
    err: agent_client_protocol::Error,
    agent_type: AgentType,
    mcp_servers: &[McpServer],
    on_provider: bool,
) -> agent_client_protocol::Error {
    if let Some(tagged) = tag_cursor_workspace_untrusted(&err, agent_type) {
        return tagged;
    }
    if is_auth_required(&err) {
        if on_provider {
            return err;
        }
        tracing::warn!(target: "codeg_lib::acp::connection", "[ACP][{agent_type}] no session opened, authRequired: {err}");
        return agent_client_protocol::util::internal_error(format!("{err}{AUTH_REQUIRED_SENTINEL}"));
    }
    tag_mcp_suspect(err, agent_type, mcp_servers)
}

fn is_auth_required(err: &agent_client_protocol::Error) -> bool {
    matches!(err.code, agent_client_protocol::schema::v1::ErrorCode::AuthRequired)
}

/// Whether a rejected prompt asks for a sign-in to the agent. A model
/// provider's refusal of the key of its source (`provider`) comes as the same
/// error, and there is nothing to sign in to.
pub(super) fn asks_to_sign_in(
    err: &agent_client_protocol::Error,
    provider: Option<&LaunchProvider>,
) -> bool {
    is_auth_required(err) && provider.is_none()
}

/// A rejected prompt, which `failure` stands for, as the user reads it: in the
/// agent's words ([`agent_error_text`]), with whose key it was where that was
/// refused.
pub(super) fn rejection_text(
    err: &agent_client_protocol::Error,
    failure: &Failure,
    agent_type: AgentType,
    provider: Option<&LaunchProvider>,
) -> String {
    match provider.filter(|_| failure.class == FailureClass::Auth) {
        Some(provider) => provider.key_refused(agent_type, &failure.message),
        None => agent_error_text(err),
    }
}

/// Mark a `session/new` failure as possibly caused by the MCP servers codeg put
/// on the wire.
///
/// Restricted to custom agents on purpose. A built-in's `supports_mcp` is a
/// repository constant already verified against the real agent, so blaming MCP
/// there would send the user chasing a switch that isn't wrong (and that they
/// cannot flip). A custom agent's is a user declaration about a binary codeg
/// knows nothing about — the case this hint is for. An empty list rules MCP out
/// entirely, since then nothing was forwarded to reject.
pub(super) fn tag_mcp_suspect(
    err: agent_client_protocol::Error,
    agent_type: AgentType,
    mcp_servers: &[McpServer],
) -> agent_client_protocol::Error {
    if mcp_servers.is_empty() || !matches!(agent_type, AgentType::Custom(_)) {
        return err;
    }
    // Also log it. The coded error reaches the desktop webview through the
    // global `acp://event` emit, but a web/remote client that has not attached
    // yet never sees it — the connection is removed from the manager map as
    // soon as this task unwinds, so there is no state left to snapshot. That
    // loss is not specific to this hint (it costs `initialize_timeout`,
    // `spawn_failed` and every protocol error just the same), and repairing it
    // means changing how long terminal connections are retained. Until then the
    // log is the one channel that survives on every transport.
    tracing::warn!(target: "codeg_lib::acp::connection", 
        "[ACP][{}] session/new failed with {} MCP server(s) attached; if this agent \
         does not accept MCP, turn off \"MCP support\" for it in settings: {}",
        agent_type,
        mcp_servers.len(),
        err
    );
    agent_client_protocol::util::internal_error(format!("{err}{MCP_SUSPECT_SENTINEL}"))
}

/// Stable `AcpEvent::Error` codes for the recoverable failures, so the
/// frontend can localize them and treat each as what it is (see
/// `lib/acp-error-presentation.ts`): the verdict on something the user just
/// did — a mode, option or goal change, an attached image — is a notification
/// and nothing more, not the session's standing error until the next prompt;
/// and a session restored as a NEW one is a warning, not an error.
/// The English `message` is unchanged: it stays the fallback for a client that
/// doesn't know the code, and it is what the chat channels forward.
pub(super) const SESSION_LOAD_FALLBACK_ERROR_CODE: &str = "session_load_fallback";
pub(super) const SET_MODE_FAILED_ERROR_CODE: &str = "set_mode_failed";
pub(super) const SET_CONFIG_OPTION_FAILED_ERROR_CODE: &str = "set_config_option_failed";
pub(crate) const GOAL_CONTROL_FAILED_ERROR_CODE: &str = "goal_control_failed";

/// Whether an error's `code` says that a change of mode or option was refused:
/// nothing about the turn that runs, if one does.
pub fn is_setter_failure(code: Option<&str>) -> bool {
    matches!(
        code,
        Some(SET_MODE_FAILED_ERROR_CODE | SET_CONFIG_OPTION_FAILED_ERROR_CODE)
    )
}
/// Accompanies a grok FAILED compaction card (see `compaction_failure_error`).
/// The frontend draws nothing for it — the card already shows the failure.
pub(super) const COMPACTION_FAILED_ERROR_CODE: &str = "compaction_failed";

/// The codeg error a failed connection ends with: the sentinel an inner step
/// tagged the ACP error with picks the kind (and never reaches the user);
/// anything untagged is a protocol error.
pub(super) fn connection_failure(err: agent_client_protocol::Error) -> AcpError {
    if let Some(path) = cursor_untrusted_path(&err) {
        return AcpError::CursorWorkspaceTrustRequired {
            path: path.to_string(),
        };
    }
    if let Some(message) = source_not_in_effect_message(&err) {
        return AcpError::SourceNotInEffect(message.to_string());
    }
    if let Some(message) = no_model_listed_message(&err) {
        return AcpError::NoModelListed(message.to_string());
    }
    let raw = err.to_string();
    if raw.contains(INIT_TIMEOUT_SENTINEL) {
        AcpError::InitializeTimeout
    } else if raw.contains(AUTH_REQUIRED_SENTINEL) {
        AcpError::agent_auth_required(raw.replace(AUTH_REQUIRED_SENTINEL, ""))
    } else if raw.contains(MCP_SUSPECT_SENTINEL) {
        // Strip the marker so the user sees the agent's own words, then
        // let the frontend append the `supports_mcp` suggestion.
        AcpError::mcp_rejected(raw.replace(MCP_SUSPECT_SENTINEL, ""))
    } else {
        AcpError::protocol(agent_error_text(&err))
    }
}

/// Classify a `session/load` failure into a stable frontend `code` when the
/// historical session cannot be restored — either the agent has no record of
/// it (`ResourceNotFound`, -32002) or the agent process/session died mid-load.
/// Claude 0.58.1 surfaces the latter as a -32603 Internal error whose message
/// contains "process exited with code N" (its `getOrCreateSession` only maps
/// "Query closed…"/"No conversation found…" to `ResourceNotFound`), so the
/// crash/ended family is matched on the wire message. Both codes route to the
/// same `SessionLoadFailed` banner (Reload / New conversation) instead of a raw
/// protocol error.
///
/// A third case is archived rather than lost: `codex archive <id>` parks a
/// rollout, and a later `session/load` answers -32603 with a body naming both
/// the session and the command that brings it back. That one is a *recoverable*
/// state, so it earns its own code — the banner can name the fix — but it takes
/// the same banner rather than the silent `session/new` fallback, which would
/// orphan a history the user is one command away from restoring.
///
/// Returns `None` for failures that must keep the existing behavior:
/// "Method not found" (agent lacks resume → silent `session/new` fallback),
/// "Authentication required" (the connection ends with it, as after a refused
/// `session/new`), and any other error (emit "starting new" then fall through
/// to `session/new`).
pub(super) fn classify_session_load_failure(
    code: agent_client_protocol::schema::v1::ErrorCode,
    message: &str,
) -> Option<&'static str> {
    if matches!(code, agent_client_protocol::schema::v1::ErrorCode::ResourceNotFound) {
        return Some("resource_not_found");
    }
    // codex-acp on an archived rollout: the -32603 body reads
    // "session <id> is archived. Run `codex unarchive <id>` …". Matched on the
    // wire message for the same reason as the family below — the code is a
    // generic Internal error. Checked BEFORE that family so the more specific
    // (and recoverable) verdict wins if a body ever carries both signals.
    if message.contains("is archived") {
        return Some("session_archived");
    }
    // codex holds a per-thread writer lock for as long as an app-server has the
    // thread loaded. Two holders reach this arm:
    //  * another Codex client — the Codex app, the CLI or an IDE extension —
    //    with the same session open (its lock can outlive the closed tab until
    //    that process unloads the thread);
    //  * codeg itself, for about a minute after a fork: `session/fork`
    //    never releases the PARENT's lock (codex-acp 1.8.0–2.1.x unsubscribe
    //    only the child, `threadUnsubscribe({threadId: response.thread.id})`,
    //    and 2.2.0 keeps the child subscribed too), so the sibling row codeg
    //    creates to keep the pre-fork history hits the lock until the forking
    //    connection lets the parent go. It closes the parent right after the
    //    step that resumes the child (`close_forked_parent`), and the
    //    app-server unloads it `thread_unload_delay_secs` later (codex
    //    0.164's own default is 30 min).
    // codex-acp ≤2.0.x passes codex's raw "thread <id> already has an active
    // writer" through as a -32603 `data.details`; 2.1.0 (#564) answers -32600
    // with `data.reason: "thread_active_writer"`, which
    // [`classify_session_load_error`] reads before this text — and keeps the
    // raw text in `details`, so this match still holds for both.
    //
    // Nothing is lost and nothing is broken: the session is busy, not gone. That
    // is why it must never fall through to `session/new` — doing so rebinds that
    // row to a fresh empty session and destroys the only pointer to the history
    // it exists to preserve. Releasing the other holder frees the lock, and the
    // banner's Reload then opens the session (verified live on both versions:
    // a load answered while another adapter process held the thread succeeds
    // once that process exits).
    if message.contains("already has an active writer") {
        return Some("session_busy");
    }
    // Kimi Code 2.3.0 hands a session to one process at a time. The holder
    // writes `<KIMI_CODE_HOME>/locks/sessions/<id>.lock` (pid, host, start
    // time) when it opens the session or starts a turn, and gives it up 3 s
    // after it goes idle; a lock whose process is gone is taken over (from
    // 2.8.0 so is one recorded under another hostname). Opening
    // the session from another process meanwhile, by `session/load` or
    // `session/resume`, answers -32603 with Kimi's sentence in
    // `data.details`. 2.3.0 says "This session is in use by another Kimi Code
    // process. Stop the session in that process or exit it, then try again."
    // From 2.3.1 the holder also records its client's name in the lock file,
    // and the sentence names it: "This session is in use by another Kimi Code
    // CLI instance. Stop the session in that instance or exit it, then try
    // again." (`kimi acp` and the TUI say "Kimi Code CLI", `kimi web` "Kimi
    // Code Web", the desktop and VS Code clients their own names); a holder
    // that records no name still gets the 2.3.0 sentence. So the match is the
    // stem both share. codex's own busy sentence ("This Codex session is in
    // use by another Codex client") does not contain it and is caught above.
    // From 2.12.0 the sentence is the error's message, under -32600 with
    // `data.code: "session.occupied"`.
    // The holder is another Kimi process on the same home, such as the user's
    // `kimi` or `kimi web`, or another codeg. Busy for the same reason as
    // codex's writer lock: the session is intact, and the `session/new`
    // fallback would rebind the row to an empty one.
    if message.contains("This session is in use by another") {
        return Some("session_busy");
    }
    if codex_thread_provider_refused(message) {
        return Some("provider_mismatch");
    }
    if SESSION_GONE_MARKERS.iter().any(|s| message.contains(s)) {
        return Some("session_unavailable");
    }
    None
}

/// The agent's own words for an error: `data.details` (where codex-acp and the
/// ACP SDK put the text of an internal error), when it is a non-blank string.
pub(super) fn error_details_text(e: &agent_client_protocol::Error) -> Option<String> {
    e.data
        .as_ref()?
        .get("details")?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Whether codex refused to open a thread because the model provider it was
/// started with is not the one codex is configured with now.
///
/// codex 0.166 (openai/codex#57840, shipped with codex-acp 2.6.0) keeps a
/// thread bound to its provider: `thread/resume` and every later input fail
/// until the configured provider is that one again. codeg's own Codex settings
/// switch the root `model_provider` between `openai` (the ChatGPT login) and
/// `codeg` (a custom endpoint), so every conversation started on the other side
/// meets this. codex types the refusal as `ModelProviderError` in the JSON-RPC
/// `data`, but codex-acp passes `thread/resume` errors on as a bare -32603 with
/// only the text in `data.details`, so the text is all there is to match. These
/// are the four `Display` sentences of `ModelProviderError` (rust-v0.166.0):
///
/// * "This chat uses {p}, but your current provider is {q}. Switch to {p} to continue."
/// * "This chat uses model provider “{p}”, which is no longer configured. …"
/// * "This chat uses model provider “{p}”, but your organization requires “{q}”. …"
/// * "This chat’s model provider settings no longer match your organization’s
///   requirements. …"
///
/// codex 0.170 (codex-acp 2.8.0) refuses the resume itself earlier, while it
/// loads the thread's config, in a sentence of its own wrapped in the config
/// error ([`CODEX_PROVIDER_CHANGE_REFUSAL`]); the four above stay in the
/// binary for the other paths.
///
/// The session is intact: switching the provider back opens it, which is why
/// this must not fall through to `session/new`. That would rebind the row to an
/// empty session on the new provider and drop the only pointer to the history.
pub(super) fn codex_thread_provider_refused(message: &str) -> bool {
    (message.contains("This chat uses ")
        && (message.contains(", but your current provider is ")
            || message.contains("which is no longer configured")
            || message.contains("but your organization requires")))
        || message.contains("This chat\u{2019}s model provider settings no longer match")
        || message.contains(CODEX_PROVIDER_CHANGE_REFUSAL)
}

/// The start of codex 0.170's resume refusal (`app-server/src/config_manager.rs`),
/// which codex-acp 2.8.0 hands on in `data.details` as
///
/// "failed to load configuration: Cannot change this thread's model provider
/// from `fake` to `fake2` on resume.\n\nCheck /…/.codex and project .codex
/// directories, especially their config.toml files, or any CODEX_CONFIG
/// override."
///
/// (measured live: a thread made on provider `fake`, reopened after
/// config.toml moved to `fake2`, by `session/load` and `session/resume` alike).
pub(super) const CODEX_PROVIDER_CHANGE_REFUSAL: &str = "Cannot change this thread's model provider from ";

/// The words the `provider_mismatch` banner quotes: codex's sentence naming
/// both providers. codex 0.170 wraps it in a config-load error whose advice
/// (check config.toml and `CODEX_CONFIG`) points away from the fix the banner
/// gives (switch the provider back in codeg's settings), so only the sentence
/// is kept; the 0.166 sentences are the whole `details` already.
pub(super) fn codex_provider_refusal_text(details: &str) -> &str {
    let Some(start) = details.find(CODEX_PROVIDER_CHANGE_REFUSAL) else {
        return details;
    };
    let sentence = &details[start..];
    match sentence.find(" on resume.") {
        Some(end) => &sentence[..end + " on resume.".len()],
        None => sentence.lines().next().unwrap_or(sentence),
    }
}

/// [`classify_session_load_failure`] for the error itself: the structured
/// signals in `data` first, then the code and the rendered message.
///
/// codex-acp 2.1.0 (#564) answers a `session/load` / `session/resume` of a
/// thread another app-server holds with
/// `{code: -32600, message: "Invalid request: This Codex session is in use by
/// another Codex client …", data: {reason: "thread_active_writer", threadId,
/// details: "<codex's raw message>"}}`, and documents `reason` as the stable
/// way to recognise it "without parsing the message". `details` is codex's
/// own wording, which has no such promise, so the message match in
/// [`classify_session_load_failure`] stays only as the fallback for older
/// adapters (≤2.0.x send `details` alone, under -32603).
pub(super) fn classify_session_load_error(e: &agent_client_protocol::Error) -> Option<&'static str> {
    let reason = e
        .data
        .as_ref()
        .and_then(|data| data.get("reason"))
        .and_then(serde_json::Value::as_str);
    if reason == Some("thread_active_writer") {
        return Some("session_busy");
    }
    // codex-acp 2.14.0 (#859) types codex's refusal to open a thread on another
    // model provider: -32600, `data.reason` one of these three, the chat's
    // provider in `data.modelProvider`, and codex's own text, still matched by
    // [`codex_thread_provider_refused`] for older adapters, in `data.details`.
    if matches!(
        reason,
        Some(
            "model_provider_mismatch"
                | "model_provider_not_configured"
                | "model_provider_policy_conflict"
        )
    ) {
        return Some("provider_mismatch");
    }
    // claude-agent-acp 0.100.0 (#1508): two of the reasons Claude Code gives
    // for not starting belong to the session, not to the machine, so a
    // `session/new` would open and leave the history behind.
    //  * `session_held_by_background`: the session runs as a Claude Code
    //    background job (`claude agents` lists it). Busy, not gone, as with
    //    codex's writer lock: it opens once that job stops.
    //  * `worktree_resume_refused` / `worktree_unverified`: the session is
    //    bound to a git worktree Claude Code could not verify, or will not
    //    enter. The CLI keeps or clears the binding itself, and its message
    //    says whether opening it again can work.
    // Up to 0.99.x both reached codeg as "Claude Code process exited with code
    // 1. stderr: …", which `SESSION_GONE_MARKERS` reads as unavailable. From
    // 0.100.0 the message is the CLI's own sentence, which names no marker.
    // The other reasons are about the machine; see `claude_refused_to_start`.
    match claude_startup_failure_reason(e) {
        Some("session_held_by_background") => return Some("session_busy"),
        Some("worktree_resume_refused" | "worktree_unverified") => {
            return Some("session_unavailable")
        }
        _ => {}
    }
    // codex-acp 2.2: the app-server died under the open (see
    // [`codex_app_server_lost`]). Never the `session/new` fallback, whether or
    // not the adapter will restart it. Up to 2.1.x a dead app-server took the
    // connection with it, so that `session/new` failed as well; from 2.2.0 the
    // adapter restarts the app-server for the next request, and the
    // `session/new` SUCCEEDS — rebinding the row to a fresh empty session and
    // orphaning the history the row exists for. Measured live on 2.2.1 with
    // the app-server killed during each open: resume and load both answer
    // 1001, and a `session/new` right after them opens. A session whose open
    // crashes the app-server every time (a rollout too large to load, say)
    // would take that path on every reopen. The banner keeps the history, and
    // its Reload opens a new connection, which is also the adapter's own
    // remedy once it refuses ("Restart the agent").
    if codex_app_server_lost(e).is_some() {
        return Some("session_unavailable");
    }
    if codex_restored_permissions_unavailable(e) {
        return Some("permissions_mismatch");
    }
    classify_session_load_failure(e.code, &e.to_string())
}

/// codex-acp 2.16.0 (#890) reopens a thread with the permissions codex stored
/// for it instead of the new-session default, and refuses one whose stored
/// permissions none of the modes it offers now can represent (a managed
/// requirement that removed full access or Auto review since, say): `-32600`,
/// "Invalid request: The saved session permissions do not match an available
/// mode.", no `data`. The thread is intact, so this is a banner and never the
/// `session/new` fallback, which would rebind the row to an empty session. The
/// remedy is the one the adapter documents: a mode named up front
/// (`INITIAL_AGENT_MODE` in the custom agent's env), which wins over the stored
/// permissions.
///
/// 2.16.1 (#903) drops "saved" from the sentence ("The session permissions do
/// not match an available mode."), because a new session now keeps the
/// permissions Codex resolves for the workspace too and can be refused the
/// same way, so the match is on the words both versions share.
pub(super) fn codex_restored_permissions_unavailable(e: &agent_client_protocol::Error) -> bool {
    e.message
        .contains("session permissions do not match an available mode")
}

/// Why Claude Code refused to start, as claude-agent-acp 0.100.0 (#1508)
/// answers a request that starts it: `data.startupFailureReason`, one of the
/// CLI's `SDKStartupFailureReason` values (`proxy_invalid`, `cli_version_too_old`,
/// `session_held_by_background`, …). The adapter makes the CLI's own sentence
/// the error's message (`Internal error: Invalid proxy URL in HTTPS_PROXY: …
/// Fix or unset HTTPS_PROXY and restart Claude Code.`) and picks the code from
/// the reason: `authRequired` for the three a new sign-in fixes
/// (`gateway_signin_required`, `org_pin_mismatch`, `org_config_refused`),
/// `invalidParams` for `cwd_unavailable`, `internalError` for the rest. `None`
/// for any other error, and for older adapters, which report the same refusal
/// as "Claude Code process exited with code 1. stderr: …" in `data.details`.
pub(super) fn claude_startup_failure_reason(e: &agent_client_protocol::Error) -> Option<&str> {
    e.data
        .as_ref()?
        .get("startupFailureReason")?
        .as_str()
        .filter(|reason| !reason.is_empty())
}

/// Whether claude-agent-acp 0.114.0 (#1719) refused to start a session because
/// Claude Code skipped a settings file it could not use: one that is not JSON,
/// or fails the CLI's validation (`permissions.deny: Expected array, but
/// received string`). Before, the CLI ran without that file's permission
/// rules, sandbox settings and hooks, and nothing said so. The adapter reads
/// the list from the `get_settings` answer of every start and refuses with
/// `-32603`, the message naming each file and what is wrong with it, and
/// `data.settingsErrors` holding the CLI's entries (`{file, path, message}`).
/// No `startupFailureReason` comes with it. Measured on `session/new`,
/// `session/load` and `session/resume`, a broken `~/.claude/settings.json`
/// refusing all three alike.
pub(super) fn claude_skipped_settings(e: &agent_client_protocol::Error) -> bool {
    e.data
        .as_ref()
        .and_then(|data| data.get("settingsErrors"))
        .and_then(serde_json::Value::as_array)
        .is_some_and(|errors| !errors.is_empty())
}

/// Whether a failed `session/load` (or `session/resume`) is Claude Code
/// refusing to start for a reason of the machine it runs on: a proxy setting
/// that is no URL, managed settings or an organization policy it cannot apply,
/// a CLI below the required version, an unusable temp directory, a required
/// sandbox that cannot run, a settings file it skipped
/// ([`claude_skipped_settings`]), the native binary the SDK cannot find
/// ([`claude_native_binary_missing`]), …. Those refuse every session the same
/// way, so the `session/new` fallback would only announce a fresh start and
/// fail as well, while the session itself is fine. The reasons of the session
/// ([`classify_session_load_error`]) and those a sign-in fixes (`authRequired`,
/// which keeps the ladder's own handling) are not this.
pub(super) fn claude_refused_to_start(e: &agent_client_protocol::Error) -> bool {
    if matches!(
        e.code,
        agent_client_protocol::schema::v1::ErrorCode::AuthRequired
    ) {
        return false;
    }
    claude_executable_too_old(e)
        || claude_native_binary_missing(e)
        || ((claude_startup_failure_reason(e).is_some() || claude_skipped_settings(e))
            && classify_session_load_error(e).is_none())
}

/// Whether claude-agent-acp 0.114.0 (#1741) refused a start because the CLI
/// that `CLAUDE_CODE_EXECUTABLE` names is too old for MCP servers (before
/// 2.1.326) or settings (before 2.1.328; 0.118.0 lowers that to 2.1.327) over
/// stdin, which it now uses for every CLI. codeg passes that variable through
/// from the agent's env and gives every Claude session MCP servers, so such a
/// CLI fails every start. The adapter's message says what to do ("Update it to
/// 2.1.328 or newer, or unset CLAUDE_CODE_EXECUTABLE …", 2.1.327 from 0.118.0);
/// only its fixed parts are matched, so either release's reads the same.
/// `data.details` holds the CLI's own
/// failure, which for settings starts "Claude Code process exited …" — a
/// session-gone marker of [`classify_session_load_failure`]. So this
/// is checked ahead of that classification: it is the machine, not the
/// session, and the Reload banner would drop the advice.
pub(super) fn claude_executable_too_old(e: &agent_client_protocol::Error) -> bool {
    e.message
        .contains("The Claude Code that CLAUDE_CODE_EXECUTABLE names (")
        && e.message.contains(") is too old")
}

/// The two sentences the Claude Code SDK uses for "the CLI binary is not
/// there", which the adapter passes on to codeg.
pub(super) const CLAUDE_NATIVE_BINARY_MISSING_MARKERS: &[&str] = &[
    // `installedClaudeCliPath` (`claude-agent-acp/dist/claude-cli.js`): the
    // per-platform `@anthropic-ai/claude-agent-sdk-<platform>-<arch>` package
    // (416 MB, an `optionalDependency`) the SDK runs the CLI out of.
    "Claude native binary not found",
    // `bundledClaudeCliPath`: the CLI copy inside the SDK's own vendor folder.
    "The Claude CLI is missing",
];

/// Whether Claude Code refused to start because the binary its SDK dependency
/// carries is not on disk (issue #1446), which fails every session on this
/// machine the same way.
///
/// claude-agent-acp runs the Claude Code binary that
/// `@anthropic-ai/claude-agent-sdk` resolves from its own folder — either the
/// per-platform `@anthropic-ai/claude-agent-sdk-<platform>-<arch>` optional
/// package or the copy the SDK vendors — and says so plainly when neither
/// exists: "Claude native binary not found for <platform>-<arch>." or
/// "The Claude CLI is missing: expected <path>.". npm can leave both missing
/// while answering 0: an `optionalDependency` it cannot fetch (a `.npmrc` with
/// `omit=optional`, an `npm_config_omit` in the environment, a mirror without
/// the 416 MB platform package) is a skip, not a failure. So an install that
/// "succeeded" can still have no CLI behind it.
///
/// Only a custom agent runs claude-agent-acp; Claude Code itself runs on its
/// native driver.
///
/// The sentence reaches codeg in the message (the adapter makes the SDK's
/// error the message of a -32603) or in `data.details` (when it wraps the
/// CLI's own failure), so both are read.
pub(super) fn claude_native_binary_missing(e: &agent_client_protocol::Error) -> bool {
    let details = error_details_text(e);
    CLAUDE_NATIVE_BINARY_MISSING_MARKERS.iter().any(|&marker| {
        e.message.contains(marker)
            || details
                .as_deref()
                .is_some_and(|details| details.contains(marker))
    })
}

/// An agent's error as the user reads it: its `Display`, the message followed
/// by `data` as JSON, except that a `data` holding nothing but Claude Code's
/// startup-failure reason, or nothing but the settings files it skipped, is
/// left out. Either is the machine-readable twin of the message, which already
/// says it (see [`claude_startup_failure_reason`], [`claude_skipped_settings`]),
/// so it would only add `{"startupFailureReason": "proxy_invalid"}`, or each
/// file's path and fault a second time, under the advice.
pub fn agent_error_text(e: &agent_client_protocol::Error) -> String {
    // `_meta` is the protocol's slot for extension data, not words for the
    // user. Qoder 1.1.104 puts the session's credit tally there
    // (`_meta.quota: {total_credits, credits_by_model}`) on every
    // `session/prompt` rejection once the session has spent credits; the
    // rest of `data` is shown as before. Nor is the `qoder` object 1.2.7 adds
    // (`{error_code, error_message}`), the machine-readable twin of the message,
    // or the `error_surface` Hermes 1.1.3 adds to a failed turn (`{layer, code,
    // retryable, provider, …}`): the reply already says what went wrong.
    let for_programs = |key: &str, value: &serde_json::Value| {
        key == "_meta" || (matches!(key, "qoder" | "error_surface") && value.is_object())
    };
    if let Some(data) = e
        .data
        .as_ref()
        .and_then(serde_json::Value::as_object)
        .filter(|data| data.iter().any(|(key, value)| for_programs(key, value)))
    {
        let mut rest = data.clone();
        rest.retain(|key, value| !for_programs(key, value));
        let mut shown = e.clone();
        shown.data = (!rest.is_empty()).then_some(serde_json::Value::Object(rest));
        return agent_error_text(&shown);
    }
    let reason_only = e
        .data
        .as_ref()
        .and_then(serde_json::Value::as_object)
        .is_some_and(|data| data.len() == 1)
        && (claude_startup_failure_reason(e).is_some() || claude_skipped_settings(e));
    if reason_only && !e.message.is_empty() {
        e.message.clone()
    } else {
        e.to_string()
    }
}

/// codex-acp 2.2's word that the Codex app-server behind the adapter died:
/// JSON-RPC code 1001 with `data: {exitCode, signal, restartable,
/// retryAfterMs?}` (`app-server-recovery/AppServerExit.ts`). `Some` carries
/// `restartable`; `None` is any other error.
///
/// From 2.2.0 the adapter supervises the app-server for every client, not only
/// for the session-index ones: a crash no longer ends the connection, and the
/// next request starts a new app-server and reopens the session on it. A turn
/// running at the crash settles at once (`end_turn` with a `connection`
/// `sessionFailure`, its open tool calls failed, its permission requests
/// withdrawn by `$/cancel_request`), which codeg's existing consumers already
/// render. What reaches a REQUEST is this error, two ways:
///  - `restartable: true` — "The Codex app-server was killed by SIGKILL, which
///    usually means it ran out of memory. The agent starts it again on the
///    next request." Only that request failed.
///  - `restartable: false` — the session cannot come back on this connection:
///    it never reached disk and the restart lost it ("Session <id> had no
///    messages yet and was lost when the Codex app-server restarted. Start a
///    new session.", #604), the crash-loop guard stopped restarting ("crashed
///    5 times in the last 5 min … Restart the agent, or try again in 5 min."),
///    or the thread is refused because opening it crashed the app-server twice
///    (`retryAfterMs` says for how long).
///
/// Every message above was captured live over stdio (2.2.1, the app-server
/// SIGKILLed), bar the refused thread, which is read from the source.
pub(super) fn codex_app_server_lost(e: &agent_client_protocol::Error) -> Option<bool> {
    if !matches!(
        e.code,
        agent_client_protocol::schema::v1::ErrorCode::Other(1001)
    ) {
        return None;
    }
    e.data.as_ref()?.get("restartable")?.as_bool()
}

/// Wire-message markers for "the session behind this request no longer exists"
/// (claude-agent-acp 0.58.1):
///  - "process exited" → "Claude Code process exited with code 1", "The Claude
///    Agent process exited unexpectedly…"
///  - "session has ended" → SESSION_ENDED_MESSAGE
///  - "Session not found" → a plain Error rethrown as an Internal error
///
/// Matched on the message because the code that carries them is a generic
/// -32603. Shared by the two places that must agree on the verdict:
/// [`classify_session_load_failure`] (a `session/load` that can't be retried)
/// and [`prompt_rejection_is_terminal`] (a `session/prompt` rejection that no
/// later prompt on this connection could survive either).
pub(super) const SESSION_GONE_MARKERS: &[&str] =
    &["process exited", "session has ended", "Session not found"];

/// Whether a `session/prompt` rejection means the CONNECTION is dead, or only
/// this turn.
///
/// This is the difference between the two exits in the prompt-response arm of
/// [`run_conversation_loop`]: `true` propagates the error, which unwinds
/// `run_connection` into a terminal `Error` → `Disconnected` (and the lifecycle
/// worker flips the conversation row to `Cancelled`); `false` ends the TURN and
/// leaves the session addressable, so the composer stays usable and the next
/// prompt just works.
///
/// Turn-scoped is the DEFAULT, because an agent that answered at all is an
/// agent that is still there. Every ACP agent codeg drives rejects some prompts
/// it is perfectly healthy to keep talking to: qwen-code answers -32603
/// `Slash command not supported in ACP integration: …` for a `/mcp` its ACP
/// surface doesn't implement (issue #797) and keeps the session in its map;
/// opencode wraps any provider-side turn error (rate limit, quota, invalid
/// request) into -32603 (an exhausted quota into -32003 since 2.6.7) and its
/// very next prompt ends with `end_turn` (issue #659). Tearing the agent down
/// for those is pure self-harm — the user waits out a full respawn for a turn
/// that merely failed.
///
/// Only six families stay terminal:
///  - `ResourceNotFound` — the agent has no record of the session id codeg
///    just prompted on, so the handle this connection holds is void.
///  - [`kimi_session_stale`] — Kimi Code's word that another process wrote the
///    session after this connection opened it. Every later prompt here fails
///    the same way, and the remedy Kimi names ("Close and reopen the
///    session") takes a new connection.
///  - [`codebuddy_session_reset`] — CodeBuddy's word that a `/new` or `/clear`
///    moved this connection off the session. Every later prompt here fails the
///    same way.
///  - [`SESSION_GONE_MARKERS`] — the agent answered to say its session or
///    process is gone. Keeping the connection would leave an entry whose every
///    future prompt fails the same way.
///  - [`codex_app_server_lost`] with `restartable: false` — codex-acp 2.2's
///    word that this session cannot come back on this connection (lost before
///    it reached disk, the crash-loop guard, a refused thread). Every later
///    prompt fails the same way, and the remedies the adapter names ("Start a
///    new session", "Restart the agent") both take a new connection. A
///    restartable loss stays turn-scoped: the next prompt restarts the
///    app-server and goes through.
///  - [`lost_the_connection`] — the ACP runtime's own word that no answer can
///    arrive at all: the transport, not the turn, is what died.
///
/// `AuthRequired` short-circuits ahead of all of them: it was unconditionally
/// turn-scoped before this classifier existed, and the message checks below
/// read an agent-controlled string (`Display` renders `data` too), so without
/// the early return a sign-out prompt that happened to quote one of the markers
/// would start tearing connections down.
pub(super) fn prompt_rejection_is_terminal(e: &agent_client_protocol::Error) -> bool {
    if matches!(e.code, agent_client_protocol::schema::v1::ErrorCode::AuthRequired) {
        return false;
    }
    if matches!(e.code, agent_client_protocol::schema::v1::ErrorCode::ResourceNotFound) {
        return true;
    }
    if kimi_session_stale(e) || codebuddy_session_reset(e) {
        return true;
    }
    if codex_app_server_lost(e) == Some(false) {
        return true;
    }
    if lost_the_connection(e) {
        return true;
    }
    let text = e.to_string();
    SESSION_GONE_MARKERS.iter().any(|s| text.contains(s))
}

/// Kimi Code 2.3.0's refusal of a prompt on a session another process wrote
/// since this connection opened it: -32600 with `data.code: "session.stale"`
/// and "Session was updated by another client. Close and reopen the session,
/// then retry." (the same body through 2.4.0). Its error table marks the code
/// not retryable, and every later prompt on the connection answers the same,
/// while a new process loads the session with the other process's turns and
/// prompts normally. The writer is whoever held the session lock in between
/// (see [`classify_session_load_failure`]). Read from the structured code,
/// which is Kimi's own error vocabulary, rather than from the sentence.
///
/// The lock's other prompt-time refusal, `session.occupied` (the other process
/// holds the session right now), is retryable and stays turn-scoped.
pub(super) fn kimi_session_stale(e: &agent_client_protocol::Error) -> bool {
    e.data
        .as_ref()
        .and_then(|data| data.get("code"))
        .and_then(serde_json::Value::as_str)
        == Some("session.stale")
}

/// CodeBuddy's refusal of a prompt on a session its `/new` or `/clear` left
/// behind: -32602 with `data.code: "SESSION_RESET"` and "Session … has been
/// reset (e.g. by /new or /clear) and no longer accepts prompts. …" (since
/// 2.191.5; before, the prompt was never answered). Only that process refuses
/// it: a new one loads the session with its history and prompts normally
/// (measured on 2.191.6; 2.192.0 and 2.193.0 answer the same).
fn codebuddy_session_reset(e: &agent_client_protocol::Error) -> bool {
    e.data
        .as_ref()
        .and_then(|data| data.get("code"))
        .and_then(serde_json::Value::as_str)
        == Some("SESSION_RESET")
}

/// Whether `e` is the runtime saying no answer can arrive on this connection
/// any more.
///
/// It says so two ways. `Incoming transport closed`
/// ([`agent_client_protocol::is_incoming_transport_closed`]) is what every
/// request still in flight gets when the agent's output reaches EOF — it exited
/// or closed stdout — and what a request sent after that gets at once.
/// "response to … never received" is the response channel dropped under
/// `SentRequest::block_task`: the connection's driver itself went away.
pub(super) fn lost_the_connection(e: &agent_client_protocol::Error) -> bool {
    if agent_client_protocol::is_incoming_transport_closed(e) {
        return true;
    }
    // Both halves of the runtime's own sentence, so an agent quoting "never received"
    // about its own upstream doesn't read as a dead transport.
    let text = e.to_string();
    text.contains("response to ") && text.contains("never received")
}

/// How long `run_connection` holds back the error for a connection it has lost
/// — see [`defer_to_connection_report`].
pub(super) const CONNECTION_LOSS_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// Hold a lost-connection error back for [`CONNECTION_LOSS_GRACE`] before
/// `run_connection`'s main future returns it.
///
/// Losing the connection is not the main future's news to break. The
/// connection's own driver is ending too, and it carries the reason: for an
/// agent that died, the exit status and the tail of its stderr, from
/// `agent_process`'s child monitor. `connect_with` returns whichever of the two
/// finishes first, and the main future can hear first — the runtime fails the
/// in-flight request (the handshake, a prompt) as soon as the agent's output
/// reaches EOF, and nothing makes that wait for the monitor to reap the process
/// and collect its stderr. Returning at once would put a bare `Incoming
/// transport closed` where that report belongs. Waiting lets the driver's
/// report win whenever there is one; the wait only runs out on an agent that
/// exited cleanly (or left stderr open behind it), and then this error is all
/// there is.
pub(super) async fn defer_to_connection_report(
    e: agent_client_protocol::Error,
) -> agent_client_protocol::Error {
    tokio::time::sleep(CONNECTION_LOSS_GRACE).await;
    e
}

/// Whether codeg can absorb a "the agent forgot this session" load failure by
/// itself, rather than stopping and asking the user to Reload or start over.
///
/// It can exactly when codeg — not the agent — owns the conversation's history:
/// custom ACP agents, whose turns are recorded to
/// [`crate::acp_transcript`]. There the failure costs nothing visible — the
/// history still renders, and a fresh agent session (linked by
/// `continues_from`) continues the same conversation. Agents whose history is
/// read back out of their own store keep the banner: for them the session
/// really is gone, and silently starting a new one would orphan it.
///
/// `classified` is [`classify_session_load_failure`]'s verdict; `None` (an
/// unexpected failure) is never recovered here — it keeps the existing
/// emit-then-fall-back-to-`session/new` behaviour.
///
/// `session_busy` is excluded outright, for ANY agent. Every other verdict means
/// the session is gone, so opening a fresh one and linking the history forward
/// loses nothing; a busy session is still there, and starting over would replace
/// a live history with an empty session for a lock that clears on its own.
pub(super) fn recovers_load_failure_locally(agent_type: AgentType, classified: Option<&'static str>) -> bool {
    // These leave the session intact, and the banner's Reload opens it once the
    // holder lets go (busy), the provider is switched back (provider_mismatch)
    // or a sandbox mode is set for Codex (permissions_mismatch). Kimi's
    // (session_other_folder) opens in its own folder.
    if matches!(
        classified,
        Some(
            "session_busy" | "provider_mismatch" | "permissions_mismatch" | "session_other_folder"
        )
    ) {
        return false;
    }
    classified.is_some() && transcript_dir_for(agent_type).is_some()
}

/// The raw `sessionFailure` value out of a `_meta.jetbrains.air` envelope —
/// present only when the envelope itself is well-formed (integer
/// `version >= 1`, mirroring the advertisement check the adapters run on
/// codeg's `clientCapabilities._meta.jetbrains.air`). A malformed or
/// future-incompatible envelope yields `None` and the carrier is treated as
/// holding no failure. Records ride TWO carriers with this same envelope: the
/// per-attempt upserts on `session_info_update._meta`, and a turn's terminal
/// failure on the prompt RESPONSE `_meta` (see [`response_session_failure`]).
pub(super) fn air_session_failure(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<&serde_json::Value> {
    let air = meta?.get("jetbrains")?.get("air")?;
    let version = air.get("version").and_then(serde_json::Value::as_i64)?;
    if version < 1 {
        return None;
    }
    air.get("sessionFailure")
}

/// Validate one AIR failure upsert into a [`SessionFailureRecord`].
///
/// `id` (non-blank string) and `revision` (integer >= 1) are HARD
/// requirements — without identity there is nothing to merge
/// deterministically, so a record missing either is dropped (the caller logs
/// it at debug). Everything else is lenient: `category`/`severity` default to
/// `"unknown"`/`"error"` and pass through unrecognized values as plain
/// strings (the frontend falls back per field), `title` may be blank,
/// non-string `actions` entries are skipped. `resolved` starts `false`; the
/// stores flip it (see the type docs).
pub(super) fn parse_session_failure_record(value: &serde_json::Value) -> Option<SessionFailureRecord> {
    let id = value.get("id")?.as_str()?.trim();
    if id.is_empty() {
        return None;
    }
    let revision = value.get("revision")?.as_u64()?;
    if revision < 1 {
        return None;
    }
    let text = |key: &str, default: &str| -> String {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default)
            .to_string()
    };
    let mut record = SessionFailureRecord {
        id: id.to_string(),
        revision,
        category: text("category", "unknown"),
        severity: text("severity", "error"),
        title: text("title", ""),
        details: value
            .get("details")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        actions: value
            .get("actions")
            .and_then(serde_json::Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        resolved: false,
        // codeg's own mark: an adapter's record never carries it.
        echoed_in_reply: false,
        echoed_text: None,
    };
    reclassify_codex_spend_limit(&mut record);
    Some(record)
}

/// The titles codex 0.172 gives a request refused by an API spend limit
/// (`CodexErrorDetails::APISpendLimitExceeded`, one per scope), verbatim.
pub(super) const CODEX_SPEND_LIMIT_TITLES: [&str; 3] = [
    "Your API key has reached its spend limit.",
    "Your API project has reached its spend limit.",
    "Your API organization has reached its spend limit.",
];

/// Put a codex spend-limit failure back among the limits.
///
/// codex 0.172 (codex-acp 2.12.1) reports a provider's
/// `api_key_spend_limit_exceeded` / `project_spend_limit_exceeded` /
/// `organization_spend_limit_exceeded` as three new `codexErrorInfo` values.
/// Until 0.171 the last two were `usageLimitExceeded`, which codex-acp files as
/// `quota_exhausted` (category `limit`, no actions). Its error table does not
/// know the new values, so they fall to `provider_error` (category `service`,
/// action `retry`), and the banner offers a Retry that cannot succeed — codex
/// itself treats the error as final and does not retry it. The record carries
/// only the title, not the code, so the title is what identifies it; once
/// codex-acp maps the codes itself the record arrives as `limit` and this is
/// a no-op. 2.14.0 (#865) does, on the prompt rejection that now carries the
/// record (measured: `limit`, no actions); this stays for an older adapter
/// found on PATH.
pub(super) fn reclassify_codex_spend_limit(record: &mut SessionFailureRecord) {
    if record.category == "service" && CODEX_SPEND_LIMIT_TITLES.contains(&record.title.as_str()) {
        record.category = "limit".to_string();
        record.actions.retain(|action| action != "retry");
    }
}

/// The terminal AIR failure riding on a prompt RESPONSE's `_meta`, if any.
///
/// With `jetbrains.air` negotiated, BOTH adapters deliver a turn's terminal
/// failure ON the prompt response rather than as another
/// `session_info_update`: claude-agent-acp's `failActiveWithSessionFailure`
/// settles the turn with a disguised `end_turn` stop reason and attaches the
/// record here (its own comment calls the response "the canonical AIR
/// carrier" — the update channel only ever carries the per-attempt retry
/// warnings), and codex-acp's `terminalFailurePromptResponse` mirrors the
/// same shape as the catch-up for a record whose update was missed (the
/// strict revision merge de-duplicates when both arrive). Field report
/// 2026-08-15: a mid-turn network drop on claude 0.68.0 published
/// "Reconnecting to Claude, attempt N of 5" warnings via updates, then the
/// `transport_lost` error escalation ONLY here — ignoring this carrier lost
/// the terminal record entirely, so the turn-boundary settle painted the
/// still-dead connection as a recovered warning.
/// The failure an Antigravity turn ended on, as the terminal record an AIR
/// adapter would have put on the prompt response.
///
/// agy 1.5.2 reports a dead executor (the model API refused the account's
/// location, the quota ran out, …) as one ordinary `agent_message_chunk` and
/// ends the turn `end_turn`, so live it read as the model's reply — a reply
/// with no model and no usage, which a reload then drew as a failure. The
/// trajectory holds the typed account (`parsers::antigravity::
/// newest_round_failure`, on disk before the response is sent), worded for the
/// user. As a terminal record it closes the turn with the failure line
/// (taking the place of the chunk that told it — `echoed_in_reply`), and is
/// told once as the turn's failure. A transient one is first ridden out
/// ([`AntigravityRetry`]).
pub(super) fn antigravity_turn_failure(
    session_id: &str,
    round: crate::parsers::antigravity::RoundFailure,
    probe: &TurnOutputProbe,
) -> SessionFailureRecord {
    let crate::parsers::antigravity::RoundFailure {
        position, failure, ..
    } = round;
    let echo = probe.told(&failure);
    SessionFailureRecord {
        // Unique per step of the session: records are kept per connection as
        // revision watermarks, and a fork moves the connection to another
        // session whose positions start over.
        id: format!("antigravity:{session_id}:{position}"),
        revision: 1,
        category: failure.category.to_string(),
        severity: "error".to_string(),
        echoed_in_reply: echo.is_some(),
        echoed_text: echo
            .filter(|echo| *echo != failure.text)
            .map(str::to_string),
        title: failure.text,
        details: None,
        actions: Vec::new(),
        resolved: false,
    }
}

/// The terminal AIR failure riding on a prompt REJECTION's `error.data._meta`.
///
/// codex-acp 2.14.0 (#865) rejects a prompt that runs out of account usage
/// or hits an API-key, project or organization spend limit with `-32003`
/// instead of settling it as a disguised `end_turn`, and moves the record the
/// response `_meta` carried to the error's `data._meta` (measured live: the
/// same `{id, revision, category: "limit", …}` envelope, nothing on the
/// update channel). Read the same way as [`response_session_failure`].
pub(super) fn rejection_session_failure(e: &agent_client_protocol::Error) -> Option<SessionFailureRecord> {
    let meta = e.data.as_ref()?.get("_meta")?.as_object()?;
    response_session_failure(Some(meta))
}

pub(super) fn response_session_failure(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<SessionFailureRecord> {
    let raw = air_session_failure(meta)?;
    let record = parse_session_failure_record(raw);
    if record.is_none() {
        tracing::debug!(target: "codeg_lib::acp::connection", 
            "[ACP] dropped prompt-response AIR sessionFailure without usable id/revision: {raw:?}"
        );
    }
    record
}
