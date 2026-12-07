//! Extension seams of the permission chain (extensions plan §7.4; plan
//! deltas D5, D11). Owner after wave 0: X1.
//!
//! # Where this sits
//!
//! A permission request first goes through Codeg's built-in fast answers and
//! the pi / Antigravity question bridges (`connection.rs`, unchanged). What is
//! left enters the per-connection `PermissionQueue` in `admit_permission`;
//! that is where [`permission_hook_chain`] is asked whether an extension
//! `permission.request` hook decides first. The queue entry then keeps its
//! FIFO place, unseen, while the chain runs on a connection task (never on the
//! ACP dispatch loop, which awaits request handlers one at a time).
//!
//! Every answer — the chain's, an extension's `permissions/respond`, a person's
//! click, a CLI policy's — is settled in `resolve_permission`, the one settle
//! path, which asks [`refused_answer`] in the same critical section that
//! claims the request's responder, and reports a [`PermissionSettlement`] back
//! to the answerer (`ConnectionManager::respond_permission_from` waits for
//! it).
//!
//! # Priorities (plan §7.4)
//!
//! 1. Codeg's built-in fast answers and the question bridges.
//! 2. An explicit policy: a `codeg-cli` run (`SessionState::cli_run`, `Wait`
//!    included), a one-shot session (owner label), a session an IM channel
//!    started ([`crate::acp::ext_bridge::ExplicitPermissionPolicy`]). Under
//!    one, no extension hook runs and extension answers are refused.
//! 3. Extension hooks.
//! 4. The user.
//!
//! # Locks
//!
//! The queue mutex is taken before `SessionState`'s lock, never after. Nothing
//! here may await while the queue mutex is held; [`refused_answer`] is
//! synchronous for that reason.
//!
//! # Trace
//!
//! An extension's answer is visible as the `origin` of `PermissionResolved`
//! (`PermissionAnswerOrigin::Extension`) and of the tool approval record. An
//! "ask" or a downgraded allow ("extension X failed, so you decide") is shown
//! on the card; until a dedicated event exists, other trace lines go out as
//! `AcpEvent::SessionNotice`.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use codeg_extension::hooks::{
    AskReason, CannotAllowReason, ExtensionHooks, PermissionHookResult, PermissionOption,
    PermissionRequestInput, PermissionToolCall,
};

use crate::acp::types::{PermissionAnswerOrigin, PermissionOptionInfo};
use crate::models::agent::AgentType;

/// How a permission answer settled: what
/// `ConnectionManager::respond_permission_from` returns, and the Tauri
/// command and Web handler pass on unchanged.
///
/// Only [`Self::Settled`] may trigger anything that depends on the answer
/// having worked (an IM channel saving `auto_approve`, a client clearing the
/// card). On the wire: `{"kind": "settled"}`, `{"kind": "invalidState",
/// "reason": "…"}`, `{"kind": "notFound"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PermissionSettlement {
    /// This answer is the one that took effect: the agent got it, and
    /// `PermissionResolved` names it.
    Settled,
    /// The request is still open, but this answer may not settle it: an
    /// extension's answer while an extension chain is still deciding, while
    /// the chain is marked "cannot allow" (for an allow), while the
    /// extension's "answer permissions automatically" switch is off, under an
    /// explicit policy, or with a decision this request offers no option for.
    /// Never for a person's or a policy owner's answer. The card stays.
    InvalidState {
        /// Why, for people.
        reason: String,
    },
    /// No open request has this id on this connection: it was answered first
    /// by someone else, withdrawn by the agent (even when its card was still
    /// up), ended with its turn, or never existed — or the connection could
    /// not hand this answer to the agent because it is going down (the card
    /// is retired then too).
    NotFound,
}

impl PermissionSettlement {
    /// Whether this answer took effect.
    pub fn is_settled(&self) -> bool {
        matches!(self, PermissionSettlement::Settled)
    }
}

/// An answer the connection has taken (`ConnectionManager::submit_permission_answer`)
/// and will settle: the half of `respond_permission_from` that waits.
///
/// Dropping it is fine and changes nothing: the answer still settles, only
/// nobody hears how. Callers that do nothing with the outcome (an IM
/// channel's auto-approve, a `codeg-cli` run's policy, a one-shot's refusal)
/// drop it, so a connection that is slow to settle (its loop waiting on an
/// agent RPC) never holds up the loop that answered. A caller that acts on
/// the outcome awaits [`Self::settled`] off any loop other connections'
/// events go through (its own task).
#[derive(Debug)]
pub struct PendingSettlement {
    rx: tokio::sync::oneshot::Receiver<PermissionSettlement>,
}

