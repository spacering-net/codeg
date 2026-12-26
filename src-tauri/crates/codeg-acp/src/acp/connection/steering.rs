//! Steering: `_session/steering` requests and the native steering gates.

use super::*;

/// Send `_session/steering` (the ACP steering extension) to inject a message
/// into the RUNNING turn. Untyped because it is an extension method the schema
/// has no typed request for. Always opts into the 0.64.0
/// `promptRequired` idle contract; codeg only enables native steering for
/// adapters proven to honor it AND to keep the owning prompt in flight across
/// the steered work (claude-agent-acp 0.65.0 / #958, codex-acp 2.4.0 / #593, … —
/// see [`synthesize_native_steering`] and
/// `registry::steering_prompt_required_min_version`), but the caller still
/// handles every outcome in case the proof was wrong.
pub(super) async fn send_steer_request(
    cx: &ConnectionTo<Agent>,
    session_id: &SessionId,
    blocks: &[PromptInputBlock],
) -> Result<SteerOutcome, AcpError> {
    let params = build_steer_params(session_id.0.as_ref(), blocks);
    let raw = send_raw_request(cx, "_session/steering", params)
        .await
        .map_err(|e| AcpError::protocol(format!("Steering request failed: {e}")))?;
    parse_steer_outcome(&raw)
}

/// Build the `_session/steering` params. The prompt carries the caller's
/// blocks through [`map_prompt_blocks`] — the SAME conversion a
/// `session/prompt` uses — so a steered draft's image attachments reach the
/// adapter in the exact encoding its prompt path already accepts (a plain
/// note is still a single text block, as before). `_meta.steering
/// .idleBehavior = "promptRequired"` opts into the turn-end-race contract: a
/// turn that settled first yields `{outcome:"promptRequired"}` WITHOUT
/// consuming the content, so the host resubmits it through a normal
/// `session/prompt`.
pub(super) fn build_steer_params(session_id: &str, blocks: &[PromptInputBlock]) -> serde_json::Value {
    serde_json::json!({
        "sessionId": session_id,
        "prompt": map_prompt_blocks(blocks.to_vec()),
        "_meta": { "steering": { "idleBehavior": "promptRequired" } },
    })
}

/// Parse a `_session/steering` response's top-level `outcome`. Strict on
/// unknowns: a missing or unrecognized outcome is a protocol error, NOT a
/// silent success — the caller must know whether the content was consumed
/// before it decides between "record delivered" and "safe to resend".
pub(super) fn parse_steer_outcome(raw: &serde_json::Value) -> Result<SteerOutcome, AcpError> {
    match raw.get("outcome").and_then(serde_json::Value::as_str) {
        Some("injected") => Ok(SteerOutcome::Injected),
        Some("promptRequired") => Ok(SteerOutcome::PromptRequired),
        Some("startedNewTurn") => Ok(SteerOutcome::StartedNewTurn),
        other => Err(AcpError::protocol(format!(
            "unexpected _session/steering outcome: {other:?}"
        ))),
    }
}

/// True when an `initialize` response advertises the ACP steering extension —
/// the TOP-LEVEL `_meta.steering.supported` flag, a sibling of
/// `agentCapabilities` (NOT `agentCapabilities._meta`, which belongs to other
/// conventions such as the ACP runtime's symposium capability ext). Whether
/// codeg actually steers natively additionally requires the
/// `registry::steering_prompt_required_min_version` policy plus the runtime
/// version proof (see the synthesis in `run_connection`).
pub(super) fn init_advertises_steering(meta: Option<&serde_json::Map<String, serde_json::Value>>) -> bool {
    meta.and_then(|m| m.get("steering"))
        .and_then(|s| s.get("supported"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// Runtime half of the native-steering gate: does the adapter binary that is
/// ACTUALLY running — which launch may have resolved from PATH rather than
/// the pinned npx package (see `commands::acp::acp_get_agent_status_core`) —
/// report an `agent_info.version` at or above the registry minimum? Fail
/// closed on a missing `agent_info` or an unparseable version.
pub(super) fn steering_version_ok(agent_info: Option<&agent_client_protocol::schema::v1::Implementation>, min: &str) -> bool {
    agent_info.is_some_and(|info| version_at_least(&info.version, min))
}

/// Determine eligibility for the `_session/steering` extension from an `initialize`
/// response: extension advertised (top-level `_meta`) AND registry policy says
/// this agent honors `promptRequired` AND the running binary's
/// `agent_info.version` proves it. Pure so the full gate matrix is unit-tested;
/// `run_connection` calls it once and everything downstream reads the stored
/// bool.
pub(super) fn synthesize_native_steering(
    agent_type: AgentType,
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
    agent_info: Option<&agent_client_protocol::schema::v1::Implementation>,
) -> bool {
    init_advertises_steering(meta)
        && registry::steering_prompt_required_min_version(agent_type)
            .is_some_and(|min| steering_version_ok(agent_info, min))
}
