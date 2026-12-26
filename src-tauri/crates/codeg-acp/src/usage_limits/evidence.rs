//! Limit evidence per credential (DESIGN §5C, §16.2, §16.3, §16.5, §16.8):
//! what `sources` and readiness decide on when they ask "can this
//! credential serve this model right now?".
//!
//! Evidence is keyed by `(credential_binding, provider)`, never by agent kind:
//! two accounts that fail at the same moment never share a confirmation, and
//! one Pi credential file can hold several subscriptions. It is of three
//! kinds, all folded by one predicate ([`exhaustion`]):
//!
//! - **Hits**: usage limits turns ran into ([`LimitHit`]). A hit stays latched
//!   until its reset (5 h when none is known), a successful turn on the same
//!   binding and scope, or a later reading of its window showing room.
//! - **Readings**: the usage report's windows. A window in scope at 100 % with
//!   a reset still ahead exhausts the credential unless extra credits carry it.
//!   A spend window (`monthly_spend`) at 100 % only means the extra credits are
//!   spent; it never exhausts the plan (§16.8). A pay-as-you-go service has no
//!   windows: its balance at 0 exhausts it.
//! - **Allowance**: what the provider says outright (Codex
//!   `ordinaryUsageAllowed`, Claude's overage status), which beats a raw
//!   percentage read before it.
//!
//! Nothing here is shown to a client and nothing is stored: a restart starts
//! with no latch, as the usage service starts with no figures.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use codeg_protocol::agent::{CredentialBinding, LimitHit, LimitKind, LimitScope};
use serde_json::Value;

use crate::driver::AccountIdentity;

use super::model::{UsageFigures, UsageSource, UsageWindow, WindowKind};

/// A hit without a reset time stays latched this long (orca's cooldown).
pub const DEFAULT_LATCH_HOURS: i64 = 5;
/// How long a confirmation read may take (§5C).
pub const CONFIRM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// Hits kept per `(binding, provider)`.
const HITS_KEPT: usize = 16;
/// Models whose last successful turn is kept per `(binding, provider)`.
const MODELS_KEPT: usize = 16;
/// The spend window: extra usage against its monthly cap.
const SPEND_WINDOW: &str = "monthly_spend";
/// Balances that carry requests past the plan windows: Claude's extra usage,
/// Codex credits.
const CREDIT_BALANCES: [&str; 2] = ["extra_usage", "credits"];
/// The provider Claude's hits are for.
pub const ANTHROPIC: &str = "anthropic";

/// Whether a credential can serve a model right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exhaustion {
    /// Unusable. `until`: the latest provider reset among what exhausts it,
    /// when one is known (a latch without one lapses on its own after
    /// [`DEFAULT_LATCH_HOURS`]).
    Exhausted { until: Option<DateTime<Utc>> },
    /// Figures in scope show room, or a later success or allowance outranks
    /// the readings that did not.
    Available,
    /// Nothing in scope is known: unresolved. A confirmation does not count it
    /// as a usage limit.
    Unknown,
}

impl Exhaustion {
    pub fn is_exhausted(self) -> bool {
        matches!(self, Self::Exhausted { .. })
    }
}

/// What a provider says outright about a credential.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Allowance {
    /// Whether ordinary (plan) usage is served now. `Some(false)` (Codex
    /// ≥0.177 `ordinaryUsageAllowed: false`) exhausts the credential at
    /// account scope like a full window. `Some(true)` only from a signal that
    /// requests are served (Claude `rate_limit_event{status: "allowed"}`): it
    /// outranks account-wide readings taken before it. Codex
    /// `ordinaryUsageAllowed: true` proves no room and is recorded as `None`.
    pub plan_allowed: Option<bool>,
    /// Whether extra credits (overage, a credit balance) carry requests past
    /// the plan windows (Claude `overageStatus`, `out_of_credits`). `None`:
    /// the report's balances decide.
    pub extra_credits_usable: Option<bool>,
    /// When a plan block ends, when the provider says.
    pub resets_at: Option<DateTime<Utc>>,
}

/// A hit as latched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Latched {
    pub hit: LimitHit,
    /// The provider's reset for it, when known.
    pub resets_at: Option<DateTime<Utc>>,
    /// When it was last reported.
    pub at: DateTime<Utc>,
}

impl Latched {
    /// When the latch lapses on its own.
    pub fn until(&self) -> DateTime<Utc> {
        self.resets_at
            .unwrap_or(self.at + Duration::hours(DEFAULT_LATCH_HOURS))
    }
}

/// The evidence kept for one `(binding, provider)`.
#[derive(Debug, Clone, Default)]
pub struct Evidence {
    hits: Vec<Latched>,
    allowance: Option<(Allowance, DateTime<Utc>)>,
    /// The last successful turn, whatever its model.
    succeeded_at: Option<DateTime<Utc>>,
    /// The last successful turn on each model.
    model_successes: HashMap<String, DateTime<Utc>>,
}

impl Evidence {
    pub fn hits(&self) -> &[Latched] {
        &self.hits
    }

    /// The latest success that proves room for something scoped to `scope`
    /// (model names; empty: the whole account).
    fn success_covering(&self, scope: &[String]) -> Option<DateTime<Utc>> {
        if scope.is_empty() {
            return self.succeeded_at;
        }
        self.model_successes
            .iter()
            .filter(|(model, _)| scope.iter().any(|name| model_matches(name, model)))
            .map(|(_, at)| *at)
            .max()
    }

