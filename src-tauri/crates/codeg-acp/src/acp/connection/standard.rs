//! The standard ACP methods and updates `agent-client-protocol` 3.6.0 has no
//! type for (DESIGN §16.5), as raw JSON-RPC: the client capabilities that ask
//! for them, `auth/status`, `session/options` with the initial
//! `configOptions`, `session/set_title`, `quota/status`, the `token_usage` and
//! `prompt_suggestions_update` updates, and the standard error codes.
//!
//! Every method is sent only to an agent that advertised it, whichever agent
//! that is. One that advertises none is spoken to as before.

use std::collections::BTreeSet;

use agent_client_protocol::schema::v1::{ErrorCode, InitializeResponse, Usage};
use codeg_protocol::agent::{
    AgentInstanceId, AuthState, CredentialBinding, Failure, FailureClass, LimitHit, LimitKind,
    LimitScope,
};
use serde_json::{json, Map, Value};

use super::*;
use crate::acp::client_capability::ClientCapability;
use crate::acp::client_claims::claimed;
use crate::usage_limits::evidence::acp_quota_reset;
use crate::usage_limits::Allowance;

/// The owner of the connection an option probe opens
/// (`ConnectionManager::probe_agent_options`).
pub(crate) const PROBE_OWNER: &str = "delegation-probe";

/// ACP's `AuthRequired`.
const AUTH_REQUIRED: i32 = -32000;
/// ACP's "Quota exceeded" (`data.resetsAt`: when it is over).
const QUOTA_EXCEEDED: i32 = -32003;
/// ACP's "Overloaded": temporarily, and not the user's quota.
const OVERLOADED: i32 = -32004;

/// How long `auth/status`, `quota/status` and `session/set_title` may take.
/// Nothing waits on them.
const STATUS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// How long opening a session waits for `session/options`. Without an answer
/// the session opens as for an agent that doesn't offer it.
const OPTIONS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// The same for an option probe, which has nothing else to wait for.
const PROBE_OPTIONS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// What the agent advertised of the methods in this module.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct StandardCapabilities {
    /// `agentCapabilities.auth.status`: `auth/status` and its updates.
    pub(crate) auth_status: bool,
    /// `agentCapabilities.quota`: `quota/status` and its updates.
    pub(crate) quota: bool,
    /// `agentCapabilities.sessionCapabilities.options`: `session/options`, and
    /// `configOptions` on the requests that open a session.
    pub(crate) options: bool,
    /// `agentCapabilities.sessionCapabilities.title`: `session/set_title`.
    pub(crate) title: bool,
}

impl StandardCapabilities {
    /// Out of the raw `initialize` response, whose typed form drops them. A
    /// capability is advertised by an object, `{}` included.
    pub(super) fn read(initialize: &Value) -> Self {
        let offers = |pointer: &str| {
            initialize
                .get("agentCapabilities")
                .and_then(|capabilities| capabilities.pointer(pointer))
                .is_some_and(Value::is_object)
        };
        Self {
            auth_status: offers("/auth/status"),
            quota: offers("/quota"),
            options: offers("/sessionCapabilities/options"),
            title: offers("/sessionCapabilities/title"),
        }
    }
}

/// The account a connection's launch runs on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LaunchIdentity {
    pub(crate) instance: AgentInstanceId,
    /// `None` when the process may run on another login than the one the
    /// launch was bound to: its limits are then nobody's evidence.
    pub(crate) binding: Option<CredentialBinding>,
    /// Whom the credential is for ([`service_of`]).
    pub(crate) provider: String,
}

impl LaunchIdentity {
    /// `resolved` is the environment `launch` was bound with, `started` the
    /// one its process is given. An extension can change it, and name another
    /// login there; so can the declaration of an extension's own agent, whose
    /// env is only merged in once its command is prepared (`ext_agent`). Which
    /// login it is then would take reading its files again.
    pub(super) fn of(
        launch: &codeg_protocol::agent::ResolvedLaunch,
        resolved: &BTreeMap<String, String>,
        started: &BTreeMap<String, String>,
    ) -> Self {
        let as_bound = !launch.instance.kind().is_extension_agent() && resolved == started;
        Self {
            instance: launch.instance.clone(),
            binding: as_bound.then(|| launch.credential_binding.clone()),
            provider: service_of(launch),
        }
    }
}

/// Whom the credential of an ACP agent's `launch` is for: the model provider
/// it is bound to, else the agent's own service, under its registry id.
pub(crate) fn service_of(launch: &codeg_protocol::agent::ResolvedLaunch) -> String {
    let bound = launch.provider_binding.as_ref().map(|bound| bound.provider.as_str());
    bound
        .filter(|provider| !provider.is_empty())
        .unwrap_or_else(|| registry::registry_id_for(launch.instance.kind()))
        .to_string()
}

