//! `permissions/respond` (`permissions:respond`): answering a pending
//! permission request from the extension's own code, outside the
//! `permission.request` hook.
//!
//! It is settled by the same path as the hook's answer (plan §7.4): the
//! extension's "answer permissions automatically" switch must be on at that
//! moment, an explicit policy (CLI, one-shot, IM auto-approve) takes
//! precedence, the decision is mapped onto the options this request offers,
//! and a request whose hook chain is still running, failed or saw truncated
//! input cannot be allowed by an extension. The `decision` is the hook's own
//! [`PermissionDecision`].

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::hooks::PermissionDecision;

/// Params of `permissions/respond`.
///
/// Errors: `not_found` when no such request is pending; `invalid_state` when
/// the answer cannot take effect now (the switch is off, an explicit policy
/// owns the session, an allow on a request that cannot be allowed by an
/// extension, or no single option matches the decision); `invalid_params` for
/// `ask`, which answers nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RespondPermissionParams {
    /// The request's id, from the `permission.requested` event or the
    /// `permission.request` hook.
    pub request_id: String,
    /// The conversation the request belongs to, when known; lets Codeg find
    /// the request without searching every session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The answer.
    pub decision: PermissionDecision,
    /// Why, for the user; shown with a rejection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Result of `permissions/respond`: the answer took effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RespondPermissionResult {
    /// The option of the request the decision was answered with.
    pub option_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn permissions_respond_params_use_the_hook_decision() {
        let params: RespondPermissionParams = serde_json::from_value(json!({
            "requestId": "r-1",
            "decision": "reject_always",
            "reason": "rm -rf is not allowed here"
        }))
        .expect("deserialize");
        assert_eq!(params.decision, PermissionDecision::RejectAlways);
        assert_eq!(params.conversation_id, None);
        assert_eq!(
            serde_json::to_value(&params).expect("serialize"),
            json!({
                "requestId": "r-1",
                "decision": "reject_always",
                "reason": "rm -rf is not allowed here"
            })
        );
        assert!(serde_json::from_value::<RespondPermissionParams>(json!({
            "requestId": "r-1",
            "decision": "maybe"
        }))
        .is_err());
    }
}
