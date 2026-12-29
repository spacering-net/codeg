//! Usage: context window, quota status, usage update fixes.

use super::*;

/// `quota/status_update` — ACP's draft quota extension (the "Quotas and Limits"
/// RFD, `unstable_quota`). claude-agent-acp 0.117.0 (#1802) advertises
/// `agentCapabilities.quota = {}` to every client and pushes the connection's
/// whole snapshot whenever it changes, unasked: after each `rate_limit_event`
/// and the `/usage` read it then runs through a live session. Measured against
/// a gateway login, `quota/status` answers `{pools: []}` and nothing is pushed;
/// a subscription gets every window, each model's weekly one included, which
/// the `_claude/rateLimit` of a `usage_update` names only one at a time and
/// with a figure only near its limit. The params carry no `sessionId`; the
/// payload is kept raw for [`crate::usage_limits::sources::claude::quota_windows`].
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, agent_client_protocol::JsonRpcNotification)]
#[notification(method = "quota/status_update")]
pub(super) struct QuotaStatusUpdateNotification {
    #[serde(flatten)]
    pub(super) status: serde_json::Map<String, serde_json::Value>,
}

/// [`apply_quota_status`] for a pushed snapshot.
pub(super) async fn handle_quota_status_update(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    notif: QuotaStatusUpdateNotification,
) {
    apply_quota_status(state, emitter, &serde_json::Value::Object(notif.status)).await;
}

/// Take an agent's quota snapshot, pushed or answered to `quota/status`, into
/// the usage limits.
///
/// The figures go to the usage page's report of the login this connection's
/// session runs on, for the one agent whose pool and meter ids the page's
/// mappings know: a custom agent that is Claude Code's adapter.
///
/// Any other session, and that agent with no binding (a key, a gateway, the
/// page switched off, or a push before the binding settled), reports an account
/// the page has no report for. What it says about being usable is kept as
/// evidence for the credential of its launch ([`quota_allowance`]), when the
/// agent advertised the capability and that credential is known.
pub(super) async fn apply_quota_status(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    status: &serde_json::Value,
) {
    let (binding, launch, advertised) = {
        let s = state.read().await;
        (
            s.usage_limits_binding.clone(),
            s.standard.launch.clone(),
            s.standard.capabilities.quota,
        )
    };
    if let Some(binding) = binding {
        crate::usage_limits::observe_claude_quota(&binding, status, emitter);
    } else if let Some(LaunchIdentity {
        binding: Some(binding),
        provider,
        ..
    }) = launch.filter(|_| advertised)
    {
        crate::usage_limits::record_allowance(&binding, &provider, quota_allowance(status));
    }
}

/// Fix null fields in `usage_update` notifications that would otherwise fail deserialization.
///
/// Some ACP agents send `"used": null` in usage_update notifications, but the
/// upstream schema expects `u64`. This function patches the raw JSON params
/// so that `null` numeric fields default to `0`.
pub(super) fn fix_usage_update_nulls(mut dispatch: Dispatch) -> Dispatch {
    if let Dispatch::Notification(ref mut msg) = dispatch {
        if let Some(update) = msg.params.get_mut("update") {
            if update.get("sessionUpdate").and_then(|v| v.as_str()) == Some("usage_update") {
                if update.get("used").map(|v| v.is_null()).unwrap_or(false) {
                    update["used"] = serde_json::Value::from(0u64);
                }
                if update.get("size").map(|v| v.is_null()).unwrap_or(false) {
                    update["size"] = serde_json::Value::from(0u64);
                }
            }
        }
    }
    dispatch
}
