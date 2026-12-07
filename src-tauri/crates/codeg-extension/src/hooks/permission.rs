//! `permission.request` (plan §7.4): asked when an agent requests permission
//! and neither Codeg's built-in fast paths nor an explicit policy (CLI policy,
//! one-shot, IM auto-approve) answered it.
//!
//! An extension answers with a [`PermissionDecision`]; the host maps it onto
//! the options this request actually offers ([`select_option`]): "once" and
//! "always" are never mixed up, and a decision without exactly one matching
//! option becomes "ask the user".
//!
//! # Merging (stream H)
//!
//! - Any rejection wins: the first rejecting extension in id order decides.
//! - Otherwise the first allowing extension decides.
//! - Otherwise the user is asked.
//! - **A chain that failed cannot allow** (plan §7.4): once any extension
//!   errors, times out or returns an invalid result, and also when the raw
//!   input was truncated, the chain can still reject but an allow becomes
//!   "ask", and [`PermissionHookResult::cannot_allow`] is set. The seam
//!   records the mark on the queued request, so a later extension allow
//!   (hook or `permissions/respond`) is refused too.
//!
//! The same [`PermissionDecision`] is the `decision` of the
//! `permissions/respond` host method.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::hooks::{HookDeps, HookTraceEntry};
use crate::ids::InstanceId;

/// Largest raw input an extension sees, in bytes of its JSON text. Larger
/// input is cut (see [`PermissionToolCall::raw_input`]) and marked truncated.
pub const MAX_RAW_INPUT_BYTES: usize = 1024 * 1024;

/// The kind of a permission option, as the agent declares it (the Agent
/// Client Protocol's spelling).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum PermissionOptionKind {
    /// Allow this one call.
    #[serde(rename = "allow_once")]
    AllowOnce,
    /// Allow this call and remember it.
    #[serde(rename = "allow_always")]
    AllowAlways,
    /// Reject this one call.
    #[serde(rename = "reject_once")]
    RejectOnce,
    /// Reject this call and remember it.
    #[serde(rename = "reject_always")]
    RejectAlways,
}

impl PermissionOptionKind {
    /// Every kind.
    pub const ALL: &'static [PermissionOptionKind] = &[
        PermissionOptionKind::AllowOnce,
        PermissionOptionKind::AllowAlways,
        PermissionOptionKind::RejectOnce,
        PermissionOptionKind::RejectAlways,
    ];

    /// The ACP spelling (`allow_once`, …), which is also what Codeg's
    /// `PermissionOptionInfo::kind` holds.
    pub const fn as_str(self) -> &'static str {
        match self {
            PermissionOptionKind::AllowOnce => "allow_once",
            PermissionOptionKind::AllowAlways => "allow_always",
            PermissionOptionKind::RejectOnce => "reject_once",
            PermissionOptionKind::RejectAlways => "reject_always",
        }
    }

    /// The kind for an ACP spelling; `None` for anything else (such an option
    /// is not shown to extensions and can never be chosen by one).
    pub fn from_acp(kind: &str) -> Option<Self> {
        PermissionOptionKind::ALL
            .iter()
            .copied()
            .find(|candidate| candidate.as_str() == kind)
    }

    /// Whether choosing this option lets the call run.
    pub const fn is_allow(self) -> bool {
        matches!(
            self,
            PermissionOptionKind::AllowOnce | PermissionOptionKind::AllowAlways
        )
    }
}

/// An option the agent offers for this request.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    /// The option's id in this request.
    pub option_id: String,
    /// Its label.
    pub name: String,
    /// What choosing it means.
    pub kind: PermissionOptionKind,
}

