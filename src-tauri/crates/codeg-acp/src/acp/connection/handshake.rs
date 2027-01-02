//! Handshake: `initialize`, client capabilities, `authenticate`, initialize-time identity gates.

use super::*;
use crate::acp::client_capability::ClientCapability;
use crate::acp::client_claims::claimed;

/// Sentinel string embedded in a `agent_client_protocol::Error` when the Initialize
/// handshake times out. Converted back to `AcpError::InitializeTimeout`
/// by the outer `.map_err(...)` in `run_connection`.
pub(super) const INIT_TIMEOUT_SENTINEL: &str = "__codeg_init_timeout__";

/// Sentinel a step of the handshake fails with once the manager has cancelled
/// it ([`AgentConnection::handshake`]), so the outer match in `run_connection`
/// can end the connection quietly: the connection was let go, it did not fail.
/// Same trick as [`INIT_TIMEOUT_SENTINEL`].
pub(super) const HANDSHAKE_CANCELLED_SENTINEL: &str = "__codeg_handshake_cancelled__";

/// Wait on the agent for `step` of the session's establishment, unless the
/// handshake is cancelled first. Then the step is dropped and this fails with
/// [`HANDSHAKE_CANCELLED_SENTINEL`], which `?` carries out of the handshake.
pub(super) async fn unless_cancelled<T>(
    handshake: &CancellationToken,
    step: impl std::future::Future<Output = T>,
) -> Result<T, agent_client_protocol::Error> {
    handshake
        .run_until_cancelled(step)
        .await
        .ok_or_else(|| agent_client_protocol::util::internal_error(HANDSHAKE_CANCELLED_SENTINEL))
}

/// The prompt capabilities the composer is told: the agent's own, through its
/// dialect (Grok's `image: true`, see `dialect::grok`).
pub(super) fn effective_prompt_capabilities(
    agent_type: AgentType,
    capabilities: &agent_client_protocol::schema::v1::PromptCapabilities,
) -> PromptCapabilitiesInfo {
    crate::acp::dialect::dialect_for(agent_type).prompt_capabilities(PromptCapabilitiesInfo {
        image: capabilities.image,
        audio: capabilities.audio,
        embedded_context: capabilities.embedded_context,
    })
}

pub(super) async fn emit_prompt_capabilities(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    capabilities: &agent_client_protocol::schema::v1::PromptCapabilities,
    agent_type: AgentType,
) {
    emit_with_state(
        state,
        emitter,
        AcpEvent::PromptCapabilities {
            prompt_capabilities: effective_prompt_capabilities(agent_type, capabilities),
        },
    )
    .await;
}

/// The `initialize` request codeg opens every ACP connection with: the
/// capabilities from [`build_client_capabilities`] plus `clientInfo`, which
/// some agents (e.g. doubao-cli) require to carry a non-empty name.
pub(super) fn build_initialize_request(
    agent_type: AgentType,
    host_tools: HostToolsPolicy,
) -> InitializeRequest {
    InitializeRequest::new(ProtocolVersion::V1)
        .client_capabilities(build_client_capabilities(agent_type, host_tools))
        .client_info(Implementation::new("codeg", env!("CARGO_PKG_VERSION")).title("Codeg"))
}

