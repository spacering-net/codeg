//! codex driver: `limits` (task D3).
//!
//! Codex's errors as contract [`Failure`]s, and its rate-limit snapshots as
//! usage-limit evidence (DESIGN §5C, §16.3; R7 §2.2, §4.14):
//!
//! - `codexErrorInfo` decides first: `usageLimitExceeded` and the four
//!   spend-limit codes (API key / project / organization / gateway) are
//!   usage limits (`LimitHit{Window|Credits, Account}`, Codex's own message
//!   shown as is); `rateLimitExceeded` is throttling unless the snapshot
//!   shows the bucket spent (the failing model's own bucket first, then the
//!   account's; a window at 100% only with a reset still ahead, or
//!   `ordinaryUsageAllowed: false`); `unauthorized` and HTTP 401 are sign-in failures (a
//!   gateway's 401 arrives as `httpConnectionFailed{401}`); the context
//!   window, the policy codes and overload have their classes.
//! - Without a code, the text: the catalog's limit patterns, Codex's own
//!   "You've hit your usage limit" wording (with the model when it names
//!   one), the ChatGPT-plan model entitlement message.
//! - `error{willRetry: true}` is a retry in progress: nothing.
//!
//! [`record_rate_limits`] hands `account/rateLimits/read` to the usage-limit
//! evidence (B11): `ordinaryUsageAllowed: false` exhausts the account, the
//! credit balance says whether credits carry it past the windows.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use chrono::{DateTime, TimeZone, Utc};
use codeg_protocol::agent::{
    CredentialBinding, Failure, FailureClass, LimitHit, LimitKind, LimitScope, ResolvedLaunch,
};
use codeg_protocol::models::agent::AgentType;
use regex::Regex;
use serde_json::Value;

use super::pool::PoolError;
use super::transport::RequestError;
use super::types::{
    AccountRateLimitsUpdatedNotification, CodexErrorCode, CodexErrorInfo, ErrorNotification,
    GetAccountRateLimitsResponse, RateLimitSnapshot, RateLimitWindow, RpcError, TurnError,
};
use crate::agents::catalog;
use crate::driver::shell::SessionTarget;
use crate::drivers::refuses_history;
use crate::usage_limits::evidence::codex_limit_hit;
use crate::usage_limits::{self, Allowance};

/// The provider a launch's hits are for when it names none.
pub const OPENAI: &str = "openai";

/// The bucket the account's plan windows are in (`rateLimitsByLimitId`).
const MAIN_BUCKET: &str = "codex";

/// Codex's "You've hit your usage limit for <model>." (TUI wording, either
/// apostrophe).
static MODEL_USAGE_LIMIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)hit your usage limit for (.+?)\.(?:\s|$)").expect("a valid pattern")
});

/// A ChatGPT plan that doesn't include the model.
const NOT_ENTITLED: &str = "not supported when using codex with a chatgpt account";

/// What a failure is classified against.
#[derive(Debug, Clone, Copy)]
pub struct LimitCx<'a> {
    /// The launch's credential: every hit names it.
    pub binding: &'a CredentialBinding,
    /// The launch's provider ([`provider_of`]).
    pub provider: &'a str,
    /// The model the turn asked for, when known: a model-scoped limit names
    /// it.
    pub model: Option<&'a str>,
    /// What Codex last told of the account's rate limits, if anything: a
    /// spent bucket turns throttling into a usage limit and gives the reset.
    pub rate_limits: Option<&'a GetAccountRateLimitsResponse>,
    pub now: DateTime<Utc>,
}

/// The provider a launch's limits are for: its provider binding's, else
/// OpenAI.
pub fn provider_of(launch: &ResolvedLaunch) -> &str {
    launch
        .provider_binding
        .as_ref()
        .map(|binding| binding.provider.as_str())
        .filter(|provider| !provider.is_empty())
        .unwrap_or(OPENAI)
}

/// A failed turn's error (`turn/completed.turn.error`, the last `error`).
pub fn classify_turn_error(cx: &LimitCx<'_>, error: &TurnError) -> Failure {
    let message = if error.message.trim().is_empty() {
        error.additional_details.clone().unwrap_or_default()
    } else {
        error.message.clone()
    };
    classify(
        cx,
        &message,
        error.codex_error_info.as_ref(),
        error.additional_details.as_deref(),
    )
}

/// An `error` notification: `None` while Codex retries (`willRetry`).
pub fn classify_error_notification(
    cx: &LimitCx<'_>,
    notification: &ErrorNotification,
) -> Option<Failure> {
    if notification.will_retry {
        return None;
    }
    Some(classify_turn_error(cx, &notification.error))
}

/// A JSON-RPC error answering a request (`turn/start` refused, a resume
/// failing): `data.codexErrorInfo` when Codex sends it, else the error's
/// own type and text.
pub fn classify_rpc_error(cx: &LimitCx<'_>, error: &RpcError) -> Failure {
    let info = error
        .data
        .as_ref()
        .and_then(|data| data.get("codexErrorInfo"))
        .and_then(|info| serde_json::from_value::<CodexErrorInfo>(info.clone()).ok());
    if let Some(info) = &info {
        return classify(cx, &error.message, Some(info), None);
    }
    let native = error
        .data_type()
        .map(str::to_owned)
        .unwrap_or_else(|| error.code.to_string());
    let lower = error.message.to_lowercase();
    let mut failure = if error.is_thread_closing() {
        retryable(Failure::new(FailureClass::Transport, &error.message))
    } else if let Some(failure) = from_text(cx, &error.message) {
        failure
    } else if error.data_type() == Some("modelProviderNotConfigured")
        || lower.contains("model provider")
        || lower.contains("active writer")
        || matches!(
            error.code,
            RpcError::INVALID_REQUEST | RpcError::METHOD_NOT_FOUND | INVALID_PARAMS
        )
    {
        Failure::new(FailureClass::Request, &error.message)
    } else {
        Failure::new(FailureClass::Other, &error.message)
    };
    failure.native_code = Some(native);
    failure.history_incompatible |= history_incompatible(&error.message, None);
    failure
}