/// A file location a tool call touches.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ToolLocation {
    /// The path, on the machine Codeg's backend runs on.
    pub path: String,
    /// The line, when the agent gave one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// The tool call a permission request is about.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PermissionToolCall {
    /// The agent's id for the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// The call's kind as the agent reports it (`read`, `edit`, `delete`,
    /// `move`, `search`, `execute`, `think`, `fetch`, `other`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The call's title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Files it touches.
    #[serde(default)]
    pub locations: Vec<ToolLocation>,
    /// The call's raw input, as the agent sent it. When its JSON text is
    /// larger than 1 MB this is instead a string holding the first 1 MB of
    /// that text, and `rawInputTruncated` is `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_input: Option<Value>,
    /// Whether `rawInput` was cut. A truncated request can be rejected by an
    /// extension but not allowed.
    #[serde(default)]
    pub raw_input_truncated: bool,
}

/// The input of `permission.request`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequestInput {
    /// The conversation, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The workspace folder, when the conversation belongs to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// The agent's id, e.g. `claude_code`.
    pub agent: String,
    /// The request's id; `permissions/respond` takes the same id.
    pub request_id: String,
    /// What the agent wants to do.
    pub tool_call: PermissionToolCall,
    /// The options the agent offers.
    pub options: Vec<PermissionOption>,
}

/// An answer to a permission request: from a `permission.request` handler,
/// or the `decision` of `permissions/respond`.
///
/// The host picks the one option of this request with the matching kind;
/// when there is none, or more than one, the user is asked instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
pub enum PermissionDecision {
    /// Allow this one call.
    #[serde(rename = "allow_once")]
    AllowOnce,
    /// Allow this call and remember it.
    #[serde(rename = "allow_always")]
    AllowAlways,
    /// Reject this one call.
    #[serde(rename = "reject_once")]
    RejectOnce,
    /// Reject this call and remember it.
    #[serde(rename = "reject_always")]
    RejectAlways,
    /// No opinion: let the user decide.
    #[default]
    #[serde(rename = "ask")]
    Ask,
}

impl PermissionDecision {
    /// The option kind this decision picks; `None` for [`PermissionDecision::Ask`].
    pub const fn option_kind(self) -> Option<PermissionOptionKind> {
        match self {
            PermissionDecision::AllowOnce => Some(PermissionOptionKind::AllowOnce),
            PermissionDecision::AllowAlways => Some(PermissionOptionKind::AllowAlways),
            PermissionDecision::RejectOnce => Some(PermissionOptionKind::RejectOnce),
            PermissionDecision::RejectAlways => Some(PermissionOptionKind::RejectAlways),
            PermissionDecision::Ask => None,
        }
    }

    /// Whether this decision lets the call run.
    pub const fn is_allow(self) -> bool {
        matches!(
            self,
            PermissionDecision::AllowOnce | PermissionDecision::AllowAlways
        )
    }

    /// Whether this decision rejects the call.
    pub const fn is_reject(self) -> bool {
        matches!(
            self,
            PermissionDecision::RejectOnce | PermissionDecision::RejectAlways
        )
    }
}

/// The option of this request that `decision` picks: the single option whose
/// kind matches. `None` for [`PermissionDecision::Ask`], and when no option or
/// more than one option matches; the caller then asks the user.
pub fn select_option(
    decision: PermissionDecision,
    options: &[PermissionOption],
) -> Option<&PermissionOption> {
    let kind = decision.option_kind()?;
    let mut matching = options.iter().filter(|option| option.kind == kind);
    let first = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    Some(first)
}

/// One extension's answer to `permission.request`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequestOutput {
    /// The decision; omitted means `ask`.
    #[serde(default)]
    pub decision: PermissionDecision,
    /// Why, for the user; shown with a rejection or on the card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Why a permission chain can no longer allow the request.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum CannotAllowReason {
    /// An extension in the chain failed (error, timeout, invalid result).
    ExtensionFailed {
        /// The first extension that failed.
        instance: InstanceId,
    },
    /// The raw input was larger than extensions are shown, so none saw all
    /// of it.
    RawInputTruncated,
}