/// The client capabilities codeg advertises on Initialize, with per-agent
/// gates. Extracted for testability — each gate is a documented product
/// decision:
///
/// - Everyone, unless `host_tools` says otherwise: filesystem read/write +
///   terminal, for ACP tool execution. Under
///   [`HostToolsPolicy::Agent`] BOTH are withheld, which is not a narrowing of
///   what the agent may do — it moves the doing back inside the agent's own
///   process, where the agent's own OS sandbox and permission rules already
///   apply (#436). Withholding one without the other buys nothing: the agent
///   just reaches the same file through the channel it kept.
/// - Every agent whose dialect sets `ClientCapabilityExtras::elicitation_form`
///   (OpenCode, MiniMax and the others; see the dialect for why): form
///   elicitation, so its native questions use `elicitation/create` (handled by
///   `handle_elicitation_request`). Without it OpenCode tells the model the
///   question could not be shown, and MiniMax dismisses every `ask_user`
///   questionnaire unseen. URL elicitation is deliberately NOT advertised.
/// - A custom agent's own settings (`CustomAgentDef::client_capabilities`) go
///   before its dialect: codeg only knows the CLIs it has met
///   (`crate::acp::client_claims`).
/// - Cursor (the built-in and custom agents wrapping the same binary):
///   `_meta["parameterizedModelPicker"] = true`, from its dialect
///   (`crate::acp::dialect::cursor`).
pub(super) fn build_client_capabilities(
    agent_type: AgentType,
    host_tools: HostToolsPolicy,
) -> ClientCapabilities {
    // What the agent's dialect adds; the per-agent gates below are its
    // agents' until each moves into its dialect.
    let mut extras = crate::acp::dialect::ClientCapabilityExtras::default();
    crate::acp::dialect::dialect_for(agent_type).client_capabilities(&mut extras);
    let mut client_capabilities = ClientCapabilities::new();
    if host_tools.hosts_channels() {
        client_capabilities = client_capabilities.terminal(true).fs(
            FileSystemCapabilities::new()
                .read_text_file(true)
                .write_text_file(true),
        );
    }
    // Form elicitation is advertised only to agents that are KNOWN to send
    // spec-conformant `elicitation/create` forms `classify_elicitation` can
    // bridge: deepseek-acp (see `dialect::deepseek`), qodercli
    // (`dialect::qoder`).
    // OpenCode 2 asks its native `question` tool's questions only as a form,
    // so its dialect sets the bit (`dialect::opencode`), as MiniMax Code's
    // does for its `ask_user` questionnaires (`dialect::minimax`),
    // Antigravity's for its `ask_question` cards (`dialect::antigravity`) and
    // Factory Droid's for its `AskUser` tool (`dialect::droid`).
    // Agents without the bit fall back to their own `request_permission`
    // button path, or cancel their own question. A custom agent codeg does not
    // know is the user's to declare.
    if claimed(agent_type, ClientCapability::FormQuestions) {
        client_capabilities = client_capabilities
            .elicitation(ElicitationCapabilities::new().form(ElicitationFormCapabilities::new()));
    }
    // Client `_meta` extensions, per agent: the dialect's.
    let meta = std::mem::take(&mut extras.meta);
    if !meta.is_empty() {
        client_capabilities = client_capabilities.meta(meta);
    }
    // `clientCapabilities.session`: the Session Notices and Session Compaction
    // RFDs, for the agents that built them, through their dialects.
    //
    // ⚠️ Both members REPLACE a surface codeg already consumes, so neither may
    // be advertised without its consumer:
    // * `notices`: an advisory arrives as a notice instead of as text in the
    //   reply, so it cannot end up in a one-shot run's answer. Shown as a
    //   notification, see `session_notice` and the frontend's
    //   `lib/session-notices.ts`.
    // * `compaction`: the agent stops sending a synthetic tool call for a
    //   compaction. The consumer translates `compaction_update` back into that
    //   shape, see `session_compaction_event`.
    //
    // `notices` goes to every agent on the wire, with the members the typed
    // request has no field for: see `initialize_params`.
    let notices = extras.session_notices && claimed(agent_type, ClientCapability::Notices);
    let compaction = claimed(agent_type, ClientCapability::Compaction);
    // Off unless a custom agent's settings turn it on: without it an agent
    // offers a toggle as an on/off select, or not at all.
    let boolean_options = claimed(agent_type, ClientCapability::BooleanOptions);
    if notices || compaction || boolean_options {
        let mut session = ClientSessionCapabilities::new();
        if notices {
            session = session.notices(NoticeCapabilities::new());
        }
        if compaction {
            session = session.compaction(CompactionCapabilities::new());
        }
        if boolean_options {
            session = session.config_options(
                SessionConfigOptionsCapabilities::new()
                    .boolean(BooleanConfigOptionCapabilities::new()),
            );
        }
        client_capabilities = client_capabilities.session(session);
    }
    // `plan` (`unstable_plan_operations`, not enabled in Cargo.toml either) is
    // deliberately NOT advertised, nor offered in a custom agent's settings:
    // without the feature `plan_update` does not even deserialize, so a plan
    // sent that way would vanish.
    client_capabilities
}

/// Run the `authenticate` the agent's dialect asks for between `initialize`
/// and the first session request ([`crate::acp::dialect::AcpDialect::handshake_auth`]).
///
/// A failed or stalled sign-in is logged and the handshake carries on, as for
/// TRAE's PAT, unless the dialect marks it `required` (Antigravity's Google
/// sign-in): then it fails the handshake rather than open the session on
/// whatever login the agent had cached. Only a cancelled handshake stops either
/// way.
pub(super) async fn sign_in_for_dialect(
    cx: &ConnectionTo<Agent>,
    handshake: &CancellationToken,
    agent_type: AgentType,
    auth: crate::acp::dialect::HandshakeAuth,
) -> Result<(), agent_client_protocol::Error> {
    let crate::acp::dialect::HandshakeAuth {
        method_id,
        timeout,
        required,
    } = auth;
    let started = std::time::Instant::now();
    let outcome = unless_cancelled(
        handshake,
        tokio::time::timeout(
            timeout,
            cx.send_request_to(Agent, AuthenticateRequest::new(method_id.clone()))
                .block_task(),
        ),
    )
    .await?;
    match outcome {
        Ok(Ok(_)) => tracing::info!(target: "codeg_lib::acp::connection",
            "[ACP][{agent_type}] authenticated with {method_id} in {:?}",
            started.elapsed()
        ),
        Ok(Err(e)) if required => {
            tracing::warn!(target: "codeg_lib::acp::connection",
                "[ACP][{agent_type}] {method_id} authenticate failed after {:?}: {e}",
                started.elapsed()
            );
            return Err(e);
        }
        Ok(Err(e)) => tracing::warn!(target: "codeg_lib::acp::connection",
            "[ACP][{agent_type}] {method_id} authenticate failed after {:?}: {e}; opening the \
             session anyway, which an existing login still serves",
            started.elapsed()
        ),
        Err(_) if required => {
            tracing::warn!(target: "codeg_lib::acp::connection",
                "[ACP][{agent_type}] {method_id} authenticate timed out after {timeout:?}"
            );
            return Err(agent_client_protocol::Error::internal_error().data(format!(
                "{agent_type} did not finish signing in with {method_id} within {} s",
                timeout.as_secs()
            )));
        }
        Err(_) => tracing::warn!(target: "codeg_lib::acp::connection",
            "[ACP][{agent_type}] {method_id} authenticate timed out after {timeout:?}; opening \
             the session anyway"
        ),
    }
    Ok(())
}