impl PendingSettlement {
    /// Wraps the reply end of a `ConnectionCommand::RespondPermission`.
    pub(crate) fn new(rx: tokio::sync::oneshot::Receiver<PermissionSettlement>) -> Self {
        Self { rx }
    }

    /// How the answer settled. Resolves once the connection's loop has run
    /// the answer through `resolve_permission`; `ProcessExited` when the
    /// loop ended first (the connection is gone). Hold no lock the
    /// connection's loop could need while awaiting it.
    pub async fn settled(self) -> Result<PermissionSettlement, crate::acp::error::AcpError> {
        self.rx
            .await
            .map_err(|_| crate::acp::error::AcpError::ProcessExited)
    }
}

/// An extension `permission.request` chain to run for one queued request.
///
/// Obtained from [`permission_hook_chain`] only while extensions are on and
/// at least one active extension handles the hook; carried to the connection
/// task that runs it.
#[derive(Clone)]
pub struct PermissionHookChain {
    hooks: Arc<dyn ExtensionHooks>,
}

impl std::fmt::Debug for PermissionHookChain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PermissionHookChain")
            .field("enabled", &self.hooks.enabled())
            .finish()
    }
}

impl PermissionHookChain {
    /// Runs the chain for `input` and returns its merged result, proposed only:
    /// use it inside `RevocationGate::commit` with `result.deps`.
    ///
    /// Up to the chain budget (10 s). Call it on a connection task
    /// (`cx.spawn`), holding no lock — in particular not the queue mutex.
    pub async fn run(&self, input: PermissionRequestInput) -> PermissionHookResult {
        // NOT_IMPLEMENTED(X1)
        drop(input);
        PermissionHookResult::default()
    }
}

/// Seam, `admit_permission` (`connection.rs`): the extension chain that
/// decides this request before its card is shown, or `None` to admit it the
/// way requests have always been admitted.
///
/// Synchronous, lock-free and await-free; `None` while no bridge is
/// installed (`ext_bridge::is_installed()`, asked first) and whenever
/// `ext_bridge::current().hooks` does not handle `permission.request`. The
/// explicit-policy check ([`under_explicit_policy`]) is the caller's, on the
/// connection task, before the chain runs.
pub fn permission_hook_chain() -> Option<PermissionHookChain> {
    if !crate::acp::ext_bridge::is_installed() {
        return None;
    }
    // NOT_IMPLEMENTED(X1)
    None
}

/// Seam, `resolve_permission` (`connection.rs`): why `origin`'s answer may
/// not settle the request, or `None` to let it settle.
///
/// Called with the permission queue mutex held, before the responder is
/// claimed: synchronous, and must not wait or lock anything the connection
/// holds. `offered` is the request's options when the request is still open
/// (`None`: unknown id, which settles as [`PermissionSettlement::NotFound`]).
///
/// Only an extension's answer is ever refused (plan §7.4): `None` for every
/// other origin, and while no bridge is installed (asked first).
pub fn refused_answer(
    origin: &PermissionAnswerOrigin,
    option_id: &str,
    offered: Option<&[PermissionOptionInfo]>,
) -> Option<String> {
    if !crate::acp::ext_bridge::is_installed() {
        return None;
    }
    // NOT_IMPLEMENTED(X1)
    let _ = (origin, option_id, offered);
    None
}

/// What [`check_extension_answer`] knows of a request at settle time.
#[derive(Debug, Clone, Copy)]
pub struct ExtensionAnswerCheck<'a> {
    /// The answering extension (`dev:` prefixed for a development link).
    pub instance: &'a codeg_extension::InstanceId,
    /// The option it answers with.
    pub option_id: &'a str,
    /// The options this request offers.
    pub offered: &'a [PermissionOptionInfo],
    /// An extension chain is still deciding this request.
    pub chain_running: bool,
    /// The request is marked "cannot allow" (a chain failed, or the raw
    /// input was truncated).
    pub cannot_allow: bool,
    /// The connection is under an explicit policy ([`under_explicit_policy`]).
    pub under_explicit_policy: bool,
}