/// Why the user is asked; shown on the permission card.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AskReason {
    /// No extension took a position.
    NoDecision,
    /// An extension handed the request to the user.
    ExtensionAsked {
        /// The extension.
        instance: InstanceId,
        /// Its reason, if it gave one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// An extension allowed, but the chain cannot allow any more.
    CannotAllow {
        /// Why.
        because: CannotAllowReason,
    },
    /// An extension's decision has no single matching option in this request.
    NoMatchingOption {
        /// The extension.
        instance: InstanceId,
        /// Its decision.
        decision: PermissionDecision,
    },
}

/// What the permission chain decided.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PermissionVerdict {
    /// Allow, with this option.
    Allow {
        /// The deciding extension.
        instance: InstanceId,
        /// The option to answer with.
        option_id: String,
        /// Whether the option is an "always" one.
        always: bool,
    },
    /// Reject, with this option.
    Reject {
        /// The deciding extension.
        instance: InstanceId,
        /// The option to answer with.
        option_id: String,
        /// Whether the option is an "always" one.
        always: bool,
        /// The extension's reason, if it gave one.
        reason: Option<String>,
    },
    /// Hand the request to the user (or to the policy owner the session moved
    /// under meanwhile).
    Ask {
        /// Why; shown on the card.
        reason: AskReason,
    },
}

impl PermissionVerdict {
    /// The deciding extension, for an allow or a reject.
    pub fn decided_by(&self) -> Option<&InstanceId> {
        match self {
            PermissionVerdict::Allow { instance, .. }
            | PermissionVerdict::Reject { instance, .. } => Some(instance),
            PermissionVerdict::Ask { .. } => None,
        }
    }

    /// The option to answer with, for an allow or a reject.
    pub fn option_id(&self) -> Option<&str> {
        match self {
            PermissionVerdict::Allow { option_id, .. }
            | PermissionVerdict::Reject { option_id, .. } => Some(option_id),
            PermissionVerdict::Ask { .. } => None,
        }
    }
}

/// The merged result of `permission.request`.
///
/// `Default` is the neutral result: ask the user, nothing marked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionHookResult {
    /// What to do.
    pub verdict: PermissionVerdict,
    /// Set when the chain can no longer allow: record it on the queued
    /// request so later extension allows are refused too.
    pub cannot_allow: Option<CannotAllowReason>,
    /// The activations the result depends on.
    pub deps: HookDeps,
    /// What each extension did.
    pub trace: Vec<HookTraceEntry>,
}