/// JSON-RPC's "invalid params".
const INVALID_PARAMS: i64 = -32602;

/// A request to the app-server that got no result, outside a turn (sign-in,
/// trust, readiness): Codex's refusal as [`classify_rpc_error`] reads it
/// without a credential context, a closed process as a retryable transport
/// failure. A thread Codex never saved, or whose rollout is gone, has the
/// native code the host knows a missing session by
/// ([`SessionTarget::NOT_FOUND`]).
pub fn request_failure(error: &RequestError) -> Failure {
    match error {
        RequestError::Rpc { error: rpc, .. } => {
            let mut failure = Failure::new(FailureClass::Request, error.to_string());
            failure.native_code = rpc
                .data_type()
                .map(str::to_owned)
                .or_else(|| Some(rpc.code.to_string()));
            if rpc.is_thread_unsaved() {
                failure.native_code = Some(SessionTarget::NOT_FOUND.to_owned());
            } else if rpc.code == RpcError::INTERNAL_ERROR {
                failure.class = FailureClass::Other;
            }
            failure
        }
        RequestError::Closed { .. } => {
            retryable(Failure::new(FailureClass::Transport, error.to_string()))
        }
        RequestError::ResponseTooLarge { .. }
        | RequestError::Encode { .. }
        | RequestError::Decode { .. } => Failure::new(FailureClass::Other, error.to_string()),
    }
}

/// An app-server that could not be had: a refused `-c` key or a field Codex
/// doesn't know is a config error; a failed spawn or handshake is transport.
pub fn pool_failure(error: &PoolError) -> Failure {
    match error {
        PoolError::ConfigKeyRefused { .. } | PoolError::MalformedConfig { .. } => {
            Failure::new(FailureClass::Request, error.to_string())
        }
        _ if error.unknown_config_field().is_some() => {
            Failure::new(FailureClass::Request, error.to_string())
        }
        _ => retryable(Failure::new(FailureClass::Transport, error.to_string())),
    }
}

fn classify(
    cx: &LimitCx<'_>,
    message: &str,
    info: Option<&CodexErrorInfo>,
    details: Option<&str>,
) -> Failure {
    let mut failure = match info {
        Some(CodexErrorInfo::Code(code)) => from_code(cx, message, code),
        Some(info) if info.http_status().is_some() => {
            from_status(cx, message, info.http_status().unwrap_or_default(), details)
        }
        Some(
            CodexErrorInfo::HttpConnectionFailed(_)
            | CodexErrorInfo::ResponseStreamConnectionFailed(_)
            | CodexErrorInfo::ResponseStreamDisconnected(_)
            | CodexErrorInfo::ResponseTooManyFailedAttempts(_),
        ) => from_text(cx, message)
            .unwrap_or_else(|| retryable(Failure::new(FailureClass::Transport, message))),
        Some(CodexErrorInfo::ActiveTurnNotSteerable { .. }) => {
            Failure::new(FailureClass::Request, message)
        }
        Some(CodexErrorInfo::Unknown(_)) | None => from_text(cx, message)
            .or_else(|| details.and_then(|details| from_text(cx, details)))
            .unwrap_or_else(|| Failure::new(FailureClass::Other, message)),
    };
    if failure.native_code.is_none() {
        failure.native_code = info.and_then(CodexErrorInfo::native_code);
    }
    failure.history_incompatible |=
        history_incompatible(message, details) || wont_compact(cx, message);
    failure
}

fn from_code(cx: &LimitCx<'_>, message: &str, code: &CodexErrorCode) -> Failure {
    use CodexErrorCode as C;
    let wire = code.as_wire().map(|wire| Value::String(wire.to_owned()));
    match code {
        C::UsageLimitExceeded
        | C::ApiKeySpendLimitExceeded
        | C::ProjectSpendLimitExceeded
        | C::OrganizationSpendLimitExceeded
        | C::GatewaySpendLimitExceeded => {
            let hit = wire
                .as_ref()
                .and_then(|wire| codex_limit_hit(cx.binding, cx.provider, wire));
            match hit {
                Some(hit) => usage_limit(cx, message, hit),
                None => Failure::new(FailureClass::UsageLimit, message),
            }
        }
        C::RateLimitExceeded => match spent_bucket(cx) {
            Some(spent) => {
                let mut hit = account_hit(cx, LimitKind::Window);
                if let Some(model) = &spent.model {
                    hit.scope = LimitScope::Model {
                        model_id: model.clone(),
                    };
                }
                let mut failure = usage_limit(cx, message, hit);
                failure.reset_at = failure.reset_at.or(spent.reset_at);
                failure
            }
            None => retryable(Failure::new(FailureClass::RateLimited, message)),
        },
        C::ServerOverloaded | C::FlexUnavailable | C::PolicyCapacityUnavailable => {
            retryable(Failure::new(FailureClass::Overloaded, message))
        }
        C::ContextWindowExceeded => Failure::new(FailureClass::Context, message),
        C::SessionBudgetExceeded
        | C::InferenceHookDenied
        | C::CyberPolicy
        | C::BioPolicy
        | C::MisalignmentPolicyViolation
        | C::TooManyDenials => Failure::new(FailureClass::Policy, message),
        C::Unauthorized => Failure::new(FailureClass::Auth, message),
        C::InternalServerError => retryable(Failure::new(FailureClass::Transport, message)),
        C::ModelNotFound | C::BadRequest | C::ThreadRollbackFailed => {
            from_text(cx, message).unwrap_or_else(|| Failure::new(FailureClass::Request, message))
        }
        C::SandboxError | C::Other | C::Unknown(_) => {
            from_text(cx, message).unwrap_or_else(|| Failure::new(FailureClass::Other, message))
        }
    }
}

