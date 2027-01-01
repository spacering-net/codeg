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
//! 4. For an agent another one started, whose own may do everything: Codeg, in
//!    the user's place ([`crate::acp::collab::stand_in`]). Only where no
//!    extension took a position.
//! 5. The user.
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
//! (`PermissionAnswerOrigin::Extension`) and of the tool approval record, and
//! is said on that record ([`answered_label`]). An "ask", a downgraded allow
//! ("extension X failed, so you decide") and a refused extension answer are
//! told as `AcpEvent::SessionNotice` when the request goes to the user
//! ([`ask_notice`], [`refused_notice`]): the card event has no field for a
//! reason yet.
//!
//! # A request an extension is deciding
//!
//! `connection.rs` parks it in the queue in its FIFO place without a card
//! (`Parked::deciding`); requests behind it wait. The chain's result is
//! committed through the revocation gate on the connection task and settled
//! by the same `resolve_permission` every answer goes through. When it is
//! not an answer that settles, the request goes to the user (or the policy
//! owner) in place: published now if it holds the head of the queue, when it
//! is promoted otherwise. A withdrawal, a turn's end or a disconnect takes
//! it like any queued request, and a deciding one is never shown.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use codeg_extension::capability::HookEvent;
use codeg_extension::hooks::{
    select_option, AskReason, CannotAllowReason, ExtensionHooks, PermissionDecision,
    PermissionHookResult, PermissionOption, PermissionOptionKind, PermissionRequestInput,
    PermissionToolCall, PermissionVerdict, ToolLocation, MAX_RAW_INPUT_BYTES,
};

use crate::acp::ext_bridge::ExtensionBridge;
use crate::acp::types::{PermissionAnswerOrigin, PermissionOptionInfo, SessionNotice};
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

/// The process's bridge when one is installed, `None` otherwise: what the
/// connection hands the settle-time checks. One atomic load; never builds the
/// empty bridge.
pub fn installed_bridge() -> Option<&'static ExtensionBridge> {
    crate::acp::ext_bridge::is_installed().then(crate::acp::ext_bridge::current)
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
        self.hooks.permission_request(input).await
    }
}

/// Seam, `admit_permission` (`connection.rs`): the extension chain that
/// decides this request before its card is shown, or `None` to admit it the
/// way requests have always been admitted.
///
/// Synchronous, lock-free and await-free; `None` while no bridge is
/// installed (`ext_bridge::is_installed()`, asked first) and whenever
/// `ext_bridge::current().hooks` does not handle `permission.request`. The
/// explicit-policy check ([`under_explicit_policy`]) is the caller's, before
/// the request is admitted as "deciding".
pub fn permission_hook_chain() -> Option<PermissionHookChain> {
    installed_bridge().and_then(hook_chain_for)
}

/// [`permission_hook_chain`] for `bridge`: a chain while its hooks are on and
/// handle `permission.request`.
pub fn hook_chain_for(bridge: &ExtensionBridge) -> Option<PermissionHookChain> {
    (bridge.hooks.enabled() && bridge.hooks.handles(HookEvent::PermissionRequest)).then(|| {
        PermissionHookChain {
            hooks: Arc::clone(&bridge.hooks),
        }
    })
}

/// What the settle path knows of a still-open request when an extension
/// answers it: the queue entry's state, read under the queue mutex.
#[derive(Debug, Clone, Copy)]
pub struct QueuedRequestState<'a> {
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