    /// When the provider last said plan requests are served.
    fn allowed_at(&self) -> Option<DateTime<Utc>> {
        self.allowance
            .filter(|(allowance, _)| allowance.plan_allowed == Some(true))
            .map(|(_, at)| at)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EvidenceKey {
    binding: CredentialBinding,
    provider: String,
}

impl EvidenceKey {
    pub fn new(binding: &CredentialBinding, provider: &str) -> Self {
        Self {
            binding: binding.clone(),
            provider: provider.to_string(),
        }
    }
}

/// Every credential's evidence, and the account each binding is signed into
/// when `AuthProbe` could tell.
#[derive(Debug, Default)]
pub struct EvidenceBook {
    by_key: HashMap<EvidenceKey, Evidence>,
    accounts: HashMap<CredentialBinding, AccountIdentity>,
    /// The last account `AuthProbe` could tell for each binding, kept across
    /// probes that could not, so a login changing hands is noticed.
    last_known: HashMap<CredentialBinding, AccountIdentity>,
}

impl EvidenceBook {
    pub fn get(&self, binding: &CredentialBinding, provider: &str) -> Option<&Evidence> {
        self.by_key.get(&EvidenceKey::new(binding, provider))
    }

    /// Latch `hit`. The same limit reported again (another conversation on
    /// the same credential, a retry) stays one latch: the newer report, its
    /// reset unless it has none.
    pub fn record_hit(
        &mut self,
        binding: &CredentialBinding,
        provider: &str,
        hit: LimitHit,
        reset_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) {
        let evidence = self
            .by_key
            .entry(EvidenceKey::new(binding, provider))
            .or_default();
        evidence.hits.retain(|known| known.until() > now);
        let same = evidence.hits.iter_mut().find(|known| {
            known.hit.kind == hit.kind
                && known.hit.scope == hit.scope
                && known.hit.window_id == hit.window_id
        });
        match same {
            Some(known) => {
                known.hit = hit;
                known.at = known.at.max(now);
                if reset_at.is_some() {
                    known.resets_at = reset_at;
                }
            }
            None => {
                evidence.hits.push(Latched {
                    hit,
                    resets_at: reset_at,
                    at: now,
                });
                let over = evidence.hits.len().saturating_sub(HITS_KEPT);
                evidence.hits.drain(..over);
            }
        }
    }

    /// The provider's latest word on the credential; it replaces the last.
    pub fn record_allowance(
        &mut self,
        binding: &CredentialBinding,
        provider: &str,
        allowance: Allowance,
        now: DateTime<Utc>,
    ) {
        self.by_key
            .entry(EvidenceKey::new(binding, provider))
            .or_default()
            .allowance = Some((allowance, now));
    }

    /// A turn on `model` (unknown: `None`) succeeded: every account-wide hit
    /// and every hit scoped to that model is over, and readings taken before
    /// now no longer exhaust what the success covers.
    pub fn clear_on_success(
        &mut self,
        binding: &CredentialBinding,
        provider: &str,
        model: Option<&str>,
        now: DateTime<Utc>,
    ) {
        let evidence = self
            .by_key
            .entry(EvidenceKey::new(binding, provider))
            .or_default();
        evidence.succeeded_at = Some(now);
        evidence
            .hits
            .retain(|latched| !scope_covers(&latched.hit.scope, model));
        if let Some(model) = model {
            evidence.model_successes.insert(model.to_string(), now);
            if evidence.model_successes.len() > MODELS_KEPT {
                let oldest = evidence
                    .model_successes
                    .iter()
                    .min_by_key(|(_, at)| **at)
                    .map(|(model, _)| model.clone());
                if let Some(oldest) = oldest {
                    evidence.model_successes.remove(&oldest);
                }
            }
        }
    }

    /// The account `binding` is signed into, as `AuthProbe` last told;
    /// `None` forgets it. Another account than the last one it could tell
    /// means another login at the location: nothing known of the old one
    /// holds for it, so the binding's hits, allowance and successes go
    /// (returns `true`). A first sighting keeps them.
    pub fn note_account(
        &mut self,
        binding: &CredentialBinding,
        account: Option<AccountIdentity>,
    ) -> bool {
        let Some(account) = account else {
            self.accounts.remove(binding);
            return false;
        };
        let changed_hands = self
            .last_known
            .get(binding)
            .is_some_and(|known| *known != account);
        if changed_hands {
            self.by_key.retain(|key, _| key.binding != *binding);
        }
        self.last_known.insert(binding.clone(), account.clone());
        self.accounts.insert(binding.clone(), account);
        changed_hands
    }

    pub fn account(&self, binding: &CredentialBinding) -> Option<&AccountIdentity> {
        self.accounts.get(binding)
    }

    /// The last account that could be told, also after a probe that couldn't:
    /// only another login takes it away ([`Self::forget`]).
    pub fn last_account(&self, binding: &CredentialBinding) -> Option<&AccountIdentity> {
        self.last_known.get(binding)
    }

    /// Another login at the location `binding` names: nothing known of the
    /// old one holds for it.
    pub fn forget(&mut self, binding: &str) {
        self.by_key.retain(|key, _| key.binding.as_str() != binding);
        self.accounts.retain(|known, _| known.as_str() != binding);
        self.last_known.retain(|known, _| known.as_str() != binding);
    }
}

/// The usage report of a binding, as the predicate reads it.
#[derive(Debug, Clone, Copy)]
pub struct Observation<'a> {
    pub source: UsageSource,
    pub figures: &'a UsageFigures,
    /// When the read whose figures these are started; `None` when only
    /// sessions have reported.
    pub read_at: Option<DateTime<Utc>>,
    /// When a session last reported each window, by window id.
    pub reported: &'a HashMap<String, DateTime<Utc>>,
}

impl Observation<'_> {
    /// When `window_id`'s figure was last taken.
    fn seen_at(&self, window_id: &str) -> Option<DateTime<Utc>> {
        self.reported.get(window_id).copied().max(self.read_at)
    }
}

#[derive(Default)]
struct Verdict {
    exhausted: bool,
    until: Option<DateTime<Utc>>,
    /// Something in scope was known.
    conclusive: bool,
}

impl Verdict {
    fn exhaust(&mut self, reset: Option<DateTime<Utc>>) {
        self.exhausted = true;
        self.until = self.until.max(reset);
    }

    fn finish(self) -> Exhaustion {
        if self.exhausted {
            Exhaustion::Exhausted { until: self.until }
        } else if self.conclusive {
            Exhaustion::Available
        } else {
            Exhaustion::Unknown
        }
    }
}

/// The exhaustion predicate (§5C, §16.8) that confirmation, candidate
/// filtering and the pre-flight check share: is `(binding, provider)`
/// unusable for `model` (`None`: for the account as a whole) at `now`?
///
/// Exhausted when an unexpired hit covers the scope, or a window in scope is
/// at 100 % with a reset still ahead (or the provider says plan usage is not
/// served) **and** no extra credits carry it. A spend window at 100 % only
/// spends the extra credits. A service paid as you go is exhausted when its
/// balance is, until it is topped up.
pub fn exhaustion(
    evidence: Option<&Evidence>,
    observed: Option<&Observation<'_>>,
    provider: &str,
    model: Option<&str>,
    now: DateTime<Utc>,
) -> Exhaustion {
    let mut verdict = Verdict::default();
    if let Some(evidence) = evidence {
        for latched in &evidence.hits {
            if !scope_covers(&latched.hit.scope, model)
                || latched.until() <= now
                || recovered(latched, observed, provider)
            {
                continue;
            }
            verdict.exhaust(latched.resets_at.filter(|reset| *reset > now));
        }
    }
    let credits = extra_credits_usable(evidence, observed, provider, now);
    if let Some(observed) = observed {
        for window in &observed.figures.windows {
            if !meters_plan(observed, provider, window, model) {
                continue;
            }
            if neutralized(evidence, observed, window) || !is_full(window.used_percent) {
                verdict.conclusive = true;
                continue;
            }
            match window.resets_at {
                Some(reset) if reset > now => {
                    if credits {
                        verdict.conclusive = true;
                    } else {
                        verdict.exhaust(Some(reset));
                    }
                }
                // A period that is over says nothing against the new one.
                Some(_) => verdict.conclusive = true,
                // Full with no reset: neither spent nor free.
                None => {}
            }
        }
        if balance_spent(observed) {
            let paid_since = evidence
                .and_then(|evidence| evidence.succeeded_at)
                .is_some_and(|success| observed.read_at.is_none_or(|read| success > read));
            if paid_since {
                verdict.conclusive = true;
            } else {
                verdict.exhaust(None);
            }
        }
    }
    if let Some((allowance, at)) = evidence.and_then(|evidence| evidence.allowance) {
        match allowance.plan_allowed {
            Some(false) => {
                let lapses = allowance
                    .resets_at
                    .unwrap_or(at + Duration::hours(DEFAULT_LATCH_HOURS));
                let succeeded_since = evidence
                    .and_then(|evidence| evidence.succeeded_at)
                    .is_some_and(|success| success > at);
                if lapses > now && !succeeded_since {
                    if credits {
                        verdict.conclusive = true;
                    } else {
                        verdict.exhaust(allowance.resets_at.filter(|reset| *reset > now));
                    }
                }
            }
            Some(true) => verdict.conclusive = true,
            None => {}
        }
    }
    verdict.finish()
}

/// The room left for `model`, in percent, when the figures say: 100 minus
/// the fullest window in scope (a period that is over counts as empty); 0
/// when exhausted; `None` when nothing in scope is known.
pub fn headroom(
    evidence: Option<&Evidence>,
    observed: Option<&Observation<'_>>,
    provider: &str,
    model: Option<&str>,
    now: DateTime<Utc>,
) -> Option<f64> {
    if exhaustion(evidence, observed, provider, model, now).is_exhausted() {
        return Some(0.0);
    }
    let (_, used) = fullest(evidence, observed?, provider, model, now)?;
    Some((100.0 - used).clamp(0.0, 100.0))
}