fn from_status(cx: &LimitCx<'_>, message: &str, status: u16, details: Option<&str>) -> Failure {
    // A usage limit, entitlement or context window the text names outranks
    // the status.
    if let Some(failure) =
        from_text(cx, message).or_else(|| details.and_then(|details| from_text(cx, details)))
    {
        return failure;
    }
    match status {
        401 => Failure::new(FailureClass::Auth, message),
        402 => usage_limit(cx, message, account_hit(cx, LimitKind::Credits)),
        408 => retryable(Failure::new(FailureClass::Transport, message)),
        429 => retryable(Failure::new(FailureClass::RateLimited, message)),
        503 | 529 => retryable(Failure::new(FailureClass::Overloaded, message)),
        _ if (500..600).contains(&status) => {
            retryable(Failure::new(FailureClass::Transport, message))
        }
        _ if (400..500).contains(&status) => Failure::new(FailureClass::Request, message),
        _ => Failure::new(FailureClass::Other, message),
    }
}

/// What the text alone says: a usage limit (the catalog's patterns, Codex's
/// own wording), a model the plan doesn't include, the context window.
fn from_text(cx: &LimitCx<'_>, message: &str) -> Option<Failure> {
    let lower = message.to_lowercase();
    if lower.contains(NOT_ENTITLED) {
        let model = cx.model?;
        let hit = LimitHit {
            kind: LimitKind::NotEntitled,
            scope: LimitScope::Model {
                model_id: model.to_owned(),
            },
            window_id: None,
            credential_binding: cx.binding.clone(),
            provider: cx.provider.to_owned(),
        };
        return Some(usage_limit(cx, message, hit));
    }
    if let Some(pattern) =
        catalog::record(AgentType::Codex).and_then(|record| record.limit_pattern_for(message))
    {
        let scope = match (pattern.model_scoped, cx.model) {
            (true, Some(model)) => LimitScope::Model {
                model_id: model.to_owned(),
            },
            _ => LimitScope::Account,
        };
        let hit = LimitHit {
            kind: pattern.kind,
            scope,
            window_id: None,
            credential_binding: cx.binding.clone(),
            provider: cx.provider.to_owned(),
        };
        return Some(usage_limit(cx, message, hit));
    }
    if lower.contains("hit your usage limit") {
        return Some(usage_limit(cx, message, account_hit(cx, LimitKind::Window)));
    }
    if lower.contains("context window") || lower.contains("context_length_exceeded") {
        return Some(Failure::new(FailureClass::Context, message));
    }
    None
}

/// A usage limit: the hit (model-scoped when Codex's text names the model or
/// the failing model's own bucket is the spent one), reset when the snapshot
/// shows the spent bucket of that scope.
fn usage_limit(cx: &LimitCx<'_>, message: &str, mut hit: LimitHit) -> Failure {
    let spent = match hit.kind {
        LimitKind::Window => spent_bucket(cx),
        _ => None,
    };
    if hit.kind == LimitKind::Window && hit.scope == LimitScope::Account {
        let model = limited_model(message).or_else(|| spent.as_ref()?.model.clone());
        if let Some(model) = model {
            hit.scope = LimitScope::Model { model_id: model };
        }
    }
    let model_scoped = matches!(hit.scope, LimitScope::Model { .. });
    let reset_at = spent
        .filter(|spent| spent.model.is_some() == model_scoped)
        .and_then(|spent| spent.reset_at);
    let mut failure = Failure::new(FailureClass::UsageLimit, message);
    failure.reset_at = reset_at;
    failure.limit = Some(hit);
    failure
}

fn account_hit(cx: &LimitCx<'_>, kind: LimitKind) -> LimitHit {
    LimitHit {
        kind,
        scope: LimitScope::Account,
        window_id: None,
        credential_binding: cx.binding.clone(),
        provider: cx.provider.to_owned(),
    }
}

/// The model in "You've hit your usage limit for <model>.".
fn limited_model(message: &str) -> Option<String> {
    MODEL_USAGE_LIMIT
        .captures(message)
        .and_then(|captures| captures.get(1))
        .map(|model| model.as_str().trim().to_owned())
        .filter(|model| !model.is_empty())
}

fn retryable(mut failure: Failure) -> Failure {
    failure.retryable = true;
    failure
}

/// Whether a thread can't be compacted at a model provider. Codex has the server do it
/// for one it takes for OpenAI's, as it does for a login's thread that went on at
/// another address, and few others can. Without it the thread is full for good. One
/// that failed for something else may be compacted the next time.
fn wont_compact(cx: &LimitCx<'_>, message: &str) -> bool {
    let text = message.to_ascii_lowercase();
    cx.provider != OPENAI
        && text.contains("remote compact")
        && [
            "compaction output item",
            "unexpected status 400",
            "unexpected status 404",
            "unexpected status 405",
            "unexpected status 422",
        ]
        .iter()
        .any(|words| text.contains(words))
}

/// Whether the history can't go on at this provider ([`refuses_history`]).
fn history_incompatible(message: &str, details: Option<&str>) -> bool {
    refuses_history(message) || details.is_some_and(refuses_history)
}

// ---------------------------------------------------------------------------
// Rate limits.
// ---------------------------------------------------------------------------

/// The account's bucket: `rateLimitsByLimitId.codex`, else `rateLimits`
/// when it is the account's (no id, or `codex`).
pub fn main_snapshot(limits: &GetAccountRateLimitsResponse) -> Option<&RateLimitSnapshot> {
    if let Some(snapshot) = limits
        .rate_limits_by_limit_id
        .as_ref()
        .and_then(|by_id| by_id.get(MAIN_BUCKET))
    {
        return Some(snapshot);
    }
    match limits.rate_limits.limit_id.as_deref() {
        None | Some("") | Some(MAIN_BUCKET) => Some(&limits.rate_limits),
        Some(_) => None,
    }
}

fn windows(snapshot: &RateLimitSnapshot) -> impl Iterator<Item = &RateLimitWindow> {
    snapshot.primary.iter().chain(snapshot.secondary.iter())
}

fn unix(seconds: i64) -> Option<DateTime<Utc>> {
    Utc.timestamp_opt(seconds, 0).single()
}