/// Seam, `resolve_permission` (`connection.rs`): why `origin`'s answer may
/// not settle the request, or `None` to let it settle.
///
/// Called with the permission queue mutex held, before the responder is
/// claimed: synchronous, and must not wait or lock anything the connection
/// holds. `request` is the queue entry's state when the request is still
/// open (`None`: unknown id, which settles as
/// [`PermissionSettlement::NotFound`]).
///
/// Only an extension's answer is ever refused (plan §7.4): `None` for every
/// other origin, and when no bridge is installed (`bridge` from
/// [`installed_bridge`]; no extension can answer then).
pub fn refused_answer(
    bridge: Option<&ExtensionBridge>,
    origin: &PermissionAnswerOrigin,
    option_id: &str,
    request: Option<QueuedRequestState<'_>>,
) -> Option<String> {
    let bridge = bridge?;
    let PermissionAnswerOrigin::Extension { instance } = origin else {
        return None;
    };
    let request = request?;
    check_extension_answer_with(
        bridge.hooks.as_ref(),
        ExtensionAnswerCheck {
            instance,
            option_id,
            offered: request.offered,
            chain_running: request.chain_running,
            cannot_allow: request.cannot_allow,
            under_explicit_policy: request.under_explicit_policy,
        },
    )
    .err()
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
/// - extensions switched off: refused;
/// - under an explicit policy: refused;
/// - the instance's "answer permissions automatically" switch is off
///   (`ExtensionHooks::auto_answer_permissions`): refused;
/// - `option_id` is not one of `offered`, or not one of the four ACP kinds:
///   refused;
/// - an allow while `chain_running` or `cannot_allow`: refused. A reject is
///   not affected by either.
///
/// Synchronous; runs under the queue mutex. Asks the installed bridge's
/// hooks.
pub fn check_extension_answer(check: ExtensionAnswerCheck<'_>) -> Result<(), String> {
    check_extension_answer_with(crate::acp::ext_bridge::current().hooks.as_ref(), check)
}

/// [`check_extension_answer`] against `hooks`.
pub fn check_extension_answer_with(
    hooks: &dyn ExtensionHooks,
    check: ExtensionAnswerCheck<'_>,
) -> Result<(), String> {
    if !hooks.enabled() {
        return Err("extensions are switched off".to_owned());
    }
    if check.under_explicit_policy {
        return Err(
            "this session's permission requests are answered by its own policy (a codeg-cli \
             run, a one-shot session or a chat channel)"
                .to_owned(),
        );
    }
    if !hooks.auto_answer_permissions(check.instance) {
        return Err(format!(
            "extension {} may not answer permission requests (its \"answer permissions \
             automatically\" setting is off)",
            check.instance
        ));
    }
    let Some(option) = check
        .offered
        .iter()
        .find(|option| option.option_id == check.option_id)
    else {
        return Err(format!(
            "this request offers no option {:?}",
            check.option_id
        ));
    };
    let Some(kind) = PermissionOptionKind::from_acp(&option.kind) else {
        return Err(format!(
            "option {:?} is neither an allow nor a reject; an extension cannot choose it",
            check.option_id
        ));
    };
    if kind.is_allow() {
        if check.chain_running {
            return Err(
                "an extension is still deciding this request; it can be rejected, not allowed"
                    .to_owned(),
            );
        }
        if check.cannot_allow {
            return Err(
                "no extension may allow this request (an extension failed on it, or its input \
                 was too large to show in full); it can be rejected, not allowed"
                    .to_owned(),
            );
        }
    }
    Ok(())
}

/// Whether the connection's permission requests belong to an explicit policy
/// (plan deltas D11): a `codeg-cli` run (`cli_run`, its `Wait` policy
/// included), a one-shot session (`owner_window_label`, see
/// `one_shot::is_one_shot_owner`), or what the root crate's
/// [`crate::acp::ext_bridge::ExplicitPermissionPolicy`] says of
/// `connection_id` (asked only with a `bridge`, from [`installed_bridge`]).
/// Synchronous and cheap.
pub fn under_explicit_policy(
    bridge: Option<&ExtensionBridge>,
    connection_id: &str,
    owner_window_label: &str,
    cli_run: bool,
) -> bool {
    cli_run
        || crate::acp::one_shot::is_one_shot_owner(owner_window_label)
        || bridge.is_some_and(|bridge| bridge.explicit_policy_governs(connection_id))
}

/// The hook input for one queued request (plan §7.4 "输入"): the session's
/// conversation, folder and agent, the request id, the tool call taken from
/// the card's `tool_call` JSON ([`hook_tool_call`]) and the offered options
/// ([`hook_options`]). Ids travel as decimal strings.
pub fn hook_input(
    conversation_id: Option<i32>,
    folder_id: Option<i32>,
    agent_type: AgentType,
    request_id: &str,
    tool_call: &Value,
    options: &[PermissionOptionInfo],
) -> PermissionRequestInput {
    PermissionRequestInput {
        conversation_id: conversation_id.map(|id| id.to_string()),
        folder_id: folder_id.map(|id| id.to_string()),
        agent: agent_type.as_wire().into_owned(),
        request_id: request_id.to_owned(),
        tool_call: hook_tool_call(tool_call),
        options: hook_options(options),
    }
}

/// The card's `tool_call` JSON as extensions see it: `toolCallId`, `kind`,
/// `title`, `locations`, and `rawInput` as sent — or, when its JSON text is
/// larger than `MAX_RAW_INPUT_BYTES`, the first 1 MB of that text (cut on a
/// character boundary) as a string with `rawInputTruncated` set (such a
/// request can be rejected by an extension but never allowed).
pub fn hook_tool_call(tool_call: &Value) -> PermissionToolCall {
    let text_field = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| tool_call.get(*key).and_then(Value::as_str))
            .map(str::to_owned)
    };
    let locations = tool_call
        .get("locations")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let path = item.get("path")?.as_str()?.to_owned();
                    let line = item
                        .get("line")
                        .and_then(Value::as_u64)
                        .and_then(|line| u32::try_from(line).ok());
                    Some(ToolLocation { path, line })
                })
                .collect()
        })
        .unwrap_or_default();
    let raw = tool_call
        .get("rawInput")
        .or_else(|| tool_call.get("raw_input"))
        .filter(|raw| !raw.is_null());
    let (raw_input, raw_input_truncated) = match raw {
        None => (None, false),
        Some(raw) => clip_raw_input(raw),
    };
    PermissionToolCall {
        tool_call_id: text_field(&["toolCallId", "tool_call_id"]),
        kind: text_field(&["kind"]),
        title: text_field(&["title"]),
        locations,
        raw_input,
        raw_input_truncated,
    }
}