/// The fullest window that meters `model`, with what is used of it, in
/// percent: a period that is over counts as empty. Of two as full, the one
/// that resets last.
fn fullest<'a>(
    evidence: Option<&Evidence>,
    observed: &Observation<'a>,
    provider: &str,
    model: Option<&str>,
    now: DateTime<Utc>,
) -> Option<(&'a UsageWindow, f64)> {
    let figures = observed.figures;
    figures
        .windows
        .iter()
        .filter(|window| {
            meters_plan(observed, provider, window, model)
                && !neutralized(evidence, observed, window)
        })
        .map(|window| {
            let over = window.resets_at.is_some_and(|reset| reset <= now);
            (window, if over { 0.0 } else { window.used_percent })
        })
        .max_by(|(a, a_used), (b, b_used)| {
            a_used
                .total_cmp(b_used)
                .then_with(|| a.resets_at.cmp(&b.resets_at))
        })
}

/// When the window [`headroom`] goes by starts over; `None` when that is not
/// known or not ahead.
pub fn tightest_reset(
    evidence: Option<&Evidence>,
    observed: Option<&Observation<'_>>,
    provider: &str,
    model: Option<&str>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let (window, _) = fullest(evidence, observed?, provider, model, now)?;
    window.resets_at.filter(|reset| *reset > now)
}

/// When the longest window that meters `model` starts over; `None` when that
/// is not known or not ahead.
pub fn longest_reset(
    observed: Option<&Observation<'_>>,
    provider: &str,
    model: Option<&str>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let observed = observed?;
    observed
        .figures
        .windows
        .iter()
        .filter(|window| meters_plan(observed, provider, window, model))
        .max_by_key(|window| (length_mins(window), window.resets_at))?
        .resets_at
        .filter(|reset| *reset > now)
}

/// How long `window` runs, by its kind when its figures don't say.
fn length_mins(window: &UsageWindow) -> u32 {
    const DAY: u32 = 24 * 60;
    window.duration_mins.unwrap_or(match window.kind {
        WindowKind::Monthly => 30 * DAY,
        WindowKind::Weekly => 7 * DAY,
        WindowKind::Session => 5 * 60,
        WindowKind::Other => 0,
    })
}

/// Whether a service paid as you go has nothing left. A plan's extra credits
/// at 0 say nothing about the plan.
fn balance_spent(observed: &Observation<'_>) -> bool {
    let UsageFigures {
        windows, balances, ..
    } = observed.figures;
    observed.source.is_provider()
        && windows.is_empty()
        && !balances.is_empty()
        && balances
            .iter()
            .all(|balance| balance.remaining.is_some_and(|left| left <= 0.0))
}

/// Whether `model` is one `scope` covers: the scope's words appear in order
/// in the model id (`opus` and `claude_opus` cover `claude-opus-4-5`), or the
/// model is a bare family word of the scope (`opus` under `claude_opus`).
pub fn model_matches(scope: &str, model: &str) -> bool {
    let scope = words(scope);
    let model = words(model);
    if scope.is_empty() || model.is_empty() {
        return false;
    }
    if model.windows(scope.len()).any(|run| run == scope.as_slice()) {
        return true;
    }
    model.len() == 1
        && model[0].chars().any(|c| c.is_ascii_alphabetic())
        && scope.contains(&model[0])
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

/// Whether a limit of `scope` applies to `model` (`None`: account-wide only).
fn scope_covers(scope: &LimitScope, model: Option<&str>) -> bool {
    match scope {
        LimitScope::Account => true,
        LimitScope::Model { model_id } => model.is_some_and(|model| model_matches(model_id, model)),
    }
}

fn window_covers(window: &UsageWindow, model: Option<&str>) -> bool {
    window.model_scope.is_empty()
        || model.is_some_and(|model| {
            window
                .model_scope
                .iter()
                .any(|scope| model_matches(scope, model))
        })
}

/// Kettu's rule: a reading that rounds to 100 is full.
fn is_full(used_percent: f64) -> bool {
    used_percent.round() >= 100.0
}

/// `id` as its provider's figures name it, or `None` when it belongs to
/// another provider of a shared card (Pi keeps its Claude and Codex logins on
/// one card, ids prefixed `claude:` / `codex:`).
fn own_id<'a>(source: UsageSource, provider: &str, id: &'a str) -> Option<&'a str> {
    if source != UsageSource::Pi {
        return Some(id);
    }
    let prefix = match provider {
        "anthropic" => "claude:",
        "openai-codex" => "codex:",
        _ => return None,
    };
    id.strip_prefix(prefix)
}

/// Whether `window` is one of `provider`'s that meters plan usage for
/// `model`: not the spend window (extra credits) and not a surface's (it
/// meters an entry point, never the model the user is on).
fn meters_plan(
    observed: &Observation<'_>,
    provider: &str,
    window: &UsageWindow,
    model: Option<&str>,
) -> bool {
    own_id(observed.source, provider, &window.id)
        .is_some_and(|own| own != SPEND_WINDOW && !own.starts_with("weekly_surface:"))
        && window_covers(window, model)
}

/// A reading outranked by a success (or an "allowed") that came after it.
fn neutralized(
    evidence: Option<&Evidence>,
    observed: &Observation<'_>,
    window: &UsageWindow,
) -> bool {
    let Some(evidence) = evidence else {
        return false;
    };
    let seen = observed.seen_at(&window.id);
    let later = |at: Option<DateTime<Utc>>| at.is_some_and(|at| seen.is_none_or(|seen| at > seen));
    later(evidence.success_covering(&window.model_scope))
        || (window.model_scope.is_empty() && later(evidence.allowed_at()))
}

/// A later reading of the hit's own window shows room.
fn recovered(latched: &Latched, observed: Option<&Observation<'_>>, provider: &str) -> bool {
    let (Some(observed), Some(window_id)) = (observed, latched.hit.window_id.as_deref()) else {
        return false;
    };
    observed.figures.windows.iter().any(|window| {
        let named = window.id == window_id
            || own_id(observed.source, provider, &window.id) == Some(window_id);
        named
            && !is_full(window.used_percent)
            && observed
                .seen_at(&window.id)
                .is_some_and(|seen| seen > latched.at)
    })
}

/// Whether extra credits carry requests past full plan windows: the
/// provider's own word when it is newer than the figures, else the figures
/// (a spend cap reached spends them; a credit balance left carries).
fn extra_credits_usable(
    evidence: Option<&Evidence>,
    observed: Option<&Observation<'_>>,
    provider: &str,
    now: DateTime<Utc>,
) -> bool {
    let said = evidence
        .and_then(|evidence| evidence.allowance)
        .and_then(|(allowance, at)| allowance.extra_credits_usable.map(|usable| (usable, at)));
    let read_at = observed.and_then(|observed| observed.read_at);
    if let Some((usable, at)) = said {
        if read_at.is_none_or(|read| at >= read) {
            return usable;
        }
    }
    observed
        .and_then(|observed| credits_in_figures(observed, provider, now))
        .or(said.map(|(usable, _)| usable))
        .unwrap_or(false)
}

fn credits_in_figures(
    observed: &Observation<'_>,
    provider: &str,
    now: DateTime<Utc>,
) -> Option<bool> {
    let own = |id: &str| own_id(observed.source, provider, id).map(str::to_string);
    let capped = observed.figures.windows.iter().any(|window| {
        own(&window.id).as_deref() == Some(SPEND_WINDOW)
            && is_full(window.used_percent)
            && window.resets_at.is_none_or(|reset| reset > now)
    });
    if capped {
        return Some(false);
    }
    let mut balances = observed
        .figures
        .balances
        .iter()
        .filter(|balance| {
            own(&balance.id).is_some_and(|id| CREDIT_BALANCES.contains(&id.as_str()))
        })
        .peekable();
    balances.peek()?;
    Some(balances.any(|balance| balance.remaining.is_some_and(|left| left > 0.0)))
}