/// What this module keeps on the connection's `SessionState`.
#[derive(Debug, Default)]
pub struct StandardSession {
    pub(crate) capabilities: StandardCapabilities,
    /// `None` only where nothing resolved a launch (tests).
    pub(crate) launch: Option<LaunchIdentity>,
    /// The sign-in the agent last told, by answer or by update.
    pub(crate) auth: Option<AuthState>,
    /// An `auth/status_update` arrived: the answer to the `auth/status` sent
    /// at the start may be older, and no longer counts.
    auth_pushed: bool,
    /// Where a rename goes ([`serve_titles`]); `None` for an agent that takes
    /// none.
    pub(crate) titles: Option<mpsc::UnboundedSender<String>>,
    /// The value each option has in a session nobody configured, out of
    /// `session/options`: what the selectors mark as recommended.
    pub(crate) fresh_values: BTreeMap<String, String>,
    /// The options the request that opened the session carried as
    /// `configOptions`, until the preferences are replayed.
    pub(super) sent_options: BTreeSet<String>,
    /// The session is new, so its token total starts at nothing. Taken by the
    /// conversation loop.
    pub(super) fresh_session: bool,
    /// A usage limit was recorded for this launch, and no turn has succeeded
    /// since.
    limit_recorded: bool,
}

// ---------------------------------------------------------------------------
// initialize
// ---------------------------------------------------------------------------

/// `initialize`'s params: the typed request, plus the client capabilities it
/// has no field for.
///
/// * `session.notices`: an advisory comes as a notice ([`session_notice`]).
/// * `session.tokenUsage`: tokens come per model call ([`TokenLedger`]).
/// * `session.promptSuggestions`: the predicted next prompt
///   ([`prompt_suggestion`]). It costs the agent a model call after each turn,
///   so only a connection somebody types into asks for it (`composes`:
///   `SessionState::wants_prompt_suggestions`), the rule
///   `apply_prompt_suggestion_env_policy` keeps for the adapters with a
///   switch of their own.
///
/// A custom agent's settings can turn each off (`crate::acp::client_claims`).
pub(super) fn initialize_params(
    request: &InitializeRequest,
    agent_type: AgentType,
    composes: bool,
) -> Result<Value, agent_client_protocol::Error> {
    let mut params = serde_json::to_value(request).map_err(|e| {
        agent_client_protocol::util::internal_error(format!(
            "Failed to build initialize request: {e}"
        ))
    })?;
    let members: Vec<&str> = [
        ("notices", ClientCapability::Notices, true),
        ("tokenUsage", ClientCapability::TokenUsage, true),
        ("promptSuggestions", ClientCapability::PromptSuggestions, composes),
    ]
    .into_iter()
    .filter(|(_, capability, wanted)| *wanted && claimed(agent_type, *capability))
    .map(|(member, ..)| member)
    .collect();
    if members.is_empty() {
        return Ok(params);
    }
    let session = params
        .as_object_mut()
        .and_then(|params| object_entry(params, "clientCapabilities"))
        .and_then(|capabilities| object_entry(capabilities, "session"));
    if let Some(session) = session {
        for member in members {
            session.insert(member.to_string(), json!({}));
        }
    }
    Ok(params)
}

/// The object under `key`, put there when it is missing.
fn object_entry<'a>(
    map: &'a mut Map<String, Value>,
    key: &str,
) -> Option<&'a mut Map<String, Value>> {
    map.entry(key).or_insert_with(|| json!({})).as_object_mut()
}

/// Send `initialize` and read the answer: typed, and what the types drop.
pub(super) async fn send_initialize(
    cx: &ConnectionTo<Agent>,
    request: &InitializeRequest,
    agent_type: AgentType,
    composes: bool,
) -> Result<(InitializeResponse, StandardCapabilities), agent_client_protocol::Error> {
    let params = initialize_params(request, agent_type, composes)?;
    let raw = send_raw_request(cx, AGENT_METHOD_NAMES.initialize, params).await?;
    let capabilities = StandardCapabilities::read(&raw);
    let response = serde_json::from_value(raw).map_err(|e| {
        agent_client_protocol::util::internal_error(format!(
            "Failed to parse initialize response: {e}"
        ))
    })?;
    Ok((response, capabilities))
}

// ---------------------------------------------------------------------------
// auth/status, quota/status
// ---------------------------------------------------------------------------

/// `auth/status_update`: the connection's whole sign-in snapshot again, in the
/// shape `auth/status` answers. Its accounts name people, so neither this
/// type's `Debug` nor anything below repeats them.
#[derive(Clone, serde::Serialize, serde::Deserialize, agent_client_protocol::JsonRpcNotification)]
#[notification(method = "auth/status_update")]
pub(super) struct AuthStatusNotification {
    #[serde(flatten)]
    status: Map<String, Value>,
}

impl std::fmt::Debug for AuthStatusNotification {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthStatusNotification")
            .field("state", &self.status.get("state"))
            .finish_non_exhaustive()
    }
}

/// The sign-in state of an `auth/status` answer or update. An agent that needs
/// no sign-in is as good as signed in; a state codeg doesn't know is unknown.
fn auth_state(state: Option<&Value>) -> AuthState {
    match state.and_then(Value::as_str) {
        Some("authenticated" | "not_required") => AuthState::SignedIn,
        Some("unauthenticated") => AuthState::SignedOut,
        _ => AuthState::Unknown,
    }
}