/// `raw` as extensions get it, and whether it was cut.
fn clip_raw_input(raw: &Value) -> (Option<Value>, bool) {
    // Serializing a `Value` cannot fail.
    let text = serde_json::to_string(raw).unwrap_or_default();
    if text.len() <= MAX_RAW_INPUT_BYTES {
        return (Some(raw.clone()), false);
    }
    let mut end = MAX_RAW_INPUT_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (Some(Value::String(text[..end].to_owned())), true)
}

/// Announces a request that entered the permission queue for the extensions
/// to decide first (plan §6.4: every request has `permission.requested`; one
/// that goes straight to a card is announced from the ACP bus when it
/// shows, and the projection announces each request once). `tool_call` is
/// the card's. Synchronous, never blocks; nothing happens without an
/// installed sink.
pub fn announce_deciding(
    connection_id: &str,
    request_id: &str,
    tool_call: &Value,
    options: &[PermissionOptionInfo],
) {
    codeg_extension::events::emit_backend_event(
        codeg_extension::events::BackendEvent::PermissionRequested {
            connection_id: connection_id.to_owned(),
            request_id: request_id.to_owned(),
            tool_call: tool_call.clone(),
            options: hook_options(options),
        },
    );
}

/// The offered options as extensions see them. Options whose `kind` is not
/// one of the four ACP kinds are left out: an extension can never pick them.
pub fn hook_options(options: &[PermissionOptionInfo]) -> Vec<PermissionOption> {
    options
        .iter()
        .filter_map(|option| {
            Some(PermissionOption {
                option_id: option.option_id.clone(),
                name: option.name.clone(),
                kind: PermissionOptionKind::from_acp(&option.kind)?,
            })
        })
        .collect()
}