impl Default for PermissionHookResult {
    fn default() -> Self {
        Self {
            verdict: PermissionVerdict::Ask {
                reason: AskReason::NoDecision,
            },
            cannot_allow: None,
            deps: HookDeps::new(),
            trace: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn option(id: &str, kind: PermissionOptionKind) -> PermissionOption {
        PermissionOption {
            option_id: id.to_owned(),
            name: id.to_owned(),
            kind,
        }
    }

    #[test]
    fn permission_select_option_matches_exactly_one_kind() {
        let options = [
            option("deny", PermissionOptionKind::RejectOnce),
            option("yes", PermissionOptionKind::AllowOnce),
            option("always", PermissionOptionKind::AllowAlways),
        ];
        assert_eq!(
            select_option(PermissionDecision::AllowOnce, &options).map(|o| o.option_id.as_str()),
            Some("yes")
        );
        assert_eq!(
            select_option(PermissionDecision::AllowAlways, &options).map(|o| o.option_id.as_str()),
            Some("always")
        );
        assert_eq!(
            select_option(PermissionDecision::RejectOnce, &options).map(|o| o.option_id.as_str()),
            Some("deny")
        );
        // Missing kind: ask, never fall back to the "once" or "always" sibling.
        assert_eq!(
            select_option(PermissionDecision::RejectAlways, &options),
            None
        );
        assert_eq!(select_option(PermissionDecision::Ask, &options), None);

        // Ambiguous: two options of the same kind.
        let doubled = [
            option("a", PermissionOptionKind::AllowOnce),
            option("b", PermissionOptionKind::AllowOnce),
        ];
        assert_eq!(select_option(PermissionDecision::AllowOnce, &doubled), None);
    }

    #[test]
    fn permission_kinds_use_the_acp_spelling() {
        for kind in PermissionOptionKind::ALL.iter().copied() {
            assert_eq!(PermissionOptionKind::from_acp(kind.as_str()), Some(kind));
            assert_eq!(
                serde_json::to_value(kind).expect("serialize"),
                json!(kind.as_str())
            );
        }
        assert_eq!(PermissionOptionKind::from_acp("allowOnce"), None);
        assert!(PermissionOptionKind::AllowAlways.is_allow());
        assert!(!PermissionOptionKind::RejectOnce.is_allow());
    }

    #[test]
    fn permission_decision_wire_form_and_default() {
        assert_eq!(
            serde_json::to_value(PermissionDecision::RejectAlways).expect("serialize"),
            json!("reject_always")
        );
        let output: PermissionRequestOutput =
            serde_json::from_value(json!({})).expect("deserialize");
        assert_eq!(output.decision, PermissionDecision::Ask);
        let output: PermissionRequestOutput =
            serde_json::from_value(json!({ "decision": "allow_once", "reason": "safe" }))
                .expect("deserialize");
        assert_eq!(output.decision, PermissionDecision::AllowOnce);
        assert!(output.decision.is_allow());
        assert!(!output.decision.is_reject());
        assert!(serde_json::from_value::<PermissionDecision>(json!("deny")).is_err());
    }

    #[test]
    fn permission_input_wire_form() {
        let input = PermissionRequestInput {
            conversation_id: Some("5".to_owned()),
            folder_id: Some("2".to_owned()),
            agent: "claude_code".to_owned(),
            request_id: "req-1".to_owned(),
            tool_call: PermissionToolCall {
                tool_call_id: Some("call-1".to_owned()),
                kind: Some("execute".to_owned()),
                title: Some("rm -rf build".to_owned()),
                locations: vec![ToolLocation {
                    path: "/repo/build".to_owned(),
                    line: None,
                }],
                raw_input: Some(json!({ "command": "rm -rf build" })),
                raw_input_truncated: false,
            },
            options: vec![option("ok", PermissionOptionKind::AllowOnce)],
        };
        let wire = serde_json::to_value(&input).expect("serialize");
        assert_eq!(wire["requestId"], json!("req-1"));
        assert_eq!(wire["toolCall"]["toolCallId"], json!("call-1"));
        assert_eq!(wire["toolCall"]["rawInputTruncated"], json!(false));
        assert_eq!(wire["options"][0]["optionId"], json!("ok"));
        assert_eq!(wire["options"][0]["kind"], json!("allow_once"));
        let back: PermissionRequestInput = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, input);
    }

    #[test]
    fn permission_result_default_asks_the_user() {
        let result = PermissionHookResult::default();
        assert_eq!(
            result.verdict,
            PermissionVerdict::Ask {
                reason: AskReason::NoDecision
            }
        );
        assert_eq!(result.verdict.decided_by(), None);
        assert_eq!(result.verdict.option_id(), None);
        assert_eq!(result.cannot_allow, None);
        assert!(result.deps.is_empty());
    }

    #[test]
    fn permission_ask_reason_wire_form() {
        let reason = AskReason::CannotAllow {
            because: CannotAllowReason::ExtensionFailed {
                instance: "acme.guard".parse().expect("valid instance"),
            },
        };
        assert_eq!(
            serde_json::to_value(&reason).expect("serialize"),
            json!({
                "kind": "cannotAllow",
                "because": { "kind": "extensionFailed", "instance": "acme.guard" }
            })
        );
    }
}