/// Take the sign-in the agent told into the connection and the instance's
/// readiness. The accounts stay behind: they are for display, not identities.
async fn note_auth(
    agent_type: AgentType,
    state: &Arc<RwLock<SessionState>>,
    told: AuthState,
    pushed: bool,
) {
    let instance = {
        let mut s = state.write().await;
        let standard = &mut s.standard;
        if !pushed && standard.auth_pushed {
            return;
        }
        standard.auth_pushed |= pushed;
        standard.auth = Some(told);
        standard.launch.as_ref().map(|launch| launch.instance.clone())
    };
    tracing::debug!(target: "codeg_lib::acp::connection",
        "[ACP][{agent_type}] sign-in status: {told:?}");
    if let Some(instance) = instance {
        crate::readiness::report_auth(&instance, told);
    }
}

/// `auth/status_update`, from an agent that advertised `auth/status`.
pub(super) async fn handle_standard_auth_update(
    agent_type: AgentType,
    state: &Arc<RwLock<SessionState>>,
    notif: AuthStatusNotification,
) {
    if state.read().await.standard.capabilities.auth_status {
        note_auth(agent_type, state, auth_state(notif.status.get("state")), true).await;
    }
}

/// Send `method`, on behalf of nobody who waits: an error or a silence is
/// logged and answers `None`.
async fn ask_status(cx: &ConnectionTo<Agent>, agent_type: AgentType, method: &str) -> Option<Value> {
    match tokio::time::timeout(STATUS_TIMEOUT, send_raw_request(cx, method, json!({}))).await {
        Ok(Ok(status)) => Some(status),
        Ok(Err(e)) => {
            tracing::warn!(target: "codeg_lib::acp::connection",
                "[ACP][{agent_type}] {method} failed: {e}");
            None
        }
        Err(_) => {
            tracing::warn!(target: "codeg_lib::acp::connection",
                "[ACP][{agent_type}] {method} went unanswered for {STATUS_TIMEOUT:?}");
            None
        }
    }
}

/// Ask who is signed in and what is left of the quota, where advertised, on a
/// task of the connection's own: opening the session waits for neither.
pub(super) async fn request_statuses(
    cx: &ConnectionTo<Agent>,
    agent_type: AgentType,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
) {
    let capabilities = state.read().await.standard.capabilities;
    if !capabilities.auth_status && !capabilities.quota {
        return;
    }
    let (task_cx, state, emitter) = (cx.clone(), Arc::clone(state), emitter.clone());
    let task = async move {
        if capabilities.auth_status {
            if let Some(status) = ask_status(&task_cx, agent_type, "auth/status").await {
                note_auth(agent_type, &state, auth_state(status.get("state")), false).await;
            }
        }
        if capabilities.quota {
            if let Some(status) = ask_status(&task_cx, agent_type, "quota/status").await {
                apply_quota_status(&state, &emitter, &status).await;
            }
        }
        // Never an error: a spawned task that fails takes the connection down.
        Ok(())
    };
    if let Err(e) = cx.spawn(task) {
        tracing::debug!(target: "codeg_lib::acp::connection",
            "[ACP] statuses not requested, the connection is going down: {e}");
    }
}

/// Whether the quota snapshot of an agent codeg has no usage report for says
/// its account can be used at all, for the limit evidence of the credential.
///
/// A pool is spent when its state says so or, without one, when a meter of it
/// is over. Only every usable pool being spent blocks the account: another
/// pool (a model's own allowance, credits) still serves. A snapshot with room
/// proves nothing about the next request, so it only takes the block back.
pub(super) fn quota_allowance(status: &Value) -> Allowance {
    let is_over = |meter: &&Value| {
        meter.get("status").and_then(Value::as_str) == Some("exceeded")
            || meter
                .get("usedPercent")
                .and_then(Value::as_f64)
                .is_some_and(|used| used >= 100.0)
    };
    // Per usable pool: `Some(when it is back, if known)` once it is spent.
    let mut pools = Vec::new();
    for pool in status.get("pools").and_then(Value::as_array).into_iter().flatten() {
        let meters: Vec<&Value> = pool
            .get("meters")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(is_over)
            .collect();
        let spent = match pool.get("state").and_then(Value::as_str) {
            Some("unavailable") => continue,
            Some("exhausted") => true,
            Some("available") => false,
            _ => !meters.is_empty(),
        };
        let back_at = meters
            .into_iter()
            .filter_map(|meter| acp_quota_reset(Some(meter)))
            .max();
        pools.push(spent.then_some(back_at));
    }
    let blocked = !pools.is_empty() && pools.iter().all(Option::is_some);
    let resets: Vec<_> = pools.into_iter().flatten().collect();
    Allowance {
        plan_allowed: blocked.then_some(false),
        extra_credits_usable: None,
        // The first pool to come back ends the block; unless every pool names
        // its reset, that moment is not known.
        resets_at: if blocked && resets.iter().all(Option::is_some) {
            resets.into_iter().flatten().min()
        } else {
            None
        },
    }
}

// ---------------------------------------------------------------------------
// session/options and the initial configOptions
// ---------------------------------------------------------------------------