/// Whether credits carry requests past the plan windows: `None` when the
/// snapshot doesn't say.
fn credits_usable(snapshot: &RateLimitSnapshot) -> Option<bool> {
    let credits = snapshot.credits.as_ref()?;
    if credits.unlimited {
        return Some(true);
    }
    let positive = credits
        .balance
        .as_deref()
        .and_then(|balance| balance.trim().parse::<f64>().ok())
        .is_none_or(|balance| balance > 0.0);
    Some(credits.has_credits && positive)
}

/// A bucket the snapshot shows spent.
#[derive(Debug, Clone, PartialEq)]
struct Spent {
    /// When it resets; `None` when only `ordinaryUsageAllowed: false` says
    /// so.
    reset_at: Option<DateTime<Utc>>,
    /// The failing model, when the spent bucket is that model's own.
    model: Option<String>,
}

/// The bucket the failure ran into, when the snapshot shows it spent: the
/// failing model's own bucket first, then the account's. A window at 100%
/// counts only with a reset still ahead (at 100% with no future reset it is
/// throttling); `ordinaryUsageAllowed: false` exhausts the account
/// outright. A bucket whose credits still carry it isn't spent.
fn spent_bucket(cx: &LimitCx<'_>) -> Option<Spent> {
    let limits = cx.rate_limits?;
    if let Some(model) = cx.model {
        let reset = model_snapshot(limits, model)
            .filter(|snapshot| credits_usable(snapshot) != Some(true))
            .and_then(|snapshot| spent_until(snapshot, cx.now));
        if let Some(reset) = reset {
            return Some(Spent {
                reset_at: Some(reset),
                model: Some(model.to_owned()),
            });
        }
    }
    let snapshot = main_snapshot(limits);
    if snapshot.and_then(credits_usable) == Some(true) {
        return None;
    }
    if let Some(reset) = snapshot.and_then(|snapshot| spent_until(snapshot, cx.now)) {
        return Some(Spent {
            reset_at: Some(reset),
            model: None,
        });
    }
    (limits.ordinary_usage_allowed == Some(false)).then_some(Spent {
        reset_at: None,
        model: None,
    })
}

/// The latest reset still ahead among the snapshot's full windows.
fn spent_until(snapshot: &RateLimitSnapshot, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    windows(snapshot)
        .filter(|window| window.used_percent >= 100.0)
        .filter_map(|window| window.resets_at.and_then(unix))
        .filter(|reset| *reset > now)
        .max()
}

/// The model's own bucket in `rateLimitsByLimitId`: one other than the
/// account's whose `normalModelSlug` is the model, or, for a bucket without
/// one, whose limit id or name is (the same words, case and separators
/// aside).
fn model_snapshot<'a>(
    limits: &'a GetAccountRateLimitsResponse,
    model: &str,
) -> Option<&'a RateLimitSnapshot> {
    let wanted = words(model);
    if wanted.is_empty() {
        return None;
    }
    let names_model = |name: Option<&str>| name.is_some_and(|name| words(name) == wanted);
    limits
        .rate_limits_by_limit_id
        .as_ref()?
        .iter()
        .filter(|(id, _)| id.as_str() != MAIN_BUCKET)
        .find(|(id, snapshot)| match snapshot.normal_model_slug.as_deref() {
            Some(slug) if !slug.trim().is_empty() => names_model(Some(slug)),
            _ => names_model(Some(id.as_str())) || names_model(snapshot.limit_name.as_deref()),
        })
        .map(|(_, snapshot)| snapshot)
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

/// What a snapshot says outright about the credential: plan usage blocked
/// (`ordinaryUsageAllowed: false`; `true` proves nothing and is `None`),
/// whether credits carry it, and when the spent windows reset.
pub fn rate_limit_allowance(
    limits: &GetAccountRateLimitsResponse,
    now: DateTime<Utc>,
) -> Allowance {
    let snapshot = main_snapshot(limits);
    let resets_at = snapshot.and_then(|snapshot| spent_until(snapshot, now));
    Allowance {
        plan_allowed: (limits.ordinary_usage_allowed == Some(false)).then_some(false),
        extra_credits_usable: snapshot.and_then(credits_usable),
        resets_at,
    }
}

/// Hand a snapshot to the usage-limit evidence for the launch's credential;
/// returns what was recorded.
pub fn record_rate_limits(
    binding: &CredentialBinding,
    provider: &str,
    limits: &GetAccountRateLimitsResponse,
    now: DateTime<Utc>,
) -> Allowance {
    let allowance = rate_limit_allowance(limits, now);
    usage_limits::record_allowance(binding, provider, allowance);
    allowance
}