/// Strict SemVer floor check: true when `version >= min` by SemVer
/// PRECEDENCE. Prerelease ordering matters here — `0.64.0-rc1` precedes
/// `0.64.0` and may predate the very commit that shipped the
/// `promptRequired` guarantee, so it must NOT satisfy a `0.64.0` floor
/// (`0.64.1-beta.2` still does: its numeric core is above the floor). Build
/// metadata (`+sha`) is precedence-ignored per spec. Fail closed: anything
/// `semver` can't parse (missing segments, `v` prefixes, garbage suffixes)
/// routes live feedback to the MCP pull path — today's behavior.
pub(crate) fn version_at_least(version: &str, min: &str) -> bool {
    let (Ok(actual), Ok(floor)) = (
        semver::Version::parse(version.trim()),
        semver::Version::parse(min),
    ) else {
        return false;
    };
    actual.cmp_precedence(&floor) != std::cmp::Ordering::Less
}

/// The native CLI (1.5.13) and the standalone adapter (1.5.0) have
/// different initialize identities. Only the former provides the task
/// records and autonomous completion turns consumed by the trajectory watch.
pub(super) fn native_antigravity_task_store(
    info: Option<&agent_client_protocol::schema::v1::Implementation>,
) -> bool {
    info.is_some_and(|agent| agent.name == ANTIGRAVITY_CLI_ACP_AGENT_NAME)
}

/// 旧版独立 `agy_acp_server` 在 `initialize` 中上报的 `agentInfo.name`。
pub(super) const ANTIGRAVITY_ACP_AGENT_NAME: &str = "antigravity-acp";
/// 原生 CLI `agy acp`（实测 1.5.15）在 `initialize` 中上报的 `agentInfo.name`。
pub(super) const ANTIGRAVITY_CLI_ACP_AGENT_NAME: &str = "Antigravity ACP Server";

/// Whether this connection's `interaction_<hex>` questions are antigravity-acp's
/// own, to be bridged into the question card (pinned into
/// `SessionState::antigravity_interactions`), for an agent the Antigravity
/// dialect does not already answer for
/// (`HandshakeFlag::BridgesInteractionQuestions`: the built-in, and a custom
/// agent whose recipe launches the AGY CLI). A custom agent is only when the
/// running adapter names itself antigravity-acp or Antigravity ACP Server (a
/// second Antigravity account registered as a custom agent, say). The name must
/// match exactly: the id prefix is antigravity-acp's convention, not a reserved
/// namespace, and the bridge answers the permission request itself and later
/// drops a frame under that id. No other built-in type is ever let in.
///
/// Live only: a custom agent's history
/// is still codeg's transcript, which records the raw frames and not the
/// answered card.
pub(super) fn speaks_antigravity_interactions(
    agent_type: AgentType,
    agent_info: Option<&agent_client_protocol::schema::v1::Implementation>,
) -> bool {
    match agent_type {
        AgentType::Custom(_) => agent_info.is_some_and(|info| {
            matches!(
                info.name.as_str(),
                ANTIGRAVITY_ACP_AGENT_NAME | ANTIGRAVITY_CLI_ACP_AGENT_NAME
            )
        }),
        _ => false,
    }
}

/// Whether the running antigravity-acp takes a declined question as the end of
/// the turn (see [`try_bridge_antigravity_ask`]): 1.5.2 does, 1.5.0 let the
/// model go on, and 1.5.1 was never published. Judged by the `agentInfo.version`
/// it reports at `initialize` (a plain version since 1.2.1), because the running
/// adapter is not necessarily the pinned one (an older cached install, a custom
/// agent); one that reports no parseable version keeps the old behaviour.
pub(super) fn antigravity_skip_cancels_turn(
    agent_info: Option<&agent_client_protocol::schema::v1::Implementation>,
) -> bool {
    agent_info.is_some_and(|info| version_at_least(info.version.trim(), "1.5.1"))
}