/// What `session/options` answers: the modes and options a new session in the
/// folder would start with. Asking opens no session.
#[derive(Debug, Default)]
pub(super) struct SessionOptions {
    pub(super) modes: Option<SessionModeState>,
    pub(super) config_options: Vec<SessionConfigOption>,
}

impl SessionOptions {
    /// An entry codeg can't read is left out, as in a session's own answer.
    fn read(mut answer: Value) -> Self {
        let mut take = |key: &str| answer.get_mut(key).map(Value::take).unwrap_or_default();
        let modes = serde_json::from_value(take("modes")).ok().flatten();
        let config_options = match take("configOptions") {
            Value::Array(options) => options
                .into_iter()
                .filter_map(|option| serde_json::from_value(option).ok())
                .collect(),
            _ => Vec::new(),
        };
        Self {
            modes,
            config_options,
        }
    }

    fn values(&self) -> BTreeMap<String, String> {
        current_config_option_values(&map_session_config_options(&self.config_options))
    }
}

/// `session/options` for a new session in `cwd`; `None` when the agent failed
/// or took longer than `patience`. Only a cancelled handshake is an error.
async fn fetch_session_options(
    cx: &ConnectionTo<Agent>,
    handshake: &CancellationToken,
    agent_type: AgentType,
    cwd: &Path,
    patience: std::time::Duration,
) -> Result<Option<SessionOptions>, agent_client_protocol::Error> {
    let request = send_raw_request(cx, "session/options", json!({ "cwd": cwd.to_string_lossy() }));
    let answer = unless_cancelled(handshake, tokio::time::timeout(patience, request)).await?;
    Ok(match answer {
        Ok(Ok(answer)) => Some(SessionOptions::read(answer)),
        Ok(Err(e)) => {
            tracing::warn!(target: "codeg_lib::acp::connection",
                "[ACP][{agent_type}] session/options failed: {e}");
            None
        }
        Err(_) => {
            tracing::warn!(target: "codeg_lib::acp::connection",
                "[ACP][{agent_type}] session/options went unanswered for {patience:?}");
            None
        }
    })
}

/// Before a session is opened: learn what a new one starts with, and make the
/// saved options the `configOptions` its request carries. Empty when the agent
/// doesn't offer that; the options are then set one by one, as before.
pub(super) async fn prepare_initial_options(
    cx: &ConnectionTo<Agent>,
    handshake: &CancellationToken,
    agent_type: AgentType,
    state: &Arc<RwLock<SessionState>>,
    cwd: &Path,
    preferred: &BTreeMap<String, String>,
) -> Result<Vec<Value>, agent_client_protocol::Error> {
    if !state.read().await.standard.capabilities.options {
        return Ok(Vec::new());
    }
    let Some(fresh) = fetch_session_options(cx, handshake, agent_type, cwd, OPTIONS_TIMEOUT).await?
    else {
        return Ok(Vec::new());
    };
    let mut s = state.write().await;
    let initial = initial_config_options(
        agent_type,
        &s.env_pinned_config_option_ids,
        &fresh.config_options,
        preferred,
    );
    s.standard.fresh_values = fresh.values();
    s.standard.sent_options = initial.iter().map(|(id, _)| id.clone()).collect();
    Ok(initial.into_iter().map(|(_, option)| option).collect())
}

/// The saved options as `configOptions` entries, in the order they have to be
/// applied. Left out, for the replay after the session is open to deal with
/// as it always has: an option the agent doesn't list (its kind is not known),
/// one this launch never replays, and a model the agent no longer offers.
///
/// They end before an on/off value saved in another spelling than the option
/// has here: the model picked before it can bring that spelling back, which
/// only the replay sees. What follows goes with it, since setting the option
/// can change those.
///
/// Another option's value is not checked against the list: what an option
/// offers can depend on the model picked before it, and the agent leaves out
/// what doesn't apply.
pub(super) fn initial_config_options(
    agent_type: AgentType,
    pinned: &[String],
    fresh: &[SessionConfigOption],
    preferred: &BTreeMap<String, String>,
) -> Vec<(String, Value)> {
    order_preferred_config_values(fresh, preferred)
        .into_iter()
        .filter(|(id, _)| !config_option_never_replayed(agent_type, pinned, id.as_str()))
        .take_while(|(id, value)| {
            let option = fresh.iter().find(|option| option.id.to_string() == **id);
            respell_switch_value(option, value) == **value
        })
        .filter_map(|(id, value)| {
            let option = fresh.iter().find(|option| option.id.to_string() == *id)?;
            if is_model_config_option(option) && config_option_rejects_value(option, value) {
                return None;
            }
            let entry = match &option.kind {
                SessionConfigKind::Select(_) => json!({ "configId": id, "value": value }),
                SessionConfigKind::Boolean(_) => {
                    json!({ "configId": id, "type": "boolean", "value": value == "true" })
                }
                _ => return None,
            };
            Some((id.clone(), entry))
        })
        .collect()
}