/// The window id a rejection on the usage page takes for `hit`: its own, else
/// one naming its kind.
pub fn page_window_id(hit: &LimitHit) -> String {
    if let Some(window_id) = &hit.window_id {
        return window_id.clone();
    }
    let kind = match hit.kind {
        LimitKind::Window => "window",
        LimitKind::Credits => "credits",
        LimitKind::NotEntitled => "not_entitled",
    };
    kind.to_string()
}

// ─── Native reset times and scopes ──────────────────────────────────────

/// A turn Claude parked on a usage limit (≥2.1.348): `system/api_retry`
/// carrying `usage_limit{rate_limit_type?, resets_at}`, waiting up to 6 h for
/// the reset with no `result` (§16.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParkedLimit {
    pub resets_at: Option<DateTime<Utc>>,
    /// `five_hour`, `seven_day`, `seven_day_opus`, …, when given.
    pub rate_limit_type: Option<String>,
}

/// The usage limit a Claude `system/api_retry` frame is parked on, if any.
/// Any other retry is progress, never evidence.
pub fn parked_usage_limit(frame: &Value) -> Option<ParkedLimit> {
    if frame
        .get("subtype")
        .and_then(Value::as_str)
        .is_some_and(|subtype| subtype != "api_retry")
    {
        return None;
    }
    let limit = frame.get("usage_limit").filter(|value| value.is_object())?;
    Some(ParkedLimit {
        resets_at: super::sources::time(limit.get("resets_at")),
        rate_limit_type: limit
            .get("rate_limit_type")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|kind| !kind.is_empty())
            .map(str::to_string),
    })
}

/// The reset an ACP `-32003` (quota exceeded) error carries in its
/// `data.resetsAt` (§16.5).
pub fn acp_quota_reset(data: Option<&Value>) -> Option<DateTime<Utc>> {
    super::sources::time(data?.get("resetsAt"))
}

/// The hit a Claude `rate_limit_type` names (from a rejected
/// `rate_limit_event` or a parked retry), for a turn on `model`, with the
/// usage page's window ids. `seven_day_opus` / `seven_day_sonnet` cover one
/// model family; `seven_day_overage_included` (Fable's weekly limit) covers
/// the model the turn ran on (§16.2); `overage` is the extra credits; anything
/// else, or nothing, the account.
pub fn claude_limit_hit(
    binding: &CredentialBinding,
    rate_limit_type: Option<&str>,
    model: &str,
) -> LimitHit {
    let family = |name: &str| LimitScope::Model {
        model_id: name.to_string(),
    };
    let (kind, scope, window_id) = match rate_limit_type {
        Some("five_hour") => (LimitKind::Window, LimitScope::Account, Some("five_hour")),
        Some("seven_day") => (LimitKind::Window, LimitScope::Account, Some("weekly")),
        Some("seven_day_opus") => (LimitKind::Window, family("opus"), Some("weekly_model:opus")),
        Some("seven_day_sonnet") => (
            LimitKind::Window,
            family("sonnet"),
            Some("weekly_model:sonnet"),
        ),
        Some("seven_day_overage_included") => (
            LimitKind::Window,
            family(model),
            Some("weekly_overage_included"),
        ),
        Some("overage") => (LimitKind::Credits, LimitScope::Account, None),
        _ => (LimitKind::Window, LimitScope::Account, None),
    };
    LimitHit {
        kind,
        scope,
        window_id: window_id.map(str::to_string),
        credential_binding: binding.clone(),
        provider: ANTHROPIC.to_string(),
    }
}

/// Codex's four spend-limit codes (§16.3): API key, project, organization and
/// gateway (≥0.178).
const CODEX_SPEND_LIMIT_CODES: [&str; 4] = [
    "apiKeySpendLimitExceeded",
    "projectSpendLimitExceeded",
    "organizationSpendLimitExceeded",
    "gatewaySpendLimitExceeded",
];

/// The hit a Codex `codexErrorInfo` (a bare code, or `{code: {…}}`) names on
/// a failed turn or a refused `turn/start`: `usageLimitExceeded` the plan's
/// limit, a spend-limit code the credits — both account-wide. Anything else is
/// no usage limit: `rateLimitExceeded` is confirmed by a read first, and
/// `httpConnectionFailed{401}` is `Auth` (§16.9).
pub fn codex_limit_hit(
    binding: &CredentialBinding,
    provider: &str,
    error_info: &Value,
) -> Option<LimitHit> {
    let code = match error_info {
        Value::String(code) => code.as_str(),
        Value::Object(map) if map.len() == 1 => map.keys().next()?.as_str(),
        _ => return None,
    };
    let kind = if code == "usageLimitExceeded" {
        LimitKind::Window
    } else if CODEX_SPEND_LIMIT_CODES.contains(&code) {
        LimitKind::Credits
    } else {
        return None;
    };
    Some(LimitHit {
        kind,
        scope: LimitScope::Account,
        window_id: None,
        credential_binding: binding.clone(),
        provider: provider.to_string(),
    })
}

// ─── Confirmation de-duplication ────────────────────────────────────────

/// One confirmation read per key at a time (§5C): a caller arriving while one
/// runs waits for it instead of starting its own. Keyed by
/// `(binding, provider)`, so two accounts never share one.
#[derive(Default)]
pub struct Confirmations {
    running: Mutex<HashMap<EvidenceKey, Arc<tokio::sync::OnceCell<()>>>>,
}

impl Confirmations {
    /// Run `read` for `key`, or wait for the one already running.
    pub async fn run<F, Fut>(&self, key: EvidenceKey, read: F)
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = ()>,
    {
        let cell = {
            let mut running = self
                .running
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            running.entry(key.clone()).or_default().clone()
        };
        cell.get_or_init(read).await;
        let mut running = self
            .running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if running
            .get(&key)
            .is_some_and(|known| Arc::ptr_eq(known, &cell))
        {
            running.remove(&key);
        }
    }