/// The settle-time rules for an extension's answer (plan §7.4 "唯一的结算路径"):
/// `Err(reason)` refuses it as [`PermissionSettlement::InvalidState`].
///
/// - under an explicit policy: refused;
/// - the instance's "answer permissions automatically" switch is off
///   (`ExtensionHooks::auto_answer_permissions`): refused;
/// - `option_id` is not one of `offered`: refused;
/// - an allow while `chain_running` or `cannot_allow`: refused. A reject is
///   not affected by either.
///
/// Synchronous; runs under the queue mutex.
pub fn check_extension_answer(check: ExtensionAnswerCheck<'_>) -> Result<(), String> {
    // NOT_IMPLEMENTED(X1)
    let _ = check;
    Ok(())
}

/// Whether the connection's permission requests belong to an explicit policy
/// (plan deltas D11): a `codeg-cli` run (`cli_run`), a one-shot session
/// (`owner_window_label`, see `one_shot::is_one_shot_owner`), or what the
/// root crate's [`crate::acp::ext_bridge::ExplicitPermissionPolicy`] says of
/// `connection_id`. Synchronous and cheap.
pub fn under_explicit_policy(connection_id: &str, owner_window_label: &str, cli_run: bool) -> bool {
    // NOT_IMPLEMENTED(X1)
    let _ = (connection_id, owner_window_label, cli_run);
    false
}

/// The hook input for one queued request (plan §7.4 "输入"): the session's
/// conversation, folder and agent, the request id, the tool call taken from
/// the card's `tool_call` JSON ([`hook_tool_call`]) and the offered options
/// ([`hook_options`]).
pub fn hook_input(
    conversation_id: Option<i32>,
    folder_id: Option<i32>,
    agent_type: AgentType,
    request_id: &str,
    tool_call: &Value,
    options: &[PermissionOptionInfo],
) -> PermissionRequestInput {
    // NOT_IMPLEMENTED(X1)
    let _ = (conversation_id, folder_id, tool_call, options);
    PermissionRequestInput {
        conversation_id: None,
        folder_id: None,
        agent: agent_type.as_wire().into_owned(),
        request_id: request_id.to_owned(),
        tool_call: PermissionToolCall::default(),
        options: Vec::new(),
    }
}

/// The card's `tool_call` JSON as extensions see it: `toolCallId`, `kind`,
/// `title`, `locations`, and `rawInput` as sent — or, when its JSON text is
/// larger than `MAX_RAW_INPUT_BYTES`, the first 1 MB of that text as a string
/// with `rawInputTruncated` set (such a request can be rejected by an
/// extension but never allowed).
pub fn hook_tool_call(tool_call: &Value) -> PermissionToolCall {
    // NOT_IMPLEMENTED(X1)
    let _ = tool_call;
    PermissionToolCall::default()
}

/// The offered options as extensions see them. Options whose `kind` is not
/// one of the four ACP kinds are left out: an extension can never pick them.
pub fn hook_options(options: &[PermissionOptionInfo]) -> Vec<PermissionOption> {
    // NOT_IMPLEMENTED(X1)
    let _ = options;
    Vec::new()
}

/// What the chain's merged result means for the queued request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChainOutcome {
    /// Answer the request with `option_id`, as `origin` (always
    /// `PermissionAnswerOrigin::Extension`), through the one settle path.
    Answer {
        /// The option this request offers that the verdict picked.
        option_id: String,
        /// The deciding extension, as the answer's origin.
        origin: PermissionAnswerOrigin,
    },
    /// Hand the request to the user (or to the policy owner the session moved
    /// under meanwhile), in its original place, with the reason on the card.
    Ask {
        /// Why.
        reason: AskReason,
    },
}