/// Send a request that opens a session, carrying `initial` as its
/// `configOptions`; the answer comes with its raw `models`, as from
/// [`send_capturing_models`].
///
/// A saved option never costs the session: when the agent calls the params
/// invalid the request goes out again without them, and the options are set
/// one by one.
pub(super) async fn open_with_options<Resp: serde::de::DeserializeOwned>(
    cx: &ConnectionTo<Agent>,
    state: &Arc<RwLock<SessionState>>,
    method: &str,
    request: impl serde::Serialize,
    initial: &[Value],
) -> Result<(Resp, Option<Value>), agent_client_protocol::Error> {
    if initial.is_empty() {
        return send_capturing_models(cx, method, request).await;
    }
    let plain = serde_json::to_value(&request).map_err(|e| {
        agent_client_protocol::util::internal_error(format!(
            "Failed to build {method} request: {e}"
        ))
    })?;
    let mut params = plain.clone();
    params["configOptions"] = Value::Array(initial.to_vec());
    match send_capturing_models(cx, method, params).await {
        Err(e) if e.code == ErrorCode::InvalidParams => {
            tracing::warn!(target: "codeg_lib::acp::connection",
                "[ACP] {method} refused the saved options ({e}); opening the session without them"
            );
            state.write().await.standard.sent_options.clear();
            send_capturing_models(cx, method, plain).await
        }
        answer => answer,
    }
}

/// Mark on each select the value a new session starts with, where the agent
/// marked none itself. An effort level's holds for the model it was read
/// with, so with another model picked it says nothing.
pub(super) fn mark_recommended(
    options: &mut [SessionConfigOptionInfo],
    fresh: &BTreeMap<String, String>,
) {
    if fresh.is_empty() {
        return;
    }
    let on_fresh_model = options
        .iter()
        .find(|option| option.category.as_deref() == Some("model"))
        .is_none_or(|option| match &option.kind {
            SessionConfigKindInfo::Select(select) => {
                fresh.get(&option.id) == Some(&select.current_value)
            }
            SessionConfigKindInfo::Boolean(_) => true,
        });
    for option in options {
        if !matches!(option.kind, SessionConfigKindInfo::Select(_))
            || option.recommended_value.is_some()
            || (!on_fresh_model && option.category.as_deref() == Some("thought_level"))
        {
            continue;
        }
        option.recommended_value = fresh.get(&option.id).cloned();
    }
}

/// Show an option probe what a new session starts with, without opening one.
/// `false` when it needs a session after all: the agent doesn't offer
/// `session/options`, or some requested value is not the one a new session
/// starts with. `session/options` takes a folder and an existing session, but
/// no values to resolve the options for (deepseek-acp's neither), so what
/// depends on a value, such as the effort levels of a model, only a session
/// that applied it can show.
pub(super) async fn show_options_without_a_session(
    cx: &ConnectionTo<Agent>,
    handshake: &CancellationToken,
    agent_type: AgentType,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    cwd: &Path,
    requested: &BTreeMap<String, String>,
) -> Result<bool, agent_client_protocol::Error> {
    let pinned = {
        let s = state.read().await;
        if s.owner_window_label != PROBE_OWNER || !s.standard.capabilities.options {
            return Ok(false);
        }
        s.env_pinned_config_option_ids.clone()
    };
    let Some(options) =
        fetch_session_options(cx, handshake, agent_type, cwd, PROBE_OPTIONS_TIMEOUT).await?
    else {
        return Ok(false);
    };
    let values = options.values();
    let starts_as_requested = requested
        .iter()
        .filter(|(id, _)| !config_option_never_replayed(agent_type, &pinned, id.as_str()))
        .all(|(id, value)| values.get(id) == Some(value));
    if !starts_as_requested {
        return Ok(false);
    }
    {
        let mut s = state.write().await;
        s.agent_chosen_config_values = values.clone();
        s.standard.fresh_values = values;
    }
    emit_session_modes(state, emitter, &options.modes).await;
    emit_session_config_options_values(state, emitter, options.config_options).await;
    emit_selectors_ready(state, emitter).await;
    Ok(true)
}

/// Hold a connection that has no session until it is let go.
pub(super) async fn wait_for_disconnect(shell: &ConnectionShell) {
    while let Some(command) = shell.next_command(Take::Next).await {
        if matches!(command, ConnectionCommand::Disconnect) {
            return;
        }
        // Whoever waits on a reply sees it dropped: there is no session.
    }
}

// ---------------------------------------------------------------------------
// session/set_title
// ---------------------------------------------------------------------------