    /// `binding` changed hands: whoever asks next starts a read of their own
    /// instead of waiting on one begun for the old login.
    pub fn forget(&self, binding: &CredentialBinding) {
        self.running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|key, _| key.binding != *binding);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage_limits::model::{BalanceUnit, UsageBalance, WindowKind};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const OPUS: &str = "claude-opus-5-5";
    const FABLE: &str = "claude-fable-1";

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + secs, 0).unwrap()
    }

    fn binding(id: &str) -> CredentialBinding {
        CredentialBinding::new(id)
    }

    fn window(id: &str, used: f64, reset: Option<i64>) -> UsageWindow {
        UsageWindow {
            id: id.into(),
            kind: WindowKind::Session,
            label: id.into(),
            scope_label: None,
            used_percent: used,
            resets_at: reset.map(at),
            duration_mins: None,
            model_scope: Vec::new(),
        }
    }

    fn model_window(id: &str, model: &str, used: f64, reset: Option<i64>) -> UsageWindow {
        UsageWindow {
            model_scope: vec![model.to_string()],
            ..window(id, used, reset)
        }
    }

    fn credits(id: &str, remaining: f64) -> UsageBalance {
        let mut balance = UsageBalance::new(id, id, BalanceUnit::Currency("USD".into()));
        balance.remaining = Some(remaining);
        balance
    }

    fn figures(windows: Vec<UsageWindow>, balances: Vec<UsageBalance>) -> UsageFigures {
        UsageFigures {
            windows,
            balances,
            reset_credits: None,
        }
    }

    fn hit(id: &str, kind: LimitKind, scope: LimitScope, window: Option<&str>) -> LimitHit {
        LimitHit {
            kind,
            scope,
            window_id: window.map(str::to_string),
            credential_binding: binding(id),
            provider: ANTHROPIC.into(),
        }
    }

    fn model_scope(model: &str) -> LimitScope {
        LimitScope::Model {
            model_id: model.into(),
        }
    }

    /// The predicate over `figures` read at `read` with no session reports.
    fn judge(
        book: &EvidenceBook,
        id: &str,
        figures: Option<&UsageFigures>,
        read: i64,
        model: Option<&str>,
        now: i64,
    ) -> Exhaustion {
        let reported = HashMap::new();
        let observed = figures.map(|figures| Observation {
            source: UsageSource::Claude,
            figures,
            read_at: Some(at(read)),
            reported: &reported,
        });
        exhaustion(
            book.get(&binding(id), ANTHROPIC),
            observed.as_ref(),
            ANTHROPIC,
            model,
            at(now),
        )
    }

    #[test]
    fn nothing_known_is_unknown() {
        let book = EvidenceBook::default();
        assert_eq!(judge(&book, "claude:a", None, 0, None, 0), Exhaustion::Unknown);
        // Full with no reset: neither spent nor free.
        let undated = figures(vec![window("five_hour", 100.0, None)], vec![]);
        assert_eq!(
            judge(&book, "claude:a", Some(&undated), 0, Some(OPUS), 10),
            Exhaustion::Unknown
        );
    }

    #[test]
    fn a_full_window_with_a_reset_ahead_exhausts_until_the_reset() {
        let book = EvidenceBook::default();
        let full = figures(
            vec![
                window("five_hour", 99.6, Some(3_600)),
                window("weekly", 100.0, Some(86_400)),
            ],
            vec![],
        );
        assert_eq!(
            judge(&book, "claude:a", Some(&full), 0, Some(OPUS), 10),
            Exhaustion::Exhausted {
                until: Some(at(86_400))
            }
        );
        // Past both resets the old periods say nothing against the new ones.
        assert_eq!(
            judge(&book, "claude:a", Some(&full), 0, Some(OPUS), 90_000),
            Exhaustion::Available
        );
        let room = figures(vec![window("five_hour", 80.0, Some(3_600))], vec![]);
        assert_eq!(
            judge(&book, "claude:a", Some(&room), 0, None, 10),
            Exhaustion::Available
        );
    }

    #[test]
    fn usable_extra_credits_carry_a_full_window() {
        let mut book = EvidenceBook::default();
        let carried = figures(
            vec![window("five_hour", 100.0, Some(3_600))],
            vec![credits("extra_usage", 25.0)],
        );
        assert_eq!(
            judge(&book, "claude:a", Some(&carried), 0, Some(OPUS), 10),
            Exhaustion::Available
        );
        // Spent to the last cent: the window counts again.
        let spent = figures(
            vec![window("five_hour", 100.0, Some(3_600))],
            vec![credits("extra_usage", 0.0)],
        );
        assert!(judge(&book, "claude:a", Some(&spent), 0, Some(OPUS), 10).is_exhausted());
        // The provider's word after the read beats the balance.
        let allowance = Allowance {
            extra_credits_usable: Some(false),
            ..Allowance::default()
        };
        book.record_allowance(&binding("claude:a"), ANTHROPIC, allowance, at(5));
        assert!(judge(&book, "claude:a", Some(&carried), 0, Some(OPUS), 10).is_exhausted());
        // A read after it decides again.
        assert_eq!(
            judge(&book, "claude:a", Some(&carried), 6, Some(OPUS), 10),
            Exhaustion::Available
        );
    }

    #[test]
    fn a_full_monthly_spend_never_exhausts_the_plan() {
        let book = EvidenceBook::default();
        let capped = figures(
            vec![
                window("five_hour", 30.0, Some(3_600)),
                window("monthly_spend", 100.0, None),
            ],
            vec![credits("extra_usage", 0.0)],
        );
        assert_eq!(
            judge(&book, "claude:a", Some(&capped), 0, Some(OPUS), 10),
            Exhaustion::Available
        );
        assert_eq!(
            judge(&book, "claude:a", Some(&capped), 0, None, 10),
            Exhaustion::Available
        );
        // It only spends the extra credits: a full plan window then counts,
        // whatever balance the card still shows.
        let both = figures(
            vec![
                window("five_hour", 100.0, Some(3_600)),
                window("monthly_spend", 100.0, None),
            ],
            vec![credits("extra_usage", 5.0)],
        );
        assert_eq!(
            judge(&book, "claude:a", Some(&both), 0, Some(OPUS), 10),
            Exhaustion::Exhausted {
                until: Some(at(3_600))
            }
        );
        // Alone it says nothing about the plan.
        let alone = figures(vec![window("monthly_spend", 100.0, None)], vec![]);
        assert_eq!(
            judge(&book, "claude:a", Some(&alone), 0, Some(OPUS), 10),
            Exhaustion::Unknown
        );
    }

    #[test]
    fn a_model_window_exhausts_only_its_model() {
        let book = EvidenceBook::default();
        let fable = figures(
            vec![
                window("five_hour", 20.0, Some(3_600)),
                model_window("weekly_model:fable", "fable", 100.0, Some(86_400)),
            ],
            vec![],
        );
        assert!(judge(&book, "claude:a", Some(&fable), 0, Some(FABLE), 10).is_exhausted());
        assert_eq!(
            judge(&book, "claude:a", Some(&fable), 0, Some(OPUS), 10),
            Exhaustion::Available
        );
        // The account as a whole is not out.
        assert_eq!(
            judge(&book, "claude:a", Some(&fable), 0, None, 10),
            Exhaustion::Available
        );
        // A surface's limit never stands for a model.
        let surface = figures(
            vec![window("weekly_surface:claude_ai", 100.0, Some(86_400))],
            vec![],
        );
        assert_eq!(
            judge(&book, "claude:a", Some(&surface), 0, Some(OPUS), 10),
            Exhaustion::Unknown
        );
    }

    #[test]
    fn hits_latch_by_kind_and_scope() {
        let mut book = EvidenceBook::default();
        let a = binding("claude:a");
        // Not entitled to one model: only that model, no reset known.
        book.record_hit(
            &a,
            ANTHROPIC,
            hit(
                "claude:a",
                LimitKind::NotEntitled,
                model_scope(FABLE),
                None,
            ),
            None,
            at(0),
        );
        assert_eq!(
            judge(&book, "claude:a", None, 0, Some(FABLE), 10),
            Exhaustion::Exhausted { until: None }
        );
        assert_eq!(
            judge(&book, "claude:a", None, 0, Some(OPUS), 10),
            Exhaustion::Unknown
        );
        assert_eq!(judge(&book, "claude:a", None, 0, None, 10), Exhaustion::Unknown);
        // Credits spent: every model.
        book.record_hit(
            &a,
            ANTHROPIC,
            hit("claude:a", LimitKind::Credits, LimitScope::Account, None),
            Some(at(7_200)),
            at(20),
        );
        for model in [Some(OPUS), Some(FABLE), None] {
            assert!(judge(&book, "claude:a", None, 0, model, 30).is_exhausted());
        }
        // A window: until its reset.
        let mut book = EvidenceBook::default();
        book.record_hit(
            &a,
            ANTHROPIC,
            hit(
                "claude:a",
                LimitKind::Window,
                LimitScope::Account,
                Some("five_hour"),
            ),
            Some(at(3_600)),
            at(0),
        );
        assert_eq!(
            judge(&book, "claude:a", None, 0, Some(OPUS), 10),
            Exhaustion::Exhausted {
                until: Some(at(3_600))
            }
        );
    }

    #[test]
    fn a_hit_lapses_at_its_reset_or_after_five_hours() {
        let mut book = EvidenceBook::default();
        let a = binding("claude:a");
        let five_hour = hit(
            "claude:a",
            LimitKind::Window,
            LimitScope::Account,
            Some("five_hour"),
        );
        book.record_hit(&a, ANTHROPIC, five_hour.clone(), Some(at(600)), at(0));
        assert!(judge(&book, "claude:a", None, 0, None, 599).is_exhausted());
        assert_eq!(judge(&book, "claude:a", None, 0, None, 600), Exhaustion::Unknown);

        let mut book = EvidenceBook::default();
        book.record_hit(&a, ANTHROPIC, five_hour, None, at(0));
        let five_hours = DEFAULT_LATCH_HOURS * 3_600;
        assert_eq!(
            judge(&book, "claude:a", None, 0, None, five_hours - 1),
            Exhaustion::Exhausted { until: None }
        );
        assert_eq!(
            judge(&book, "claude:a", None, 0, None, five_hours),
            Exhaustion::Unknown
        );
    }

    #[test]
    fn the_same_limit_twice_is_one_latch_with_the_newest_reset() {
        let mut book = EvidenceBook::default();
        let a = binding("claude:a");
        let five_hour = hit(
            "claude:a",
            LimitKind::Window,
            LimitScope::Account,
            Some("five_hour"),
        );
        book.record_hit(&a, ANTHROPIC, five_hour.clone(), Some(at(3_600)), at(0));
        book.record_hit(&a, ANTHROPIC, five_hour.clone(), Some(at(3_660)), at(5));
        // No reset this time: the known one stays.
        book.record_hit(&a, ANTHROPIC, five_hour, None, at(6));
        let hits = book.get(&a, ANTHROPIC).unwrap().hits();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].resets_at, Some(at(3_660)));
        assert_eq!(hits[0].at, at(6));
    }

    #[test]
    fn two_accounts_never_share_evidence() {
        let mut book = EvidenceBook::default();
        book.record_hit(
            &binding("claude:a"),
            ANTHROPIC,
            hit(
                "claude:a",
                LimitKind::Window,
                LimitScope::Account,
                Some("five_hour"),
            ),
            Some(at(3_600)),
            at(0),
        );
        assert!(judge(&book, "claude:a", None, 0, None, 10).is_exhausted());
        assert_eq!(judge(&book, "claude:b", None, 0, None, 10), Exhaustion::Unknown);
        // Nor two providers of one credential file.
        assert!(book.get(&binding("claude:a"), "openai-codex").is_none());
        // A success on the other account clears nothing here.
        book.clear_on_success(&binding("claude:b"), ANTHROPIC, Some(OPUS), at(20));
        assert!(judge(&book, "claude:a", None, 0, None, 30).is_exhausted());
    }

    #[test]
    fn a_pi_card_keeps_its_providers_apart() {
        let book = EvidenceBook::default();
        let reported = HashMap::new();
        let pi = figures(
            vec![
                window("claude:five_hour", 100.0, Some(3_600)),
                window("codex:five_hour", 10.0, Some(3_600)),
            ],
            vec![],
        );
        let observed = Observation {
            source: UsageSource::Pi,
            figures: &pi,
            read_at: Some(at(0)),
            reported: &reported,
        };
        let judge = |provider: &str| {
            exhaustion(
                book.get(&binding("pi:a"), provider),
                Some(&observed),
                provider,
                Some("gpt-5.2"),
                at(10),
            )
        };
        assert!(judge("anthropic").is_exhausted());
        assert_eq!(judge("openai-codex"), Exhaustion::Available);
        assert_eq!(judge("google"), Exhaustion::Unknown);
    }

    #[test]
    fn a_success_clears_its_scope_and_outranks_older_readings() {
        let mut book = EvidenceBook::default();
        let a = binding("claude:a");
        book.record_hit(
            &a,
            ANTHROPIC,
            hit(
                "claude:a",
                LimitKind::Window,
                model_scope(FABLE),
                Some("weekly_overage_included"),
            ),
            Some(at(86_400)),
            at(0),
        );
        book.record_hit(
            &a,
            ANTHROPIC,
            hit(
                "claude:a",
                LimitKind::Window,
                LimitScope::Account,
                Some("five_hour"),
            ),
            Some(at(3_600)),
            at(0),
        );
        // A turn on another model: the account is fine, Fable still is not.
        book.clear_on_success(&a, ANTHROPIC, Some(OPUS), at(10));
        assert_eq!(judge(&book, "claude:a", None, 0, Some(OPUS), 20), Exhaustion::Unknown);
        assert!(judge(&book, "claude:a", None, 0, Some(FABLE), 20).is_exhausted());
        book.clear_on_success(&a, ANTHROPIC, Some(FABLE), at(30));
        assert!(!judge(&book, "claude:a", None, 0, Some(FABLE), 40).is_exhausted());

        // A full window read before a success no longer exhausts; one read
        // after it does.
        let full = figures(vec![window("five_hour", 100.0, Some(3_600))], vec![]);
        assert_eq!(
            judge(&book, "claude:a", Some(&full), 5, Some(OPUS), 40),
            Exhaustion::Available
        );
        assert!(judge(&book, "claude:a", Some(&full), 35, Some(OPUS), 40).is_exhausted());
    }

    #[test]
    fn a_later_reading_of_the_window_with_room_ends_the_latch() {
        let mut book = EvidenceBook::default();
        let a = binding("claude:a");
        book.record_hit(
            &a,
            ANTHROPIC,
            hit(
                "claude:a",
                LimitKind::Window,
                LimitScope::Account,
                Some("five_hour"),
            ),
            Some(at(3_600)),
            at(100),
        );
        let room = figures(vec![window("five_hour", 12.0, Some(18_000))], vec![]);
        // Read before the hit: not a recovery.
        assert!(judge(&book, "claude:a", Some(&room), 50, None, 200).is_exhausted());
        // Read after it.
        assert_eq!(
            judge(&book, "claude:a", Some(&room), 150, None, 200),
            Exhaustion::Available
        );
        // A session report counts as a reading too.
        let reported = HashMap::from([("five_hour".to_string(), at(120))]);
        let observed = Observation {
            source: UsageSource::Claude,
            figures: &room,
            read_at: Some(at(50)),
            reported: &reported,
        };
        assert_eq!(
            exhaustion(book.get(&a, ANTHROPIC), Some(&observed), ANTHROPIC, None, at(200)),
            Exhaustion::Available
        );
    }

    #[test]
    fn a_plan_block_holds_unless_credits_carry_it() {
        let mut book = EvidenceBook::default();
        let a = binding("codex:a");
        let blocked = Allowance {
            plan_allowed: Some(false),
            resets_at: Some(at(7_200)),
            ..Allowance::default()
        };
        book.record_allowance(&a, ANTHROPIC, blocked, at(0));
        assert_eq!(
            judge(&book, "codex:a", None, 0, None, 10),
            Exhaustion::Exhausted {
                until: Some(at(7_200))
            }
        );
        let carried = figures(vec![], vec![credits("credits", 3.0)]);
        assert_eq!(
            judge(&book, "codex:a", Some(&carried), 0, None, 10),
            Exhaustion::Available
        );
        assert_eq!(judge(&book, "codex:a", None, 0, None, 7_200), Exhaustion::Unknown);
        book.clear_on_success(&a, ANTHROPIC, None, at(20));
        assert_eq!(judge(&book, "codex:a", None, 0, None, 30), Exhaustion::Unknown);
    }

    #[test]
    fn an_allowed_signal_outranks_older_account_readings() {
        let mut book = EvidenceBook::default();
        let full = figures(
            vec![
                window("five_hour", 100.0, Some(3_600)),
                model_window("weekly_model:fable", "fable", 100.0, Some(86_400)),
            ],
            vec![],
        );
        let allowed = Allowance {
            plan_allowed: Some(true),
            ..Allowance::default()
        };
        book.record_allowance(&binding("claude:a"), ANTHROPIC, allowed, at(10));
        assert_eq!(
            judge(&book, "claude:a", Some(&full), 0, Some(OPUS), 20),
            Exhaustion::Available
        );
        // Not a model's own window.
        assert!(judge(&book, "claude:a", Some(&full), 0, Some(FABLE), 20).is_exhausted());
    }

    #[test]
    fn headroom_is_the_fullest_window_in_scope() {
        let mut book = EvidenceBook::default();
        let reported = HashMap::new();
        let read = figures(
            vec![
                window("five_hour", 30.0, Some(3_600)),
                window("weekly", 55.0, Some(86_400)),
                model_window("weekly_model:fable", "fable", 90.0, Some(86_400)),
                window("monthly_spend", 100.0, None),
            ],
            vec![],
        );
        let observed = Observation {
            source: UsageSource::Claude,
            figures: &read,
            read_at: Some(at(0)),
            reported: &reported,
        };
        let room = |model: Option<&str>, now: i64| {
            headroom(None, Some(&observed), ANTHROPIC, model, at(now))
        };
        assert_eq!(room(Some(OPUS), 10), Some(45.0));
        assert_eq!(room(Some(FABLE), 10), Some(10.0));
        // Both periods are over: a new one starts empty.
        assert_eq!(room(Some(OPUS), 90_000), Some(100.0));
        assert_eq!(headroom(None, None, ANTHROPIC, None, at(0)), None);
        // Exhausted: no room, whatever the figures say.
        let a = binding("claude:a");
        book.record_hit(
            &a,
            ANTHROPIC,
            hit("claude:a", LimitKind::Credits, LimitScope::Account, None),
            None,
            at(0),
        );
        assert_eq!(
            headroom(
                book.get(&a, ANTHROPIC),
                Some(&observed),
                ANTHROPIC,
                Some(OPUS),
                at(10)
            ),
            Some(0.0)
        );
    }

    #[test]
    fn resets_are_those_of_the_fullest_and_of_the_longest_window() {
        let reported = HashMap::new();
        let long = |window: UsageWindow, mins: u32| UsageWindow {
            duration_mins: Some(mins),
            ..window
        };
        let monthly = UsageWindow {
            kind: WindowKind::Monthly,
            ..window("monthly", 5.0, Some(900_000))
        };
        let read = figures(
            vec![
                long(window("five_hour", 80.0, Some(3_600)), 300),
                long(window("weekly", 20.0, Some(86_400)), 10_080),
                long(
                    model_window("weekly_model:fable", "fable", 90.0, Some(80_000)),
                    10_080,
                ),
                window("monthly_spend", 100.0, Some(950_000)),
            ],
            vec![],
        );
        let observed = |figures| Observation {
            source: UsageSource::Claude,
            figures,
            read_at: Some(at(0)),
            reported: &reported,
        };
        let seen = observed(&read);
        let tightest = |model, now| tightest_reset(None, Some(&seen), ANTHROPIC, model, at(now));
        let longest = |model, now| longest_reset(Some(&seen), ANTHROPIC, model, at(now));
        assert_eq!(tightest(Some(OPUS), 10), Some(at(3_600)));
        assert_eq!(tightest(Some(FABLE), 10), Some(at(80_000)));
        assert_eq!(longest(Some(OPUS), 10), Some(at(86_400)));
        // Its session is over, so the week is what is left to go by.
        assert_eq!(tightest(Some(OPUS), 4_000), Some(at(86_400)));
        // Nothing is ahead.
        assert_eq!(tightest(Some(OPUS), 90_000), None);
        assert_eq!(longest(Some(OPUS), 90_000), None);
        assert_eq!(tightest_reset(None, None, ANTHROPIC, None, at(0)), None);
        assert_eq!(longest_reset(None, ANTHROPIC, None, at(0)), None);

        // A window that doesn't say how long it runs goes by its kind; of two
        // as full the later one holds.
        let read = figures(
            vec![long(window("weekly", 5.0, Some(86_400)), 10_080), monthly],
            vec![],
        );
        let seen = observed(&read);
        assert_eq!(
            longest_reset(Some(&seen), ANTHROPIC, None, at(10)),
            Some(at(900_000))
        );
        assert_eq!(
            tightest_reset(None, Some(&seen), ANTHROPIC, None, at(10)),
            Some(at(900_000))
        );
    }

    #[test]
    fn a_spent_balance_exhausts_only_a_service_paid_as_you_go() {
        let a = binding("deepseek:a");
        let mut book = EvidenceBook::default();
        let reported = HashMap::new();
        let judge = |book: &EvidenceBook, source, figures: &UsageFigures, now| {
            let observed = Observation {
                source,
                figures,
                read_at: Some(at(0)),
                reported: &reported,
            };
            exhaustion(book.get(&a, "deepseek"), Some(&observed), "deepseek", None, at(now))
        };
        let spent = figures(
            vec![],
            vec![credits("balance:CNY", 0.0), credits("balance:USD", -0.2)],
        );
        assert_eq!(
            judge(&book, UsageSource::DeepSeek, &spent, 10),
            Exhaustion::Exhausted { until: None }
        );
        // One currency with money in it is enough.
        let some = figures(vec![], vec![credits("balance:CNY", 0.0), credits("balance:USD", 3.0)]);
        assert_eq!(judge(&book, UsageSource::DeepSeek, &some, 10), Exhaustion::Unknown);
        // A balance nobody knows, none at all, or a coding plan's windows.
        let mut unread = credits("spend_daily", 0.0);
        unread.remaining = None;
        for figures in [
            figures(vec![], vec![credits("balance:USD", 0.0), unread]),
            figures(vec![], vec![]),
            figures(
                vec![window("five_hour", 10.0, Some(3_600))],
                vec![credits("balance:USD", 0.0)],
            ),
        ] {
            assert!(!judge(&book, UsageSource::Zhipu, &figures, 10).is_exhausted());
        }
        // A plan goes on without its extra credits.
        let plan = figures(vec![], vec![credits("credits", 0.0)]);
        assert_eq!(judge(&book, UsageSource::Codex, &plan, 10), Exhaustion::Unknown);
        // Topped up since the read.
        book.clear_on_success(&a, "deepseek", None, at(20));
        assert_eq!(judge(&book, UsageSource::DeepSeek, &spent, 30), Exhaustion::Available);
    }

    #[test]
    fn models_match_by_their_words() {
        assert!(model_matches("opus", "claude-opus-4-5-20251101"));
        assert!(model_matches("claude_opus", "claude-opus-5-5"));
        assert!(model_matches("fable", FABLE));
        assert!(model_matches("claude_opus", "opus"));
        assert!(model_matches("gpt-5.1-codex", "gpt-5.1-codex"));
        assert!(!model_matches("fable", OPUS));
        assert!(!model_matches("opus", "sonnet"));
        assert!(!model_matches("", OPUS));
        assert!(!model_matches("claude_opus_5", "5"));
    }

    #[test]
    fn reset_times_come_from_the_native_frames() {
        let parked = json!({
            "type": "system",
            "subtype": "api_retry",
            "attempt": 1,
            "usage_limit": {"rate_limit_type": "seven_day", "resets_at": 1_800_003_600}
        });
        assert_eq!(
            parked_usage_limit(&parked),
            Some(ParkedLimit {
                resets_at: Some(at(3_600)),
                rate_limit_type: Some("seven_day".into()),
            })
        );
        // A plain retry is progress, not a limit.
        assert_eq!(
            parked_usage_limit(&json!({"type": "system", "subtype": "api_retry", "attempt": 2})),
            None
        );
        assert_eq!(
            parked_usage_limit(&json!({"subtype": "init", "usage_limit": {"resets_at": 1}})),
            None
        );
        let data = json!({"resetsAt": "2027-01-15T08:00:00Z", "poolId": "plan"});
        assert_eq!(
            acp_quota_reset(Some(&data)),
            Some(
                DateTime::parse_from_rfc3339("2027-01-15T08:00:00Z")
                    .unwrap()
                    .with_timezone(&Utc)
            )
        );
        assert_eq!(acp_quota_reset(Some(&json!({}))), None);
        assert_eq!(acp_quota_reset(None), None);
    }

    #[test]
    fn claude_limit_types_name_their_window_and_scope() {
        let a = binding("claude:a");
        let five = claude_limit_hit(&a, Some("five_hour"), OPUS);
        assert_eq!(
            (five.kind, &five.scope, five.window_id.as_deref()),
            (LimitKind::Window, &LimitScope::Account, Some("five_hour"))
        );
        assert_eq!(five.credential_binding, a);
        assert_eq!(five.provider, ANTHROPIC);
        let opus = claude_limit_hit(&a, Some("seven_day_opus"), OPUS);
        assert_eq!(opus.scope, model_scope("opus"));
        assert_eq!(opus.window_id.as_deref(), Some("weekly_model:opus"));
        // Fable's weekly limit is the turn's model only (§16.2).
        let fable = claude_limit_hit(&a, Some("seven_day_overage_included"), FABLE);
        assert_eq!(fable.scope, model_scope(FABLE));
        let overage = claude_limit_hit(&a, Some("overage"), OPUS);
        assert_eq!(
            (overage.kind, &overage.scope),
            (LimitKind::Credits, &LimitScope::Account)
        );
        assert_eq!(page_window_id(&overage), "credits");
        assert_eq!(page_window_id(&five), "five_hour");
        let unknown = claude_limit_hit(&a, None, OPUS);
        assert_eq!(unknown.scope, LimitScope::Account);
        assert_eq!(page_window_id(&unknown), "window");
    }

    #[test]
    fn codex_codes_name_a_usage_limit_or_nothing() {
        let a = binding("codex:a");
        let plan = codex_limit_hit(&a, "openai", &json!("usageLimitExceeded")).unwrap();
        assert_eq!(
            (plan.kind, &plan.scope, plan.provider.as_str()),
            (LimitKind::Window, &LimitScope::Account, "openai")
        );
        for code in CODEX_SPEND_LIMIT_CODES {
            let spent = codex_limit_hit(&a, "openai", &json!(code)).unwrap();
            assert_eq!(
                (spent.kind, &spent.scope),
                (LimitKind::Credits, &LimitScope::Account)
            );
        }
        let gateway = json!({"gatewaySpendLimitExceeded": {}});
        assert_eq!(
            codex_limit_hit(&a, "gw", &gateway).map(|hit| hit.kind),
            Some(LimitKind::Credits)
        );
        // Throttled, signed out: no usage limit.
        assert!(codex_limit_hit(&a, "openai", &json!("rateLimitExceeded")).is_none());
        let unauthorized = json!({"httpConnectionFailed": {"httpStatusCode": 401}});
        assert!(codex_limit_hit(&a, "openai", &unauthorized).is_none());
        assert!(codex_limit_hit(&a, "openai", &json!(null)).is_none());
    }

    #[test]
    fn accounts_are_noted_and_forgotten_with_their_binding() {
        let mut book = EvidenceBook::default();
        let a = binding("claude:a");
        book.note_account(&a, Some(AccountIdentity("acct-1".into())));
        book.record_hit(
            &a,
            ANTHROPIC,
            hit("claude:a", LimitKind::Credits, LimitScope::Account, None),
            None,
            at(0),
        );
        assert_eq!(book.account(&a), Some(&AccountIdentity("acct-1".into())));
        book.forget("claude:a");
        assert!(book.account(&a).is_none());
        assert!(book.last_account(&a).is_none());
        assert!(book.get(&a, ANTHROPIC).is_none());
        book.note_account(&a, Some(AccountIdentity("acct-1".into())));
        book.note_account(&a, None);
        assert!(book.account(&a).is_none());
        assert_eq!(book.last_account(&a), Some(&AccountIdentity("acct-1".into())));
    }

    #[test]
    fn a_first_sighting_of_the_account_keeps_the_evidence() {
        let mut book = EvidenceBook::default();
        let a = binding("claude:a");
        book.record_hit(
            &a,
            ANTHROPIC,
            hit("claude:a", LimitKind::Credits, LimitScope::Account, None),
            None,
            at(0),
        );
        assert!(!book.note_account(&a, Some(AccountIdentity("acct-1".into()))));
        assert!(judge(&book, "claude:a", None, 0, None, 10).is_exhausted());
        // The same account told again changes nothing.
        assert!(!book.note_account(&a, Some(AccountIdentity("acct-1".into()))));
        assert!(judge(&book, "claude:a", None, 0, None, 10).is_exhausted());
    }

    #[test]
    fn another_account_at_the_binding_drops_the_old_ones_evidence() {
        let mut book = EvidenceBook::default();
        let (a, b) = (binding("claude:a"), binding("claude:b"));
        let spent = || hit("claude:a", LimitKind::Credits, LimitScope::Account, None);
        let blocked = Allowance {
            plan_allowed: Some(false),
            ..Allowance::default()
        };
        book.note_account(&a, Some(AccountIdentity("acct-1".into())));
        book.record_hit(&a, ANTHROPIC, spent(), None, at(0));
        book.record_allowance(&a, ANTHROPIC, blocked, at(0));
        book.record_hit(
            &b,
            ANTHROPIC,
            hit("claude:b", LimitKind::Credits, LimitScope::Account, None),
            None,
            at(0),
        );
        assert!(book.note_account(&a, Some(AccountIdentity("acct-2".into()))));
        assert!(book.get(&a, ANTHROPIC).is_none());
        assert_eq!(book.account(&a), Some(&AccountIdentity("acct-2".into())));
        assert_eq!(judge(&book, "claude:a", None, 0, None, 10), Exhaustion::Unknown);
        // Another binding's evidence is its own.
        assert!(judge(&book, "claude:b", None, 0, None, 10).is_exhausted());

        // A probe that could not tell in between does not hide the change.
        book.record_hit(&a, ANTHROPIC, spent(), None, at(20));
        book.note_account(&a, None);
        assert!(book.note_account(&a, Some(AccountIdentity("acct-3".into()))));
        assert!(book.get(&a, ANTHROPIC).is_none());
    }

    #[tokio::test]
    async fn one_confirmation_runs_per_binding_and_provider() {
        let confirmations = Confirmations::default();
        let reads = AtomicUsize::new(0);
        let gate = tokio::sync::Semaphore::new(0);
        let (reads, gate) = (&reads, &gate);
        let read = move || async move {
            reads.fetch_add(1, Ordering::SeqCst);
            let _ = gate.acquire().await;
        };
        let a = EvidenceKey::new(&binding("claude:a"), ANTHROPIC);
        let b = EvidenceKey::new(&binding("claude:b"), ANTHROPIC);
        let release = async move {
            tokio::task::yield_now().await;
            gate.add_permits(8);
        };
        tokio::join!(
            confirmations.run(a.clone(), read),
            confirmations.run(a.clone(), read),
            confirmations.run(b, read),
            release
        );
        // The two asking about `a` shared one read; `b` had its own.
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        // A finished confirmation is not reused by a later one.
        confirmations.run(a, read).await;
        assert_eq!(reads.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn a_binding_that_changed_hands_starts_its_own_confirmation() {
        let confirmations = Confirmations::default();
        let reads = AtomicUsize::new(0);
        let gate = tokio::sync::Semaphore::new(0);
        let (reads, gate) = (&reads, &gate);
        let read = move || async move {
            reads.fetch_add(1, Ordering::SeqCst);
            let _ = gate.acquire().await;
        };
        let a = binding("claude:a");
        let key = EvidenceKey::new(&a, ANTHROPIC);
        let after_the_change = async {
            tokio::task::yield_now().await;
            confirmations.forget(&a);
            confirmations.run(key.clone(), read).await;
        };
        let release = async move {
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
            gate.add_permits(8);
        };
        tokio::join!(
            confirmations.run(key.clone(), read),
            after_the_change,
            release
        );
        // The read begun for the old login was not shared with the new one.
        assert_eq!(reads.load(Ordering::SeqCst), 2);
    }
}