/// Maps a committed chain result to what happens to the request. An allow is
/// already downgraded to [`ChainOutcome::Ask`] by the chain when it cannot
/// allow; `cannot_allow` is returned so the caller records it on the queue
/// entry (later extension allows are refused too).
pub fn chain_outcome(result: &PermissionHookResult) -> (ChainOutcome, Option<CannotAllowReason>) {
    // NOT_IMPLEMENTED(X1)
    let _ = result;
    (
        ChainOutcome::Ask {
            reason: AskReason::NoDecision,
        },
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ext_permission_settlement_wire_form() {
        for (settlement, wire) in [
            (
                PermissionSettlement::Settled,
                serde_json::json!({ "kind": "settled" }),
            ),
            (
                PermissionSettlement::InvalidState {
                    reason: "the extension's switch is off".to_owned(),
                },
                serde_json::json!({
                    "kind": "invalidState",
                    "reason": "the extension's switch is off"
                }),
            ),
            (
                PermissionSettlement::NotFound,
                serde_json::json!({ "kind": "notFound" }),
            ),
        ] {
            assert_eq!(serde_json::to_value(&settlement).unwrap(), wire);
            assert_eq!(
                serde_json::from_value::<PermissionSettlement>(wire).unwrap(),
                settlement
            );
        }
        assert!(PermissionSettlement::Settled.is_settled());
        assert!(!PermissionSettlement::NotFound.is_settled());
    }

    #[test]
    fn ext_permission_seams_change_nothing_without_extensions() {
        assert!(permission_hook_chain().is_none());
        assert_eq!(
            refused_answer(&PermissionAnswerOrigin::User, "allow", Some(&[])),
            None
        );
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_permission_queued_request_keeps_its_fifo_place_while_an_extension_decides() {
        // Two requests: the first is parked as "extension deciding" (no card,
        // no PermissionRequest event), the second arrives and waits behind it.
        // When the chain hands the first to the user it is shown first, then
        // the second — the order they arrived in.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_permission_slow_hook_does_not_block_acp_updates() {
        // A hook that takes 5 s: session/update notifications and other
        // requests on the same connection are processed meanwhile (the chain
        // runs on a connection task, not on the dispatch loop).
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_permission_withdrawn_request_while_deciding_is_never_shown() {
        // The agent sends $/cancel_request while the chain runs: the request
        // is answered Cancelled, no card is ever published, and the chain's
        // late result settles nothing (NotFound).
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_permission_turn_cancel_drains_a_request_still_deciding() {
        // Cancel / turn end while the chain runs: the drain answers the
        // parked responder Cancelled in the same critical section as the
        // TurnComplete, and the chain's result settles nothing.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_permission_first_answer_wins_between_hook_and_user() {
        // The chain allows while the user clicks reject on the same request
        // (once it is shown): whichever settles first is Settled, the other
        // NotFound; PermissionResolved names the winner's origin.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_permission_cli_run_one_shot_and_im_sessions_skip_hooks() {
        // A connection with SessionState::cli_run (Wait policy too), a
        // one-shot owner, and one the ExplicitPermissionPolicy probe governs:
        // permission_request is never called, and the card is published for
        // the policy owner exactly as before.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_permission_switch_off_refuses_hook_and_respond_answers() {
        // auto_answer_permissions turned off between the chain starting and
        // its result: the chain's allow is not used, the request moves to the
        // user in place; permissions/respond from the same extension returns
        // InvalidState.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_permission_chain_failure_can_reject_but_not_allow() {
        // One extension times out, a later one allows: the allow becomes
        // "ask" with CannotAllow{ExtensionFailed}; a later reject from a
        // chain or permissions/respond is still accepted.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_permission_truncated_raw_input_cannot_be_allowed() {
        // rawInput over 1 MB: extensions get the first 1 MB as a string with
        // rawInputTruncated, an allow is downgraded to ask, a reject works.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_permission_decision_maps_once_and_always_strictly() {
        // allow_once against a request offering only allow_always: ask, not
        // the always option; reject_always picks reject_always only; two
        // options of one kind: ask.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_permission_refused_extension_answer_moves_the_request_to_the_user_in_place() {
        // A chain result that is no longer valid (switch off, policy, option
        // mismatch) while the request is still open: the card is published in
        // the request's own place, never stuck at the head of the queue.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_permission_extension_answer_records_its_origin_and_approval() {
        // A settled extension answer: PermissionResolved carries
        // PermissionAnswerOrigin::Extension{instance}; the ToolApproval record
        // has origin "extension"; Claude's fresh-context handling unchanged.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_permission_respond_while_the_chain_runs_is_invalid_state() {
        // permissions/respond (allow) from an extension while that request's
        // chain is still running: InvalidState with a reason; the queue entry
        // is untouched.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_permission_codex_elicitation_goes_through_the_same_chain() {
        // A codex approval elicitation enters the queue through the same
        // admit_permission: the chain runs for it too, and its answer maps to
        // the elicitation response.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_permission_revoked_activation_result_is_not_used() {
        // The deciding extension is disabled between the chain's result and
        // its use: the RevocationGate commit fails, the request goes to the
        // user.
    }
}