/// Take the user's renames of this connection's conversation to an agent that
/// keeps titles ([`StandardSession::titles`]), one after another and on a task
/// of the connection's own: the agent answers once it has stored one, turn or
/// no turn.
pub(super) async fn serve_titles(
    cx: &ConnectionTo<Agent>,
    agent_type: AgentType,
    state: &Arc<RwLock<SessionState>>,
) {
    let (titles, mut renames) = mpsc::unbounded_channel::<String>();
    {
        let mut s = state.write().await;
        if !s.standard.capabilities.title {
            return;
        }
        s.standard.titles = Some(titles);
    }
    let task_cx = cx.clone();
    // The state holds the sender: a strong reference here would keep both.
    let state = Arc::downgrade(state);
    let task = async move {
        while let Some(title) = renames.recv().await {
            let Some(state) = state.upgrade() else { break };
            let Some(session_id) = state.read().await.external_id.clone() else {
                continue;
            };
            drop(state);
            let params = json!({ "sessionId": session_id, "title": title });
            let request = send_raw_request(&task_cx, "session/set_title", params);
            match tokio::time::timeout(STATUS_TIMEOUT, request).await {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => tracing::warn!(target: "codeg_lib::acp::connection",
                    "[ACP][{agent_type}] session/set_title failed: {e}"),
                Err(_) => tracing::warn!(target: "codeg_lib::acp::connection",
                    "[ACP][{agent_type}] session/set_title went unanswered for {STATUS_TIMEOUT:?}"),
            }
        }
        Ok(())
    };
    if let Err(e) = cx.spawn(task) {
        tracing::debug!(target: "codeg_lib::acp::connection",
            "[ACP] no renames taken, the connection is going down: {e}");
    }
}

// ---------------------------------------------------------------------------
// Failures
// ---------------------------------------------------------------------------

/// Class a rejected prompt: by its dialect, else by the code. ACP gives three
/// of them a meaning; every other one is `Other`. A usage limit names the
/// credential the launch runs on, when that is known and the dialect named
/// none.
pub(super) fn classify_rejection(
    dialect: &dyn crate::acp::dialect::AcpDialect,
    e: &agent_client_protocol::Error,
    launch: Option<&LaunchIdentity>,
) -> Failure {
    let mut failure = dialect.classify_failure(e).unwrap_or_else(|| {
        let code = i32::from(e.code);
        let class = match code {
            AUTH_REQUIRED => FailureClass::Auth,
            QUOTA_EXCEEDED => FailureClass::UsageLimit,
            OVERLOADED => FailureClass::Overloaded,
            _ => FailureClass::Other,
        };
        let message = match class {
            FailureClass::Other => agent_error_text(e),
            // Its `data` is for programs.
            _ if !e.message.trim().is_empty() => e.message.clone(),
            _ => agent_error_text(e),
        };
        let mut failure = Failure::new(class, message);
        failure.native_code = Some(code.to_string());
        failure.retryable = class == FailureClass::Overloaded;
        if class == FailureClass::UsageLimit {
            failure.reset_at = acp_quota_reset(e.data.as_ref());
        }
        failure
    });
    let meter = e.data.as_ref().and_then(|data| data.get("meterId")).and_then(Value::as_str);
    name_limit(&mut failure, launch, meter);
    failure
}

/// The failure `record` ends a turn with, which the agent answered as if it
/// had gone well.
pub(super) fn classify_record(
    record: &SessionFailureRecord,
    launch: Option<&LaunchIdentity>,
) -> Failure {
    let mut failure = crate::acp::items::recorded_failure(record);
    name_limit(&mut failure, launch, None);
    failure
}

/// Whose limit a usage limit is, unless the failure says it.
fn name_limit(failure: &mut Failure, launch: Option<&LaunchIdentity>, meter: Option<&str>) {
    if failure.class != FailureClass::UsageLimit || failure.limit.is_some() {
        return;
    }
    failure.limit = launch.and_then(|launch| {
        Some(LimitHit {
            kind: LimitKind::Window,
            scope: LimitScope::Account,
            window_id: meter.map(str::to_string),
            credential_binding: launch.binding.clone()?,
            provider: launch.provider.clone(),
        })
    });
}

/// What codeg's own failure records of a rejected prompt start with, before
/// the JSON-RPC code.
const REJECTION_RECORD: &str = "acp-error:";

/// The class and the code a failure record of codeg's own stands for, read off
/// its id: a record's category has no word for an overloaded service. `None`
/// for a record an agent sent.
pub(crate) fn rejection_record_class(record_id: &str) -> Option<(FailureClass, String)> {
    let (code, _) = record_id.strip_prefix(REJECTION_RECORD)?.split_once(':')?;
    let class = match code.parse().ok()? {
        QUOTA_EXCEEDED => FailureClass::UsageLimit,
        OVERLOADED => FailureClass::Overloaded,
        _ => return None,
    };
    Some((class, code.to_string()))
}

/// The failure record of a prompt rejected for its quota or an overloaded
/// service, for an agent that sent none: the banner then says which of the
/// two it is instead of quoting an error. Any other rejection has no record
/// and is told as an error, as before.
///
/// `turn` tells this rejection from the session's others.
pub(super) fn rejection_record(
    e: &agent_client_protocol::Error,
    failure: &Failure,
    session_id: &str,
    turn: u64,
) -> Option<SessionFailureRecord> {
    let (category, actions) = match (i32::from(e.code), failure.class) {
        (QUOTA_EXCEEDED, FailureClass::UsageLimit) => ("limit", Vec::new()),
        (OVERLOADED, FailureClass::Overloaded) => ("service", vec!["retry".to_string()]),
        _ => return None,
    };
    // The sanitizer every agent error goes through; the prefix is its own.
    let title = AcpError::protocol(failure.message.clone()).to_string();
    let title = title
        .strip_prefix("ACP protocol error:")
        .unwrap_or(&title)
        .trim()
        .to_string();
    Some(SessionFailureRecord {
        id: format!("{REJECTION_RECORD}{}:{session_id}:{turn}", i32::from(e.code)),
        revision: 1,
        category: category.to_string(),
        severity: "error".to_string(),
        title,
        details: error_details_text(e),
        actions,
        resolved: false,
        echoed_in_reply: false,
        echoed_text: None,
    })
}