/// Fold an `account/rateLimits/updated` into the last snapshot: the bucket
/// it names is replaced, fields it leaves out are kept.
pub fn merge_rate_limits(
    base: &mut GetAccountRateLimitsResponse,
    update: &AccountRateLimitsUpdatedNotification,
) {
    let incoming = &update.rate_limits;
    let id = incoming
        .limit_id
        .clone()
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| MAIN_BUCKET.to_owned());
    let merge = |known: &mut RateLimitSnapshot| {
        if incoming.limit_name.is_some() {
            known.limit_name = incoming.limit_name.clone();
        }
        if incoming.normal_model_slug.is_some() {
            known.normal_model_slug = incoming.normal_model_slug.clone();
        }
        if incoming.primary.is_some() {
            known.primary = incoming.primary.clone();
        }
        if incoming.secondary.is_some() {
            known.secondary = incoming.secondary.clone();
        }
        if incoming.credits.is_some() {
            known.credits = incoming.credits.clone();
        }
        if incoming.spend_control_reached.is_some() {
            known.spend_control_reached = incoming.spend_control_reached;
        }
        if incoming.plan_type.is_some() {
            known.plan_type = incoming.plan_type.clone();
        }
        known.rate_limit_reached_type = incoming.rate_limit_reached_type.clone();
    };
    let top_is_this = match base.rate_limits.limit_id.as_deref() {
        None | Some("") => id == MAIN_BUCKET,
        Some(known) => known == id,
    };
    if top_is_this {
        merge(&mut base.rate_limits);
    }
    // A bucket seen for the first time: the merged top one when it is that
    // bucket, else the update as it came.
    let seed = if top_is_this {
        base.rate_limits.clone()
    } else {
        incoming.clone()
    };
    let by_id = base
        .rate_limits_by_limit_id
        .get_or_insert_with(BTreeMap::new);
    match by_id.get_mut(&id) {
        Some(known) => merge(known),
        None => {
            by_id.insert(id, seed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::Path;

    fn binding() -> CredentialBinding {
        CredentialBinding::new("codex:limits-fixture")
    }

    fn cx<'a>(
        binding: &'a CredentialBinding,
        limits: Option<&'a GetAccountRateLimitsResponse>,
    ) -> LimitCx<'a> {
        LimitCx {
            binding,
            provider: OPENAI,
            model: Some("gpt-6.3-astra"),
            rate_limits: limits,
            now: Utc.timestamp_opt(1_800_000_000, 0).single().unwrap(),
        }
    }

    fn turn_error(value: Value) -> TurnError {
        serde_json::from_value(value).expect("a turn error")
    }

    fn limits(value: Value) -> GetAccountRateLimitsResponse {
        serde_json::from_value(value).expect("rate limits")
    }

    /// A snapshot with the five-hour window at `used` percent.
    fn snapshot(used: f64, credits: Value) -> GetAccountRateLimitsResponse {
        limits(json!({
            "rateLimits": {
                "limitId": "codex", "limitName": null,
                "primary": {"usedPercent": used, "windowDurationMins": 300, "resetsAt": 1_800_003_600},
                "secondary": {"usedPercent": 40.0, "windowDurationMins": 10080, "resetsAt": 1_800_400_000},
                "credits": credits, "planType": "plus", "rateLimitReachedType": null
            },
            "rateLimitsByLimitId": null
        }))
    }

    fn recorded(case: &str) -> Vec<Value> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/recordings/codex/0.179.0")
            .join(case);
        std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["line"].clone())
            .collect()
    }

    fn reset(seconds: i64) -> Option<DateTime<Utc>> {
        Utc.timestamp_opt(seconds, 0).single()
    }

    #[test]
    fn the_classifier_table() {
        let b = binding();
        let cx = cx(&b, None);
        let account = |kind| {
            Some(LimitHit {
                kind,
                scope: LimitScope::Account,
                window_id: None,
                credential_binding: b.clone(),
                provider: OPENAI.to_owned(),
            })
        };
        let window = account(LimitKind::Window);
        let credits = account(LimitKind::Credits);
        let status = |status: Value| json!({"httpConnectionFailed": {"httpStatusCode": status}});
        let stream = |status: Value| {
            json!({"responseStreamDisconnected": {"httpStatusCode": status}})
        };
        use FailureClass as F;
        let cases: Vec<(Value, FailureClass, Option<LimitHit>, bool)> = vec![
            (json!("usageLimitExceeded"), F::UsageLimit, window, false),
            (json!("apiKeySpendLimitExceeded"), F::UsageLimit, credits.clone(), false),
            (json!("projectSpendLimitExceeded"), F::UsageLimit, credits.clone(), false),
            (json!("organizationSpendLimitExceeded"), F::UsageLimit, credits.clone(), false),
            (json!("gatewaySpendLimitExceeded"), F::UsageLimit, credits, false),
            (json!("rateLimitExceeded"), F::RateLimited, None, true),
            (json!("serverOverloaded"), F::Overloaded, None, true),
            (json!("contextWindowExceeded"), F::Context, None, false),
            (json!("unauthorized"), F::Auth, None, false),
            (json!("cyberPolicy"), F::Policy, None, false),
            (json!("badRequest"), F::Request, None, false),
            (status(json!(401)), F::Auth, None, false),
            (status(json!(429)), F::RateLimited, None, true),
            (stream(json!(503)), F::Overloaded, None, true),
            (stream(Value::Null), F::Transport, None, true),
            (json!("somethingNew"), F::Other, None, false),
        ];
        for (info, class, limit, retry) in cases {
            let error = turn_error(json!({
                "message": "boom", "codexErrorInfo": info, "additionalDetails": null
            }));
            let failure = classify_turn_error(&cx, &error);
            assert_eq!(failure.class, class, "{info}");
            assert_eq!(failure.limit, limit, "{info}");
            assert_eq!(failure.retryable, retry, "{info}");
            assert_eq!(failure.message, "boom");
        }
    }

    #[test]
    fn recorded_gateway_spend_limit_shows_the_gateways_message() {
        let frames = recorded("synthetic/gateway-spend-limit/wire.ndjson");
        let b = binding();
        let cx = cx(&b, None);
        let notification = frames
            .iter()
            .find(|frame| frame["method"] == "error")
            .map(|frame| serde_json::from_value::<ErrorNotification>(frame["params"].clone()))
            .expect("an error notification")
            .unwrap();
        let failure = classify_error_notification(&cx, &notification).expect("final");
        assert_eq!(failure.class, FailureClass::UsageLimit);
        assert_eq!(
            failure.message,
            "Spend limit reached for this API key. Ask your gateway administrator to raise the limit."
        );
        assert_eq!(failure.native_code.as_deref(), Some("gatewaySpendLimitExceeded"));
        let hit = failure.limit.unwrap();
        assert_eq!((hit.kind, hit.scope), (LimitKind::Credits, LimitScope::Account));

        let completed = frames
            .iter()
            .find(|frame| frame["method"] == "turn/completed")
            .expect("turn/completed");
        let error = turn_error(completed["params"]["turn"]["error"].clone());
        assert_eq!(classify_turn_error(&cx, &error).class, FailureClass::UsageLimit);
    }

    #[test]
    fn recorded_retries_are_nothing_and_the_final_404_is_a_request_error() {
        let b = binding();
        let cx = cx(&b, None);
        let errors: Vec<ErrorNotification> = recorded("failure/wire.ndjson")
            .iter()
            .filter(|frame| frame["method"] == "error")
            .map(|frame| serde_json::from_value(frame["params"].clone()).unwrap())
            .collect();
        assert!(errors.len() > 1);
        let (last, retries) = errors.split_last().unwrap();
        for retry in retries {
            assert!(retry.will_retry);
            assert_eq!(classify_error_notification(&cx, retry), None);
        }
        let failure = classify_error_notification(&cx, last).unwrap();
        assert_eq!(failure.class, FailureClass::Request);
        assert_eq!(failure.native_code.as_deref(), Some("httpConnectionFailed"));
    }

    #[test]
    fn recorded_gateway_401_is_a_sign_in_failure() {
        let b = binding();
        let cx = cx(&b, None);
        let error = turn_error(json!({
            "message": "unexpected status 401 Unauthorized: {\"code\":\"INVALID_API_KEY\",\"message\":\"Invalid API key\"}, url: https://gateway.invalid/responses",
            "codexErrorInfo": {"httpConnectionFailed": {"httpStatusCode": 401}},
            "additionalDetails": null, "misalignment": null
        }));
        assert_eq!(classify_turn_error(&cx, &error).class, FailureClass::Auth);
    }

    #[test]
    fn throttling_with_a_spent_bucket_is_a_usage_limit() {
        let b = binding();
        let error = turn_error(json!({
            "message": "Rate limit reached", "codexErrorInfo": "rateLimitExceeded",
            "additionalDetails": null
        }));
        let below = snapshot(80.0, Value::Null);
        let failure = classify_turn_error(&cx(&b, Some(&below)), &error);
        assert_eq!(failure.class, FailureClass::RateLimited);

        let full = snapshot(100.0, Value::Null);
        let failure = classify_turn_error(&cx(&b, Some(&full)), &error);
        assert_eq!(failure.class, FailureClass::UsageLimit);
        assert_eq!(failure.reset_at, reset(1_800_003_600));
        assert_eq!(failure.limit.unwrap().kind, LimitKind::Window);

        // Credits still carry it: throttling.
        let carried = snapshot(
            100.0,
            json!({"hasCredits": true, "unlimited": false, "balance": "12.5"}),
        );
        let failure = classify_turn_error(&cx(&b, Some(&carried)), &error);
        assert_eq!(failure.class, FailureClass::RateLimited);
    }

    /// The account's bucket with one window at `used` percent resetting at
    /// `resets_at`.
    fn window_at(used: f64, resets_at: Value, ordinary: Value) -> GetAccountRateLimitsResponse {
        limits(json!({
            "rateLimits": {
                "limitId": "codex", "limitName": null,
                "primary": {"usedPercent": used, "windowDurationMins": 300, "resetsAt": resets_at},
                "secondary": null, "credits": null, "planType": "plus",
                "rateLimitReachedType": null
            },
            "rateLimitsByLimitId": null,
            "ordinaryUsageAllowed": ordinary
        }))
    }

    #[test]
    fn a_full_window_without_a_reset_ahead_is_throttling() {
        let b = binding();
        let throttled = turn_error(json!({
            "message": "Rate limit reached", "codexErrorInfo": "rateLimitExceeded",
            "additionalDetails": null
        }));
        // 100% but no reset, or a reset already past (now is 1_800_000_000).
        for resets_at in [Value::Null, json!(1_799_999_000)] {
            let limits = window_at(100.0, resets_at.clone(), Value::Null);
            let failure = classify_turn_error(&cx(&b, Some(&limits)), &throttled);
            assert_eq!(failure.class, FailureClass::RateLimited, "{resets_at}");
            assert!(failure.retryable);
            assert_eq!(rate_limit_allowance(&limits, cx(&b, None).now).resets_at, None);
        }

        // `ordinaryUsageAllowed: false` is exhaustion all the same.
        let blocked = window_at(80.0, Value::Null, json!(false));
        let failure = classify_turn_error(&cx(&b, Some(&blocked)), &throttled);
        assert_eq!(failure.class, FailureClass::UsageLimit);
        assert_eq!(failure.reset_at, None);
        assert_eq!(failure.limit.unwrap().scope, LimitScope::Account);
    }

    #[test]
    fn the_failing_models_own_bucket_scopes_the_limit() {
        let b = binding();
        let limits = limits(json!({
            "rateLimits": {
                "limitId": "codex", "limitName": null,
                "primary": {"usedPercent": 30.0, "windowDurationMins": 300, "resetsAt": 1_800_003_600},
                "secondary": null, "credits": null, "planType": "pro", "rateLimitReachedType": null
            },
            "rateLimitsByLimitId": {
                "codex": {
                    "limitId": "codex", "limitName": null,
                    "primary": {"usedPercent": 30.0, "windowDurationMins": 300, "resetsAt": 1_800_003_600},
                    "secondary": null, "credits": null, "planType": "pro", "rateLimitReachedType": null
                },
                "codex_astra": {
                    "limitId": "codex_astra", "limitName": "GPT-6.3-Astra",
                    "primary": {"usedPercent": 100.0, "windowDurationMins": 300, "resetsAt": 1_800_007_200},
                    "secondary": null, "credits": null, "planType": "pro",
                    "rateLimitReachedType": "primary"
                }
            }
        }));
        let astra = LimitScope::Model {
            model_id: "gpt-6.3-astra".to_owned(),
        };
        let throttled = turn_error(json!({
            "message": "Rate limit reached", "codexErrorInfo": "rateLimitExceeded",
            "additionalDetails": null
        }));
        let failure = classify_turn_error(&cx(&b, Some(&limits)), &throttled);
        assert_eq!(failure.class, FailureClass::UsageLimit);
        assert_eq!(failure.reset_at, reset(1_800_007_200));
        assert_eq!(failure.limit.unwrap().scope, astra);

        let usage = turn_error(json!({
            "message": "You've hit your usage limit. Try again later.",
            "codexErrorInfo": "usageLimitExceeded", "additionalDetails": null
        }));
        let failure = classify_turn_error(&cx(&b, Some(&limits)), &usage);
        assert_eq!(failure.reset_at, reset(1_800_007_200));
        assert_eq!(failure.limit.unwrap().scope, astra);

        // Another model's turn: its bucket isn't spent, nor the account's.
        let mut other = cx(&b, Some(&limits));
        other.model = Some("gpt-6.3-mini");
        assert_eq!(
            classify_turn_error(&other, &throttled).class,
            FailureClass::RateLimited
        );
    }

    #[test]
    fn a_buckets_model_slug_outranks_its_id_and_name() {
        let b = binding();
        let spent = |id: &str, name: &str, slug: &str, resets_at: i64| {
            json!({
                "limitId": id, "limitName": name, "normalModelSlug": slug,
                "primary": {
                    "usedPercent": 100.0, "windowDurationMins": 300, "resetsAt": resets_at
                },
                "secondary": null, "credits": null, "planType": "pro",
                "rateLimitReachedType": "primary"
            })
        };
        let limits = limits(json!({
            "rateLimits": {
                "limitId": "codex", "limitName": null,
                "primary": {"usedPercent": 30.0, "windowDurationMins": 300, "resetsAt": 1_800_003_600},
                "secondary": null, "credits": null, "planType": "pro", "rateLimitReachedType": null
            },
            "rateLimitsByLimitId": {
                // Named like the model, but for another one.
                "codex_a": spent("codex_a", "GPT-6.3-Astra", "gpt-6.3-mini", 1_800_005_000),
                "codex_b": spent("codex_b", "Tier B", "gpt-6.3-astra", 1_800_007_200)
            }
        }));
        let throttled = turn_error(json!({
            "message": "Rate limit reached", "codexErrorInfo": "rateLimitExceeded",
            "additionalDetails": null
        }));
        let failure = classify_turn_error(&cx(&b, Some(&limits)), &throttled);
        assert_eq!(failure.class, FailureClass::UsageLimit);
        assert_eq!(failure.reset_at, reset(1_800_007_200));
    }

    #[test]
    fn a_usage_limit_takes_its_reset_and_model_from_codex() {
        let b = binding();
        let full = snapshot(100.0, Value::Null);
        let account = turn_error(json!({
            "message": "You\u{2019}ve hit your usage limit. Upgrade to Pro, or try again at 3:15 PM.",
            "codexErrorInfo": "usageLimitExceeded", "additionalDetails": null
        }));
        let failure = classify_turn_error(&cx(&b, Some(&full)), &account);
        assert_eq!(failure.reset_at, reset(1_800_003_600));
        assert_eq!(failure.limit.unwrap().scope, LimitScope::Account);

        let model = turn_error(json!({
            "message": "You\u{2019}ve hit your usage limit for gpt-6.3-mini. Switch to another model now, or try again at 3:15 PM.",
            "codexErrorInfo": "usageLimitExceeded", "additionalDetails": null
        }));
        let failure = classify_turn_error(&cx(&b, Some(&full)), &model);
        assert_eq!(
            failure.limit.unwrap().scope,
            LimitScope::Model {
                model_id: "gpt-6.3-mini".to_owned()
            }
        );
        assert_eq!(failure.reset_at, None);

        // Text alone (an older server without the code).
        let text = turn_error(json!({
            "message": "You've hit your usage limit for gpt-6.3-astra. Try again later.",
            "codexErrorInfo": null, "additionalDetails": null
        }));
        let failure = classify_turn_error(&cx(&b, None), &text);
        assert_eq!(failure.class, FailureClass::UsageLimit);
        assert!(matches!(
            failure.limit.unwrap().scope,
            LimitScope::Model { model_id } if model_id == "gpt-6.3-astra"
        ));
    }

    #[test]
    fn a_model_the_plan_does_not_include() {
        let b = binding();
        let error = turn_error(json!({
            "message": "The 'gpt-6.3-astra' model is not supported when using Codex with a ChatGPT account.",
            "codexErrorInfo": {"httpConnectionFailed": {"httpStatusCode": 400}},
            "additionalDetails": null
        }));
        let failure = classify_turn_error(&cx(&b, None), &error);
        assert_eq!(failure.class, FailureClass::UsageLimit);
        let hit = failure.limit.unwrap();
        assert_eq!(hit.kind, LimitKind::NotEntitled);
        assert_eq!(
            hit.scope,
            LimitScope::Model {
                model_id: "gpt-6.3-astra".to_owned()
            }
        );
    }

    #[test]
    fn rpc_errors() {
        let b = binding();
        let cx = cx(&b, None);
        let refused: RpcError = serde_json::from_value(json!({
            "code": -32600, "message": "usage limit reached",
            "data": {"codexErrorInfo": "usageLimitExceeded"}
        }))
        .unwrap();
        let failure = classify_rpc_error(&cx, &refused);
        assert_eq!(failure.class, FailureClass::UsageLimit);
        assert_eq!(failure.native_code.as_deref(), Some("usageLimitExceeded"));

        let provider: RpcError = serde_json::from_value(json!({
            "code": -32600,
            "data": {"type": "modelProviderNotConfigured", "modelProvider": "codeg"},
            "message": "This chat uses model provider \u{201c}codeg\u{201d}, which is no longer configured."
        }))
        .unwrap();
        let failure = classify_rpc_error(&cx, &provider);
        assert_eq!(failure.class, FailureClass::Request);
        assert_eq!(
            failure.native_code.as_deref(),
            Some("modelProviderNotConfigured")
        );

        let closing = RpcError::new(-32600, "thread t1 is closing; retry after it closes");
        let failure = classify_rpc_error(&cx, &closing);
        assert_eq!(failure.class, FailureClass::Transport);
        assert!(failure.retryable);

        let other = RpcError::new(RpcError::INTERNAL_ERROR, "boom");
        assert_eq!(classify_rpc_error(&cx, &other).class, FailureClass::Other);
    }

    #[test]
    fn encrypted_reasoning_for_another_provider_is_history_incompatible() {
        let b = binding();
        let error = turn_error(json!({
            "message": "unexpected status 400 Bad Request: invalid_encrypted_content",
            "codexErrorInfo": {"httpConnectionFailed": {"httpStatusCode": 400}},
            "additionalDetails": null
        }));
        let failure = classify_turn_error(&cx(&b, None), &error);
        assert_eq!(failure.class, FailureClass::Request);
        assert!(failure.history_incompatible);

        // In OpenAI's own words, as a relay passes them on.
        let error = turn_error(json!({
            "message": "The encrypted content for item rs_1 could not be verified.",
            "codexErrorInfo": "badRequest",
            "additionalDetails": null
        }));
        assert!(classify_turn_error(&cx(&b, None), &error).history_incompatible);
    }

    /// A login's thread at another address, which Codex has compact it all the same.
    #[test]
    fn a_provider_that_cannot_compact_is_history_incompatible() {
        let b = binding();
        let login = cx(&b, None);
        let provider = LimitCx {
            provider: "codeg-0a1b2c3d4e",
            ..cx(&b, None)
        };
        let failed = |why: &str| {
            turn_error(json!({
                "message": format!("Error running remote compact task: {why}"),
                "codexErrorInfo": "other",
                "additionalDetails": null
            }))
        };
        for (why, never) in [
            // As Codex 0.180.0 says it.
            (
                "Fatal error: remote compaction v2 expected exactly one compaction output \
                 item, got 0 from 1 output items",
                true,
            ),
            ("unexpected status 404 Not Found: no such route", true),
            ("stream disconnected before completion", false),
            ("unexpected status 503 Service Unavailable", false),
        ] {
            let error = failed(why);
            let at_provider = classify_turn_error(&provider, &error);
            assert_eq!(at_provider.history_incompatible, never, "{why}");
            assert!(!classify_turn_error(&login, &error).history_incompatible, "{why}");
        }
    }

    #[test]
    fn rate_limit_evidence() {
        // The evidence store reads the real clock: the reset is an hour on.
        let now = Utc::now();
        let resets_at = now.timestamp() + 3600;
        let blocked = limits(json!({
            "rateLimits": {
                "limitId": null, "limitName": null,
                "primary": {"usedPercent": 100.0, "windowDurationMins": 300, "resetsAt": resets_at},
                "secondary": null,
                "credits": {"hasCredits": false, "unlimited": false, "balance": "0"},
                "planType": "plus", "rateLimitReachedType": "primary"
            },
            "rateLimitsByLimitId": null,
            "ordinaryUsageAllowed": false
        }));
        assert_eq!(
            rate_limit_allowance(&blocked, now),
            Allowance {
                plan_allowed: Some(false),
                extra_credits_usable: Some(false),
                resets_at: reset(resets_at),
            }
        );

        // `true` proves no room.
        let mut allowed = blocked.clone();
        allowed.ordinary_usage_allowed = Some(true);
        assert_eq!(rate_limit_allowance(&allowed, now).plan_allowed, None);

        // Recorded for the credential: it is exhausted at account scope.
        let binding = CredentialBinding::new("codex:limits-allowance-fixture");
        let recorded = record_rate_limits(&binding, OPENAI, &blocked, now);
        assert_eq!(recorded.plan_allowed, Some(false));
        assert!(usage_limits::is_exhausted(&binding, OPENAI, None).is_exhausted());
    }

    #[test]
    fn rate_limit_updates_fold_into_the_snapshot() {
        let mut base = snapshot(40.0, json!({"hasCredits": true, "unlimited": false, "balance": "3"}));
        let update: AccountRateLimitsUpdatedNotification = serde_json::from_value(json!({
            "rateLimits": {
                "limitId": "codex", "limitName": null,
                "primary": {"usedPercent": 100.0, "windowDurationMins": 300, "resetsAt": 1_800_003_600},
                "secondary": null, "credits": null, "planType": null, "rateLimitReachedType": "primary"
            }
        }))
        .unwrap();
        merge_rate_limits(&mut base, &update);
        let main = main_snapshot(&base).unwrap();
        assert_eq!(main.primary.as_ref().unwrap().used_percent, 100.0);
        // Left out: kept.
        assert_eq!(main.secondary.as_ref().unwrap().used_percent, 40.0);
        assert!(main.credits.is_some());
        assert_eq!(base.rate_limits.primary.as_ref().unwrap().used_percent, 100.0);
    }

    /// `shadow-x8-deleted`: Codex resumes a thread it has no rollout for.
    #[test]
    fn a_recorded_missing_rollout_is_the_hosts_missing_session() {
        let refused = |message: &str| {
            let error = RpcError::new(RpcError::INVALID_REQUEST, message);
            request_failure(&RequestError::Rpc {
                method: "thread/resume",
                error: Box::new(error),
            })
        };
        let recorded: Vec<Failure> = recorded("shadow-x8-deleted/wire.ndjson")
            .iter()
            .filter_map(|frame| frame["error"]["message"].as_str())
            .map(refused)
            .collect();
        let missing = &recorded[0];
        assert_eq!(missing.class, FailureClass::Request);
        assert_eq!(missing.native_code.as_deref(), Some(SessionTarget::NOT_FOUND));
        assert!(missing.message.contains("no rollout found"), "{missing:?}");
        // A stale path is a refusal of another kind: the thread exists.
        let stale = &recorded[1];
        assert!(stale.message.contains("stale path"), "{stale:?}");
        assert_eq!(stale.native_code.as_deref(), Some("-32600"));
    }

    #[test]
    fn provider_comes_from_the_launch() {
        let mut launch = ResolvedLaunch {
            instance: codeg_protocol::agent::AgentInstanceId::default_for(AgentType::Codex),
            program: std::path::PathBuf::from("/fixture/bin/codex"),
            args: Vec::new(),
            env_set: BTreeMap::new(),
            env_remove: Vec::new(),
            home: BTreeMap::new(),
            credential_binding: binding(),
            provider_binding: None,
        };
        assert_eq!(provider_of(&launch), OPENAI);
        launch.provider_binding = Some(codeg_protocol::agent::ProviderBinding {
            provider: "gateway".to_owned(),
            base_url: None,
        });
        assert_eq!(provider_of(&launch), "gateway");
    }
}