/// Whether the request is to be marked "cannot allow" from the start: its
/// raw input was cut for the hook input.
pub fn input_cannot_allow(input: &PermissionRequestInput) -> Option<CannotAllowReason> {
    input
        .tool_call
        .raw_input_truncated
        .then_some(CannotAllowReason::RawInputTruncated)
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
        /// The extension's reason for a rejection, told in the session.
        reason: Option<String>,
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
/// allow (and is downgraded here too, should a result say both);
/// `cannot_allow` is returned so the caller records it on the queue entry
/// (later extension allows are refused too).
pub fn chain_outcome(result: &PermissionHookResult) -> (ChainOutcome, Option<CannotAllowReason>) {
    let outcome = match (&result.verdict, &result.cannot_allow) {
        (PermissionVerdict::Allow { .. }, Some(because)) => ChainOutcome::Ask {
            reason: AskReason::CannotAllow {
                because: because.clone(),
            },
        },
        (
            PermissionVerdict::Allow {
                instance,
                option_id,
                ..
            },
            _,
        ) => ChainOutcome::Answer {
            option_id: option_id.clone(),
            origin: PermissionAnswerOrigin::Extension {
                instance: instance.clone(),
            },
            reason: None,
        },
        (
            PermissionVerdict::Reject {
                instance,
                option_id,
                reason,
                ..
            },
            _,
        ) => ChainOutcome::Answer {
            option_id: option_id.clone(),
            origin: PermissionAnswerOrigin::Extension {
                instance: instance.clone(),
            },
            reason: reason.clone(),
        },
        (PermissionVerdict::Ask { reason }, _) => ChainOutcome::Ask {
            reason: reason.clone(),
        },
    };
    (outcome, result.cannot_allow.clone())
}

/// What the session is told when a request goes to the user because of
/// `reason` (plan §7.4: "降级的请求在卡片上标出原因"). `None` when no
/// extension took a position: nothing happened worth saying.
pub fn ask_notice(reason: &AskReason) -> Option<SessionNotice> {
    let (severity, title, description) = match reason {
        AskReason::NoDecision => return None,
        AskReason::ExtensionAsked { instance, reason } => (
            "info",
            format!("Extension {instance} leaves this permission request to you"),
            reason.clone(),
        ),
        AskReason::CannotAllow {
            because: CannotAllowReason::ExtensionFailed { instance },
        } => (
            "warning",
            format!("Extension {instance} failed, so you decide this permission request"),
            Some("After an extension fails, no extension may allow the request.".to_owned()),
        ),
        AskReason::CannotAllow {
            because: CannotAllowReason::RawInputTruncated,
        } => (
            "warning",
            "Extensions could not see this request in full, so you decide it".to_owned(),
            Some("Its input was larger than extensions are shown.".to_owned()),
        ),
        AskReason::NoMatchingOption { instance, decision } => (
            "warning",
            format!(
                "Extension {instance} answered \"{}\", which this request offers no single \
                 option for, so you decide it",
                decision
                    .option_kind()
                    .map(PermissionOptionKind::as_str)
                    .unwrap_or("ask")
            ),
            None,
        ),
    };
    Some(crate::acp::ext_launch::session_notice(
        severity,
        title,
        description,
    ))
}

/// What the session is told when an extension's answer was not used and the
/// request goes to the user.
pub fn refused_notice(instance: &codeg_extension::InstanceId, why: &str) -> SessionNotice {
    crate::acp::ext_launch::session_notice(
        "warning",
        format!("The answer of extension {instance} was not used, so you decide this permission request"),
        Some(why.to_owned()),
    )
}

/// What the approval record of a call says when an extension's answer settled
/// it (plan §7.4 "每次自动应答都在会话里留下记录"): the option's label, whose
/// answer it was, and why.
pub fn answered_label(
    option_name: &str,
    instance: &codeg_extension::InstanceId,
    reason: Option<&str>,
) -> String {
    let why = reason
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .map(|reason| format!(": {reason}"))
        .unwrap_or_default();
    format!("{option_name} · {instance}{why}")
}

/// What the session is told when an extension's answer settled a request
/// about no call, which has no record to say it.
pub fn answered_notice(
    instance: &codeg_extension::InstanceId,
    reason: Option<&str>,
) -> SessionNotice {
    crate::acp::ext_launch::session_notice(
        "info",
        format!("Extension {instance} answered a permission request"),
        reason
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .map(str::to_owned),
    )
}

/// The option of a request `decision` picks — an extension's
/// `permissions/respond` (CCR M1-1) — with the same rule as a hook's
/// decision ([`select_option`] over [`hook_options`]: "once" and "always"
/// never mixed up, an `unknown` kind never chosen); `Err` with the reason
/// when there is no single such option (or the decision is `ask`).
pub fn decision_option(
    decision: PermissionDecision,
    offered: &[PermissionOptionInfo],
) -> Result<String, String> {
    let options = hook_options(offered);
    match select_option(decision, &options) {
        Some(option) => Ok(option.option_id.clone()),
        None => Err(match decision.option_kind() {
            Some(kind) => format!("this request offers no single \"{}\" option", kind.as_str()),
            None => "\"ask\" answers nothing: the request stays with the user".to_owned(),
        }),
    }
}

/// What an extension's `permissions/respond` settled (CCR M1-1): the
/// settlement, and the option the decision picked when it picked one.
pub type DecisionSettlement = (PermissionSettlement, Option<String>);

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_extension::testing::hooks::{permission_allowed, permission_rejected};
    use codeg_extension::testing::{activation, instance, FakeHooks};
    use serde_json::json;

    fn option(id: &str, kind: &str) -> PermissionOptionInfo {
        PermissionOptionInfo {
            option_id: id.to_owned(),
            name: id.to_owned(),
            kind: kind.to_owned(),
            meta: None,
        }
    }

    fn offered() -> Vec<PermissionOptionInfo> {
        vec![
            option("yes", "allow_once"),
            option("always", "allow_always"),
            option("no", "reject_once"),
        ]
    }

    fn check<'a>(
        who: &'a codeg_extension::InstanceId,
        option_id: &'a str,
        offered: &'a [PermissionOptionInfo],
    ) -> ExtensionAnswerCheck<'a> {
        ExtensionAnswerCheck {
            instance: who,
            option_id,
            offered,
            chain_running: false,
            cannot_allow: false,
            under_explicit_policy: false,
        }
    }

    fn bridge_with(hooks: &Arc<FakeHooks>) -> ExtensionBridge {
        ExtensionBridge {
            hooks: hooks.clone() as Arc<dyn ExtensionHooks>,
            ..ExtensionBridge::noop()
        }
    }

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
        assert!(installed_bridge().is_none());
        let request = QueuedRequestState {
            offered: &[],
            chain_running: true,
            cannot_allow: true,
            under_explicit_policy: true,
        };
        assert_eq!(
            refused_answer(None, &PermissionAnswerOrigin::User, "allow", Some(request)),
            None
        );
        // Only an extension's answer is ever checked, whatever the entry.
        let hooks = FakeHooks::new();
        let bridge = bridge_with(&hooks);
        assert_eq!(
            refused_answer(
                Some(&bridge),
                &PermissionAnswerOrigin::User,
                "allow",
                Some(request)
            ),
            None
        );
    }

    #[test]
    fn ext_permission_hook_chain_only_while_a_hook_listens() {
        let hooks = FakeHooks::new();
        let bridge = bridge_with(&hooks);
        assert!(hook_chain_for(&bridge).is_some());
        hooks.set_handles(HookEvent::PermissionRequest, false);
        assert!(hook_chain_for(&bridge).is_none());
        hooks.set_handles(HookEvent::PermissionRequest, true);
        hooks.set_enabled(false);
        assert!(hook_chain_for(&bridge).is_none());
        assert!(hook_chain_for(&ExtensionBridge::noop()).is_none());
    }

    #[test]
    fn ext_permission_cli_run_one_shot_and_im_sessions_skip_hooks() {
        // The decision `admit_permission` takes before it parks a request as
        // "deciding": under any explicit policy it never does, so
        // `permission_request` is never called and the card is published for
        // the policy owner as before (connection.rs test of the same name
        // covers the queue side).
        struct OnlyIm;
        impl crate::acp::ext_bridge::ExplicitPermissionPolicy for OnlyIm {
            fn governs(&self, connection_id: &str) -> bool {
                connection_id == "im-conn"
            }
        }
        let hooks = FakeHooks::new();
        let bridge = ExtensionBridge {
            explicit_policy: Some(Arc::new(OnlyIm)),
            ..bridge_with(&hooks)
        };
        // A `codeg-cli` run, `Wait` included (`cli_run` is any tag).
        assert!(under_explicit_policy(
            Some(&bridge),
            "ui-conn",
            "main",
            true
        ));
        // A one-shot session.
        assert!(under_explicit_policy(
            Some(&bridge),
            "ui-conn",
            crate::acp::one_shot::OWNER_LABEL,
            false
        ));
        // A session an IM channel started (the root crate's probe).
        assert!(under_explicit_policy(
            Some(&bridge),
            "im-conn",
            "chat_channel:1:u",
            false
        ));
        // Anything else.
        assert!(!under_explicit_policy(
            Some(&bridge),
            "ui-conn",
            "main",
            false
        ));
        assert!(!under_explicit_policy(None, "im-conn", "main", false));

        // And an extension's answer to such a session is refused.
        let who = instance("acme.guard");
        let offered = offered();
        let mut answer = check(&who, "no", &offered);
        answer.under_explicit_policy = true;
        assert!(check_extension_answer_with(hooks.as_ref(), answer).is_err());
    }

    #[test]
    fn ext_permission_switch_off_refuses_hook_and_respond_answers() {
        let hooks = FakeHooks::new();
        let who = instance("acme.guard");
        let offered = offered();
        assert_eq!(
            check_extension_answer_with(hooks.as_ref(), check(&who, "yes", &offered)),
            Ok(())
        );
        // The extension's own "answer permissions automatically" switch.
        hooks.set_auto_answer(who.clone(), false);
        for option_id in ["yes", "no"] {
            let refused =
                check_extension_answer_with(hooks.as_ref(), check(&who, option_id, &offered))
                    .expect_err("switched off");
            assert!(refused.contains("acme.guard"), "{refused}");
        }
        // Another extension is not affected.
        let other = instance("acme.other");
        assert!(check_extension_answer_with(hooks.as_ref(), check(&other, "no", &offered)).is_ok());
        // Extensions as a whole switched off.
        hooks.set_auto_answer(who.clone(), true);
        hooks.set_enabled(false);
        assert!(check_extension_answer_with(hooks.as_ref(), check(&who, "no", &offered)).is_err());
        // Through the seam: InvalidState for an open request.
        let bridge = bridge_with(&hooks);
        let request = QueuedRequestState {
            offered: &offered,
            chain_running: false,
            cannot_allow: false,
            under_explicit_policy: false,
        };
        let origin = PermissionAnswerOrigin::Extension { instance: who };
        assert!(refused_answer(Some(&bridge), &origin, "no", Some(request)).is_some());
        // An unknown request is left to settle as NotFound.
        assert_eq!(refused_answer(Some(&bridge), &origin, "no", None), None);
    }

    #[tokio::test]
    async fn ext_permission_chain_failure_can_reject_but_not_allow() {
        let failing = activation("acme.guard", "a1");
        let hooks = FakeHooks::new();
        hooks.fail(HookEvent::PermissionRequest, &failing, false);
        // The result the chain makes of a failure: ask, marked.
        let result = hooks
            .permission_request(PermissionRequestInput {
                conversation_id: None,
                folder_id: None,
                agent: "codex".to_owned(),
                request_id: "r1".to_owned(),
                tool_call: PermissionToolCall::default(),
                options: Vec::new(),
            })
            .await;
        let (outcome, cannot_allow) = chain_outcome(&result);
        assert_eq!(
            outcome,
            ChainOutcome::Ask {
                reason: AskReason::CannotAllow {
                    because: CannotAllowReason::ExtensionFailed {
                        instance: failing.instance.clone()
                    }
                }
            }
        );
        assert!(cannot_allow.is_some());
        // A later allow from a chain that says both is still not an answer.
        let mut both = permission_allowed(&activation("acme.later", "b1"), "yes", false);
        both.cannot_allow = cannot_allow.clone();
        assert!(matches!(chain_outcome(&both).0, ChainOutcome::Ask { .. }));

        // On the marked entry: a reject (chain or permissions/respond) is
        // accepted, an allow is not.
        let who = instance("acme.later");
        let offered = offered();
        let mut answer = check(&who, "yes", &offered);
        answer.cannot_allow = true;
        assert!(check_extension_answer_with(hooks.as_ref(), answer).is_err());
        answer.option_id = "always";
        assert!(check_extension_answer_with(hooks.as_ref(), answer).is_err());
        answer.option_id = "no";
        assert!(check_extension_answer_with(hooks.as_ref(), answer).is_ok());
        let rejected = permission_rejected(&activation("acme.later", "b1"), "no", "nope");
        assert_eq!(
            chain_outcome(&rejected).0,
            ChainOutcome::Answer {
                option_id: "no".to_owned(),
                origin: PermissionAnswerOrigin::Extension { instance: who },
                reason: Some("nope".to_owned()),
            }
        );
    }

    #[test]
    fn ext_permission_truncated_raw_input_cannot_be_allowed() {
        // A raw input whose JSON text is over 1 MB, ending on a multi-byte
        // character right at the cut.
        let mut command = "x".repeat(MAX_RAW_INPUT_BYTES - 15);
        command.push_str("ééééééééé");
        let tool_call = json!({
            "toolCallId": "call-1",
            "kind": "execute",
            "title": "big",
            "locations": [{ "path": "/repo/a", "line": 3 }, { "path": "/repo/b" }],
            "rawInput": { "command": command },
        });
        let seen = hook_tool_call(&tool_call);
        assert!(seen.raw_input_truncated);
        let Some(Value::String(cut)) = &seen.raw_input else {
            panic!("a truncated input is a string");
        };
        assert!(cut.len() <= MAX_RAW_INPUT_BYTES);
        assert!(cut.len() > MAX_RAW_INPUT_BYTES - 4);
        assert!(cut.starts_with("{\"command\":\"xxx"));
        assert_eq!(seen.tool_call_id.as_deref(), Some("call-1"));
        assert_eq!(seen.kind.as_deref(), Some("execute"));
        assert_eq!(
            seen.locations,
            [
                ToolLocation {
                    path: "/repo/a".to_owned(),
                    line: Some(3)
                },
                ToolLocation {
                    path: "/repo/b".to_owned(),
                    line: None
                }
            ]
        );
        let input = hook_input(
            Some(7),
            None,
            AgentType::Codex,
            "r1",
            &tool_call,
            &offered(),
        );
        assert_eq!(input.conversation_id.as_deref(), Some("7"));
        assert_eq!(
            input_cannot_allow(&input),
            Some(CannotAllowReason::RawInputTruncated)
        );

        // The mark refuses an allow, never a reject.
        let hooks = FakeHooks::new();
        let who = instance("acme.guard");
        let offered = offered();
        let mut answer = check(&who, "yes", &offered);
        answer.cannot_allow = true;
        assert!(check_extension_answer_with(hooks.as_ref(), answer).is_err());
        answer.option_id = "no";
        assert!(check_extension_answer_with(hooks.as_ref(), answer).is_ok());

        // A small input travels as sent.
        let small = hook_tool_call(&json!({ "rawInput": { "a": 1 } }));
        assert!(!small.raw_input_truncated);
        assert_eq!(small.raw_input, Some(json!({ "a": 1 })));
        assert_eq!(
            input_cannot_allow(&hook_input(
                None,
                None,
                AgentType::Codex,
                "r2",
                &json!({}),
                &[]
            )),
            None
        );
    }

    #[test]
    fn ext_permission_decision_maps_once_and_always_strictly() {
        let only_always = hook_options(&[
            option("always", "allow_always"),
            option("no", "reject_once"),
            option("weird", "unknown"),
        ]);
        // The unknown kind is never shown to extensions.
        assert_eq!(only_always.len(), 2);
        assert_eq!(
            select_option(PermissionDecision::AllowOnce, &only_always),
            None
        );
        assert_eq!(
            select_option(PermissionDecision::AllowAlways, &only_always)
                .map(|o| o.option_id.as_str()),
            Some("always")
        );
        let with_always_reject = hook_options(&[
            option("no", "reject_once"),
            option("never", "reject_always"),
        ]);
        assert_eq!(
            select_option(PermissionDecision::RejectAlways, &with_always_reject)
                .map(|o| o.option_id.as_str()),
            Some("never")
        );
        let doubled = hook_options(&[option("a", "allow_once"), option("b", "allow_once")]);
        assert_eq!(select_option(PermissionDecision::AllowOnce, &doubled), None);

        // At settle time the option must be one this request offers, and
        // one of the four kinds.
        let hooks = FakeHooks::new();
        let who = instance("acme.guard");
        let offered = vec![option("always", "allow_always"), option("weird", "unknown")];
        assert!(check_extension_answer_with(hooks.as_ref(), check(&who, "yes", &offered)).is_err());
        assert!(
            check_extension_answer_with(hooks.as_ref(), check(&who, "weird", &offered)).is_err()
        );
        assert!(
            check_extension_answer_with(hooks.as_ref(), check(&who, "always", &offered)).is_ok()
        );
    }

    #[test]
    fn ext_permission_respond_while_the_chain_runs_is_invalid_state() {
        let hooks = FakeHooks::new();
        let bridge = bridge_with(&hooks);
        let who = instance("acme.guard");
        let offered = offered();
        let running = QueuedRequestState {
            offered: &offered,
            chain_running: true,
            cannot_allow: false,
            under_explicit_policy: false,
        };
        let origin = PermissionAnswerOrigin::Extension {
            instance: who.clone(),
        };
        let refused =
            refused_answer(Some(&bridge), &origin, "yes", Some(running)).expect("allow refused");
        assert!(refused.contains("still deciding"), "{refused}");
        // A reject is accepted while the chain runs.
        assert_eq!(
            refused_answer(Some(&bridge), &origin, "no", Some(running)),
            None
        );
        // Once the chain is over the allow is accepted.
        let over = QueuedRequestState {
            chain_running: false,
            ..running
        };
        assert_eq!(
            refused_answer(Some(&bridge), &origin, "yes", Some(over)),
            None
        );
    }

    #[test]
    fn ext_permission_codex_elicitation_goes_through_the_same_chain() {
        // A codex approval `elicitation/create` is admitted through the same
        // `admit_permission` (connection.rs), with the card codeg synthesizes
        // for it and options taken from the approval: the chain sees it the
        // same way, and its answer maps onto those options.
        let tool_call = json!({
            "toolCallId": "call-7",
            "title": "Allow the MCP tool `deploy` to run?",
            "kind": "execute",
            "status": "pending",
            "content": [{
                "type": "content",
                "content": { "type": "text", "text": "Allow the MCP tool `deploy` to run?" }
            }],
        });
        let options = vec![
            option("approve", "allow_once"),
            option("approve_session", "allow_always"),
            option("decline", "reject_once"),
        ];
        let input = hook_input(
            Some(3),
            Some(1),
            AgentType::Codex,
            "req-9",
            &tool_call,
            &options,
        );
        assert_eq!(input.agent, "codex");
        assert_eq!(input.request_id, "req-9");
        assert_eq!(input.tool_call.kind.as_deref(), Some("execute"));
        assert_eq!(input.tool_call.tool_call_id.as_deref(), Some("call-7"));
        assert_eq!(input.options.len(), 3);
        assert_eq!(
            select_option(PermissionDecision::RejectOnce, &input.options)
                .map(|o| o.option_id.as_str()),
            Some("decline")
        );
        let result = permission_rejected(&activation("acme.guard", "a1"), "decline", "no deploys");
        assert_eq!(
            chain_outcome(&result).0,
            ChainOutcome::Answer {
                option_id: "decline".to_owned(),
                origin: PermissionAnswerOrigin::Extension {
                    instance: instance("acme.guard")
                },
                reason: Some("no deploys".to_owned()),
            }
        );
        let hooks = FakeHooks::new();
        let who = instance("acme.guard");
        assert!(
            check_extension_answer_with(hooks.as_ref(), check(&who, "decline", &options)).is_ok()
        );
    }

    #[test]
    fn ext_permission_ask_reasons_are_told() {
        assert!(ask_notice(&AskReason::NoDecision).is_none());
        let failed = ask_notice(&AskReason::CannotAllow {
            because: CannotAllowReason::ExtensionFailed {
                instance: instance("acme.guard"),
            },
        })
        .expect("told");
        assert_eq!(failed.severity, "warning");
        assert!(failed.title.contains("acme.guard"));
        let mismatch = ask_notice(&AskReason::NoMatchingOption {
            instance: instance("acme.guard"),
            decision: PermissionDecision::AllowOnce,
        })
        .expect("told");
        assert!(mismatch.title.contains("allow_once"));
        let guard = instance("acme.guard");
        assert_eq!(answered_label("Yes", &guard, None), "Yes · acme.guard");
        assert_eq!(
            answered_label("No", &guard, Some(" not on main ")),
            "No · acme.guard: not on main"
        );
        let answered = answered_notice(&guard, None);
        assert_eq!(answered.severity, "info");
        assert_eq!(answered.description, None);
    }

    #[test]
    fn ext_permission_respond_decision_picks_the_one_matching_option() {
        // CCR M1-1: `permissions/respond` maps its decision like a hook's.
        let offered = [
            option("yes", "allow_once"),
            option("never", "reject_always"),
            option("weird", "unknown"),
        ];
        assert_eq!(
            decision_option(PermissionDecision::AllowOnce, &offered),
            Ok("yes".to_owned())
        );
        assert_eq!(
            decision_option(PermissionDecision::RejectAlways, &offered),
            Ok("never".to_owned())
        );
        assert!(decision_option(PermissionDecision::AllowAlways, &offered).is_err());
        assert!(decision_option(PermissionDecision::RejectOnce, &offered).is_err());
        assert!(decision_option(PermissionDecision::Ask, &offered).is_err());
        let doubled = [option("a", "allow_once"), option("b", "allow_once")];
        assert!(decision_option(PermissionDecision::AllowOnce, &doubled).is_err());
    }

    #[test]
    fn ext_permission_announce_deciding_emits_permission_requested() {
        use codeg_extension::events::{capture, BackendEvent};

        let (recorder, _guard) = capture::record();
        let tool_call = json!({ "toolCallId": "t1", "title": "rm -rf build" });
        announce_deciding(
            "conn-1",
            "r1",
            &tool_call,
            &[option("yes", "allow_once"), option("odd", "something_else")],
        );

        assert_eq!(
            recorder.take(),
            vec![BackendEvent::PermissionRequested {
                connection_id: "conn-1".to_owned(),
                request_id: "r1".to_owned(),
                tool_call,
                // As extensions see them: unknown kinds left out.
                options: vec![PermissionOption {
                    option_id: "yes".to_owned(),
                    name: "yes".to_owned(),
                    kind: PermissionOptionKind::AllowOnce,
                }],
            }]
        );
    }
}