/// Tell what keeps count of it that a prompt was rejected: the credential's
/// usage limit, and the readiness of an instance that is signed out. The
/// second only for an agent that also says when it is signed in again
/// (`auth/status`); any other would stay marked until a manual refresh.
pub(super) async fn note_rejection(
    agent_type: AgentType,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    failure: &Failure,
) {
    let (conversation_id, tells_auth) = {
        let s = state.read().await;
        (s.conversation_id, s.standard.capabilities.auth_status)
    };
    if crate::usage_limits::record_failure(failure, conversation_id, emitter) {
        state.write().await.standard.limit_recorded = true;
    }
    if failure.class == FailureClass::Auth && tells_auth {
        note_auth(agent_type, state, AuthState::SignedOut, true).await;
    }
}

/// A turn succeeded: the limit recorded for this launch is over.
pub(super) async fn note_turn_succeeded(state: &Arc<RwLock<SessionState>>) {
    if !state.read().await.standard.limit_recorded {
        return;
    }
    let launch = {
        let mut s = state.write().await;
        s.standard.limit_recorded = false;
        s.standard.launch.clone()
    };
    if let Some(LaunchIdentity {
        binding: Some(binding),
        provider,
        ..
    }) = launch
    {
        crate::usage_limits::clear_on_success(&binding, &provider, None);
    }
}

// ---------------------------------------------------------------------------
// session/update kinds
// ---------------------------------------------------------------------------

/// The `update` of a `session/update` whose kind is `kind`.
fn update_of_kind<'a>(dispatch: &'a Dispatch, kind: &str) -> Option<&'a Value> {
    let frame = raw_frame(dispatch)?;
    (frame.method == "session/update" && frame.session_update_kind() == Some(kind))
        .then(|| frame.params.get("update"))
        .flatten()
}

/// `prompt_suggestions_update`: the agent's guesses at the next prompt, most
/// likely first, as the one the composer offers. `Some(None)` withdraws it:
/// the list is empty, or no entry has text.
///
/// Read ahead of the typed pipeline, which doesn't know the kind, at the same
/// three seams as [`session_notice`]. Not part of the history, so a replayed
/// one is dropped, and no output of the turn it arrives in.
pub(super) fn prompt_suggestion(dispatch: &Dispatch) -> Option<Option<String>> {
    let update = update_of_kind(dispatch, "prompt_suggestions_update")?;
    let text_of = |suggestion: &Value| {
        let text: String = suggestion
            .get("prompt")?
            .as_array()?
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect();
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_string())
    };
    Some(
        update
            .get("suggestions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find_map(text_of),
    )
}

/// ACP's standard `Usage`. The input includes the cached tokens and the
/// output the thoughts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Tokens {
    total: u64,
    input: u64,
    output: u64,
    thought: u64,
    cached_read: u64,
    cached_write: u64,
}

impl Tokens {
    /// `totalTokens` is the one required field. A side that is missing is the
    /// rest of the total, and a total on its own is input.
    fn read(usage: &Value) -> Option<Self> {
        let field = |key: &str| usage.get(key).and_then(Value::as_u64);
        let total = field("totalTokens")?;
        let (input, output) = match (field("inputTokens"), field("outputTokens")) {
            (Some(input), Some(output)) => (input, output),
            (Some(input), None) => (input, total.saturating_sub(input)),
            (None, output) => {
                let output = output.unwrap_or(0);
                (total.saturating_sub(output), output)
            }
        };
        Some(Self {
            total,
            input,
            output,
            thought: field("thoughtTokens").unwrap_or(0),
            cached_read: field("cachedReadTokens").unwrap_or(0),
            cached_write: field("cachedWriteTokens").unwrap_or(0),
        })
    }

    fn of(usage: &Usage) -> Self {
        Self {
            total: usage.total_tokens,
            input: usage.input_tokens,
            output: usage.output_tokens,
            thought: usage.thought_tokens.unwrap_or(0),
            cached_read: usage.cached_read_tokens.unwrap_or(0),
            cached_write: usage.cached_write_tokens.unwrap_or(0),
        }
    }

    fn zip(self, other: Self, with: impl Fn(u64, u64) -> u64) -> Self {
        Self {
            total: with(self.total, other.total),
            input: with(self.input, other.input),
            output: with(self.output, other.output),
            thought: with(self.thought, other.thought),
            cached_read: with(self.cached_read, other.cached_read),
            cached_write: with(self.cached_write, other.cached_write),
        }
    }

    fn plus(self, other: Self) -> Self {
        self.zip(other, u64::saturating_add)
    }

    /// The growth from `earlier`, `None` when the total went down: the agent
    /// started counting again.
    fn since(self, earlier: Self) -> Option<Self> {
        (self.total >= earlier.total).then(|| self.zip(earlier, u64::saturating_sub))
    }

    /// As the transcript keeps a turn's usage: the input without its cached
    /// part.
    fn into_usage(self) -> Usage {
        let some = |tokens: u64| (tokens > 0).then_some(tokens);
        let cached = self.cached_read.saturating_add(self.cached_write);
        let mut usage = Usage::new(
            self.total,
            self.input.saturating_sub(cached),
            self.output,
        );
        usage.thought_tokens = some(self.thought);
        usage.cached_read_tokens = some(self.cached_read);
        usage.cached_write_tokens = some(self.cached_write);
        usage
    }
}

/// The tokens of a session's turns, from the updates an agent reports them
/// with: `token_usage`, one per model call, and `usage_update`'s
/// `cumulativeUsage`, the session's running total with its subagents'.
///
/// A turn counts what the running total grew by since the last one, which
/// also has the calls no `token_usage` told (a subagent's, codeg not seeing
/// its session). The sum of the turn's calls stands in while there is nothing
/// to compare the total with (a resumed session, a total that started over)
/// or it lags behind them.
#[derive(Debug, Default)]
pub(super) struct TokenLedger {
    cumulative: Option<Tokens>,
    /// The part of `cumulative` earlier turns were recorded with; `None` while
    /// it is not known.
    accounted: Option<Tokens>,
    turn: Option<Tokens>,
    /// The model of each `token_usage` of the turn.
    models: Vec<Option<String>>,
    /// The model of the running total, when it is split and names one.
    cumulative_model: Option<String>,
}

impl TokenLedger {
    /// `fresh`: the session was opened just now, so its total starts at zero.
    pub(super) fn new(fresh: bool) -> Self {
        Self {
            accounted: fresh.then(Tokens::default),
            ..Self::default()
        }
    }

    /// Read one frame of the session. `true` for a `token_usage`, which is
    /// this ledger's alone; a `usage_update` goes on to the typed pipeline,
    /// which drops its `cumulativeUsage`.
    pub(super) fn observe(&mut self, dispatch: &Dispatch) -> bool {
        if let Some(update) = update_of_kind(dispatch, "token_usage") {
            if let Some(tokens) = update.get("usage").and_then(Tokens::read) {
                self.turn = Some(self.turn.unwrap_or_default().plus(tokens));
                self.models.push(air_task_str(update.get("model")));
            }
            return true;
        }
        // Absent leaves the last total as it is, `null` takes it back.
        let cumulative = update_of_kind(dispatch, "usage_update")
            .and_then(|update| update.get("cumulativeUsage"));
        if let Some(cumulative) = cumulative {
            self.cumulative = Tokens::read(cumulative);
            let models = cumulative.get("models").and_then(Value::as_array);
            self.cumulative_model = match models.map(Vec::as_slice) {
                Some([only]) => air_task_str(only.get("model")),
                _ => None,
            };
        }
        false
    }

    /// The answer to a prompt from an agent whose `usage` there is what its
    /// process has spent so far
    /// ([`process_total`](crate::acp::reported_usage::process_total)). That
    /// starts at zero with the connection, on a resumed session too. An answer
    /// that says less than one before it was only read later.
    pub(super) fn observe_process_total(&mut self, usage: Option<&Usage>) {
        let Some(total) = usage.map(Tokens::of) else {
            return;
        };
        let accounted = *self.accounted.get_or_insert_with(Tokens::default);
        let known = self.cumulative.map_or(accounted.total, |known| known.total);
        if total.total > known {
            self.cumulative = Some(total);
        }
    }

    /// A prompt goes out. Calls reported between turns belong to neither.
    pub(super) fn start_turn(&mut self) {
        self.turn = None;
        self.models.clear();
    }

    /// The turn is over: what it spent, and the one model that did, as far as
    /// the agent told.
    pub(super) fn finish_turn(&mut self) -> Option<(Usage, Option<String>)> {
        let summed = self.turn.take();
        let grown = self
            .cumulative
            .zip(self.accounted)
            .and_then(|(total, accounted)| total.since(accounted))
            .filter(|grown| grown.total > 0);
        let spent = match (grown, summed) {
            (Some(grown), Some(summed)) if grown.total < summed.total => Some(summed),
            (Some(grown), _) => Some(grown),
            (None, summed) => summed,
        };
        // A total that lags catches up later with calls counted here already.
        let recorded = self
            .accounted
            .map(|accounted| accounted.plus(spent.unwrap_or_default()));
        self.accounted = match (self.cumulative, recorded, self.accounted) {
            (Some(total), Some(recorded), Some(before)) if total.total >= before.total => {
                Some(if recorded.total > total.total { recorded } else { total })
            }
            (Some(total), ..) => Some(total),
            (None, recorded, _) => recorded,
        };
        let mut models = std::mem::take(&mut self.models).into_iter();
        let model = match models.next() {
            Some(first) => first.filter(|first| models.all(|other| other.as_ref() == Some(first))),
            None => self.cumulative_model.clone(),
        };
        spent.map(|spent| (spent.into_usage(), model))
    }
}
