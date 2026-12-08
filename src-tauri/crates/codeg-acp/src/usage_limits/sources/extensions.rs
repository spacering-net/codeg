//! The extensions' usage sources (extensions plan §8.5 "额度来源", phase
//! two): figures an extension's process reports (`contrib/request`
//! `usageReport`), reached through `codeg_extension::mounts::usage_sources()`
//! (the root crate installs it; without it there are none).
//!
//! The service lists these next to the built-in sources — one entry per
//! source, with the built-in sources' minimum interval, schedule and backoff —
//! and shows each account of the last answer as its own report (windows →
//! `UsageWindow`, balances → `UsageBalance`). The report ids name the
//! extension, the source and the account ([`source_report_id`],
//! [`account_report_id`]), so the snapshot's revision logic and the status bar
//! treat them like any other report. An extension that is disabled, or every
//! extension while the switch is off, drops out of the next snapshot.
//!
//! Everything but the two entry points is pure, so the tests drive it with
//! `codeg_extension::testing::FakeUsageSources` instead of the process-wide
//! injection point (first install wins, shared by every test).

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use chrono::{DateTime, Utc};
use codeg_extension::ids::{ActivationRef, InstanceId};
use codeg_extension::mounts::{
    usage_sources, ExtensionUsageAccount, ExtensionUsageBalance, ExtensionUsageSourceRef,
    ExtensionUsageSources, ExtensionUsageWindow, UsageReportResult,
};
use codeg_extension::{ExtErrorCode, ExtResult};

use super::{clamp_percent, Attempt, Failure, Fetched};
use crate::usage_limits::model::{
    BalanceUnit, UsageBalance, UsageFigures, UsageReport, UsageState, UsageWindow, WindowKind,
};

/// What every extension report id starts with. No built-in report id does
/// (they start with their source's name).
pub const REPORT_ID_PREFIX: &str = "ext:";

/// Between a source's report id and one of its accounts. Neither an instance
/// id nor a contribution id can contain it.
const ACCOUNT_SEPARATOR: char = '#';

/// Prefixed to the ids of an extension's windows and balances, so the page
/// never takes one for a built-in figure it names specially
/// (`monthly_spend`, `balance:…`, `credits`, `extra_usage`, `spend_…`) and
/// always shows the extension's own label.
const FIGURE_ID_PREFIX: &str = "ext:";

/// The extensions' usage sources now (none while extensions are off).
pub fn extension_sources() -> Vec<ExtensionUsageSourceRef> {
    extension_sources_from(usage_sources())
}

/// One source's current report, as its extension answered it (validated).
///
/// Errors: the extension's (not running and could not start, timed out,
/// failed, answered something invalid).
pub async fn fetch(source: &ExtensionUsageSourceRef) -> ExtResult<UsageReportResult> {
    fetch_from(usage_sources(), source).await
}

/// [`extension_sources`] from `sources`. A source listed twice (same
/// extension, same id) is kept once, the first time.
pub(crate) fn extension_sources_from(
    sources: &dyn ExtensionUsageSources,
) -> Vec<ExtensionUsageSourceRef> {
    let mut seen: HashSet<(InstanceId, String)> = HashSet::new();
    sources
        .sources()
        .into_iter()
        .filter(|source| seen.insert((source.instance.clone(), source.id.clone())))
        .collect()
}

/// [`fetch`] from `sources`.
pub(crate) async fn fetch_from(
    sources: &dyn ExtensionUsageSources,
    source: &ExtensionUsageSourceRef,
) -> ExtResult<UsageReportResult> {
    sources.report(source).await
}

// ─── Report ids ─────────────────────────────────────────────────────────

/// The report id of a source: `ext:<instance>:<source>`. Also the id of its
/// entry in the service.
pub fn source_report_id(instance: &InstanceId, source: &str) -> String {
    format!("{REPORT_ID_PREFIX}{instance}:{source}")
}

/// The report id of one account of the source whose report id is
/// `source_id`: `ext:<instance>:<source>#<account>`.
pub fn account_report_id(source_id: &str, account: &str) -> String {
    format!("{source_id}{ACCOUNT_SEPARATOR}{account}")
}

/// The entry a report id belongs to: an extension account's report id → its
/// source's; any other id as it is.
pub fn entry_id_of(report_id: &str) -> &str {
    if !report_id.starts_with(REPORT_ID_PREFIX) {
        return report_id;
    }
    match report_id.split_once(ACCOUNT_SEPARATOR) {
        Some((source_id, _)) => source_id,
        None => report_id,
    }
}

// ─── Mapping ────────────────────────────────────────────────────────────

/// One account of a source's last answer, mapped to the page's figures.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtensionAccount {
    /// The account's id in the source.
    pub id: String,
    pub label: Option<String>,
    pub plan: Option<String>,
    pub figures: UsageFigures,
}

/// One read of a source, as the service folds it in: the attempt (backoff,
/// schedule, the failure's text) and, after a success, every account the
/// answer listed.
///
/// The attempt's own figures are empty: the accounts carry them, and
/// [`account_reports`] shows each. Its fingerprint is the source's report
/// id, stable for as long as the source is, so a failure keeps the last
/// accounts' figures (shown as last known) rather than dropping them.
///
/// `None`: the answer is stale and is dropped, neither figures nor a
/// failure (extensions plan §8.5). The root crate's `report()` says so with
/// `conflict` when the extension was disabled, reloaded or updated, or the
/// switch went off, while it answered; an extension's own `conflict` never
/// reaches here as one (the root crate reports it as `internal`).
pub fn read_of(
    source: &ExtensionUsageSourceRef,
    result: ExtResult<UsageReportResult>,
) -> Option<(Attempt, Option<Vec<ExtensionAccount>>)> {
    let fingerprint = Some(source_report_id(&source.instance, &source.id));
    Some(match result {
        Ok(report) => (
            Attempt {
                fingerprint,
                result: Ok(Fetched {
                    figures: UsageFigures::default(),
                    account_label: None,
                    plan_label: None,
                }),
            },
            Some(accounts_of(report)),
        ),
        Err(error) if error.code == ExtErrorCode::Conflict => return None,
        // The extension's text, shown as plain text; no wait of its own.
        Err(error) => (
            Attempt {
                fingerprint,
                result: Err(Failure::failed(error.message)),
            },
            None,
        ),
    })
}

// ─── Late answers ───────────────────────────────────────────────────────

/// Makes an extension's answer count only while the activation it came from
/// is current, checked in one step with revocation (extensions plan §8.5:
/// a result that arrives after the extension is disabled, reloaded or
/// updated, or after extensions are switched off, is dropped). The root
/// crate implements it over its revocation gate and installs it with its
/// usage sources ([`install_commit_gate`]); without one there is no
/// extensions host, and answers are folded in as they come.
pub trait UsageCommitGate: Send + Sync {
    /// The activation of `instance` now; `None` when it is not active or
    /// extensions are off.
    fn activation(&self, instance: &InstanceId) -> Option<ActivationRef>;

    /// Runs `apply` if `activation` is still current and extensions are on,
    /// atomically with respect to its revocation; whether it ran. `apply`
    /// must be quick and must not call into the extensions host.
    fn commit(&self, activation: &ActivationRef, apply: Box<dyn FnOnce() + '_>) -> bool;
}

static COMMIT_GATE: OnceLock<Arc<dyn UsageCommitGate>> = OnceLock::new();

/// Installs the process's commit gate. Called by the root crate with its
/// usage sources; the first call wins.
pub fn install_commit_gate(gate: Arc<dyn UsageCommitGate>) -> Result<(), Arc<dyn UsageCommitGate>> {
    COMMIT_GATE.set(gate)
}

fn commit_gate() -> Option<&'static dyn UsageCommitGate> {
    COMMIT_GATE.get().map(|gate| &**gate)
}

/// Taken when a read of an extension's source starts, checked when its
/// answer is folded in ([`commit_read`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadTicket {
    /// No commit gate (no extensions host): nothing to check.
    Ungated,
    /// The activation that was asked.
    Asked(ActivationRef),
    /// The extension was not active when the read started: its answer
    /// cannot count.
    Inactive,
}

/// The ticket for a read of `instance`'s source starting now.
pub fn read_ticket(instance: &InstanceId) -> ReadTicket {
    read_ticket_with(commit_gate(), instance)
}

/// Runs `apply` (folding an answer in) only if the ticket's activation is
/// still current; whether it ran.
pub fn commit_read(ticket: &ReadTicket, apply: Box<dyn FnOnce() + '_>) -> bool {
    commit_read_with(commit_gate(), ticket, apply)
}

pub(crate) fn read_ticket_with(
    gate: Option<&dyn UsageCommitGate>,
    instance: &InstanceId,
) -> ReadTicket {
    match gate {
        None => ReadTicket::Ungated,
        Some(gate) => match gate.activation(instance) {
            Some(activation) => ReadTicket::Asked(activation),
            None => ReadTicket::Inactive,
        },
    }
}

pub(crate) fn commit_read_with(
    gate: Option<&dyn UsageCommitGate>,
    ticket: &ReadTicket,
    apply: Box<dyn FnOnce() + '_>,
) -> bool {
    match (gate, ticket) {
        (_, ReadTicket::Ungated) | (None, _) => {
            apply();
            true
        }
        (Some(_), ReadTicket::Inactive) => false,
        (Some(gate), ReadTicket::Asked(activation)) => gate.commit(activation, apply),
    }
}

/// Every account of `report`, in its order. An account id listed again is
/// dropped (its report id would repeat).
pub fn accounts_of(report: UsageReportResult) -> Vec<ExtensionAccount> {
    let mut seen: HashSet<String> = HashSet::new();
    report
        .accounts
        .into_iter()
        .filter(|account| seen.insert(account.id.clone()))
        .map(account_of)
        .collect()
}

fn account_of(account: ExtensionUsageAccount) -> ExtensionAccount {
    ExtensionAccount {
        id: account.id,
        label: non_empty(account.label),
        plan: account.plan.and_then(non_empty),
        figures: UsageFigures {
            windows: account.windows.into_iter().map(window_of).collect(),
            balances: account.balances.into_iter().map(balance_of).collect(),
            reset_credits: None,
        },
    }
}

fn non_empty(text: String) -> Option<String> {
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

/// A window as the page draws it. `Other`, so the page shows the
/// extension's label as it is rather than its own name for a kind.
pub fn window_of(window: ExtensionUsageWindow) -> UsageWindow {
    UsageWindow {
        id: format!("{FIGURE_ID_PREFIX}{}", window.id),
        kind: WindowKind::Other,
        label: window.label,
        scope_label: None,
        // Already checked to be 0–100; NaN cannot pass that check.
        used_percent: clamp_percent(window.used_percent),
        resets_at: window
            .resets_at
            .and_then(DateTime::<Utc>::from_timestamp_millis),
        duration_mins: window.duration_mins,
        model_scope: Vec::new(),
    }
}

/// A balance as the page draws it: `credits` (any case) is credits, any
/// other unit a currency code (upper-cased). A number that is not finite is
/// left out.
pub fn balance_of(balance: ExtensionUsageBalance) -> UsageBalance {
    let finite = |value: Option<f64>| value.filter(|value| value.is_finite());
    let unit = balance.unit.trim();
    let unit = if unit.eq_ignore_ascii_case("credits") {
        BalanceUnit::Credits
    } else {
        BalanceUnit::Currency(unit.to_uppercase())
    };
    let mut out = UsageBalance::new(
        format!("{FIGURE_ID_PREFIX}{}", balance.id),
        balance.label,
        unit,
    );
    out.used = finite(balance.used);
    out.remaining = finite(balance.remaining);
    out.limit = finite(balance.limit);
    out
}

/// The reports a source's entry shows: one per account of its last
/// successful answer (`base` is the entry's own report; each account's
/// report copies it and takes the account's id, labels and figures, and the
/// entry's state: available, or unavailable with the account's figures as
/// last known), or `base` itself while there is no such answer — not read
/// yet, failed with nothing kept, or an answer with no accounts.
pub fn account_reports(base: &UsageReport, accounts: &[ExtensionAccount]) -> Vec<UsageReport> {
    if accounts.is_empty() || base.state.figures().is_none() {
        return vec![base.clone()];
    }
    accounts
        .iter()
        .map(|account| {
            let mut report = base.clone();
            report.id = account_report_id(&base.id, &account.id);
            report.account_label = account.label.clone();
            report.plan_label = account.plan.clone();
            report.state = match &base.state {
                UsageState::Unavailable { problem, .. } => UsageState::Unavailable {
                    problem: problem.clone(),
                    last: Some(account.figures.clone()),
                },
                _ => UsageState::Available(account.figures.clone()),
            };
            report
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage_limits::model::{
        ExtensionUsageOrigin, UsageLimitsSettings, UsageLimitsSnapshot, UsageProblem, UsageSource,
    };
    use crate::usage_limits::service::{
        apply_read, extension_discovered, snapshot_of, sync_entries, test_codex_found, State,
    };
    use codeg_extension::mounts::NoUsageSources;
    use codeg_extension::testing::{instance, FakeUsageSources};
    use codeg_extension::{ExtError, LocalizedText};

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + secs, 0).unwrap()
    }

    fn source(instance_id: &str, id: &str, title: &str) -> ExtensionUsageSourceRef {
        ExtensionUsageSourceRef {
            instance: instance(instance_id),
            id: id.into(),
            title: LocalizedText::new([("en", title)]).unwrap(),
        }
    }

    fn weekly(used: f64) -> ExtensionUsageWindow {
        ExtensionUsageWindow {
            id: "weekly".into(),
            label: "Weekly".into(),
            used_percent: used,
            resets_at: Some(at(3600).timestamp_millis()),
            duration_mins: Some(7 * 24 * 60),
        }
    }

    fn credits(remaining: f64) -> ExtensionUsageBalance {
        ExtensionUsageBalance {
            id: "credits".into(),
            label: "Credits".into(),
            unit: "credits".into(),
            used: None,
            remaining: Some(remaining),
            limit: Some(500.0),
        }
    }

    fn account(id: &str, used: f64) -> ExtensionUsageAccount {
        ExtensionUsageAccount {
            id: id.into(),
            label: format!("{id}@acme.test"),
            plan: Some("Team".into()),
            windows: vec![weekly(used)],
            balances: vec![credits(120.0)],
        }
    }

    /// One read of `source` from `sources`, folded into its entry the way
    /// the service's refresh does.
    async fn read_into(
        state: &mut State,
        sources: &dyn ExtensionUsageSources,
        source: &ExtensionUsageSourceRef,
        now: DateTime<Utc>,
    ) {
        let result = fetch_from(sources, source).await;
        let (attempt, accounts) = read_of(source, result).expect("not stale");
        let id = source_report_id(&source.instance, &source.id);
        let entry = state.entries.get_mut(&id).expect("listed");
        apply_read(
            entry,
            attempt,
            accounts,
            &UsageLimitsSettings::default(),
            now,
        );
    }

    fn snapshot(state: &mut State) -> UsageLimitsSnapshot {
        snapshot_of(state)
    }

    #[tokio::test]
    async fn extension_usage_sources_become_reports_in_the_snapshot() {
        let fake = FakeUsageSources::new();
        let acme = source("acme.usage", "acme", "Acme AI");
        fake.add(
            acme.clone(),
            Ok(UsageReportResult {
                accounts: vec![account("team", 42.0)],
            }),
        );
        let mut state = State::default();
        sync_entries(
            &mut state,
            extension_discovered(extension_sources_from(&*fake)),
        );

        // Listed before any read: the source's own report, not read yet.
        let before = snapshot(&mut state);
        assert_eq!(before.reports.len(), 1);
        let listed = &before.reports[0];
        assert_eq!(listed.id, "ext:acme.usage:acme");
        assert_eq!(listed.source, UsageSource::Extension);
        assert_eq!(listed.provider_name.as_deref(), Some("Acme AI"));
        assert_eq!(listed.state, UsageState::NotFetched);
        assert!(listed.agents.is_empty());

        read_into(&mut state, &*fake, &acme, at(0)).await;
        let after = snapshot(&mut state);
        assert_eq!(after.reports.len(), 1);
        let report = &after.reports[0];
        assert_eq!(report.id, "ext:acme.usage:acme#team");
        assert_eq!(report.source, UsageSource::Extension);
        assert_eq!(
            report.extension,
            Some(ExtensionUsageOrigin {
                instance: "acme.usage".into(),
                source: "acme".into(),
            })
        );
        assert_eq!(report.account_label.as_deref(), Some("team@acme.test"));
        assert_eq!(report.plan_label.as_deref(), Some("Team"));
        assert_eq!(report.succeeded_at, Some(at(0)));
        let figures = match &report.state {
            UsageState::Available(figures) => figures,
            other => panic!("{other:?}"),
        };
        assert_eq!(figures.windows.len(), 1);
        let window = &figures.windows[0];
        assert_eq!(window.id, "ext:weekly");
        assert_eq!(window.kind, WindowKind::Other);
        assert_eq!(window.label, "Weekly");
        assert_eq!(window.used_percent, 42.0);
        assert_eq!(window.resets_at, Some(at(3600)));
        assert_eq!(window.duration_mins, Some(7 * 24 * 60));
        assert_eq!(figures.balances.len(), 1);
        let balance = &figures.balances[0];
        assert_eq!(balance.id, "ext:credits");
        assert_eq!(balance.unit, BalanceUnit::Credits);
        assert_eq!(balance.remaining, Some(120.0));
        assert_eq!(balance.limit, Some(500.0));
        assert_eq!(figures.reset_credits, None);
    }

    #[tokio::test]
    async fn extension_usage_source_failure_is_an_unavailable_report() {
        let fake = FakeUsageSources::new();
        let down = source("acme.usage", "acme", "Acme AI");
        fake.add(down.clone(), Err(ExtError::unavailable("acme is down")));
        let mut state = State::default();
        let mut found = vec![test_codex_found()];
        found.extend(extension_discovered(extension_sources_from(&*fake)));
        sync_entries(&mut state, found);

        read_into(&mut state, &*fake, &down, at(0)).await;
        let snap = snapshot(&mut state);
        assert_eq!(snap.reports.len(), 2);
        let report = snap
            .reports
            .iter()
            .find(|report| report.id == "ext:acme.usage:acme")
            .expect("the source's report");
        match &report.state {
            UsageState::Unavailable {
                problem: UsageProblem::Failed { message },
                last: None,
            } => assert_eq!(message, "acme is down"),
            other => panic!("{other:?}"),
        }
        // Its own wait: the schedule's, not an endpoint's.
        assert_eq!(report.retry_at, Some(at(30)));
        // The built-in report is as it was: listed, not read.
        let codex = snap
            .reports
            .iter()
            .find(|report| report.source == UsageSource::Codex)
            .expect("the built-in report");
        assert_eq!(codex.state, UsageState::NotFetched);
        assert_eq!(codex.extension, None);

        // A source that answered once keeps its accounts as last known when
        // a later read fails.
        let flaky = FakeUsageSources::new();
        let acme = source("acme.usage", "acme", "Acme AI");
        flaky.add(
            acme.clone(),
            Ok(UsageReportResult {
                accounts: vec![account("team", 42.0)],
            }),
        );
        read_into(&mut state, &*flaky, &acme, at(100)).await;
        read_into(&mut state, &*fake, &down, at(800)).await;
        let snap = snapshot(&mut state);
        let report = snap
            .reports
            .iter()
            .find(|report| report.id == "ext:acme.usage:acme#team")
            .expect("the account's report");
        match &report.state {
            UsageState::Unavailable {
                problem: UsageProblem::Failed { message },
                last: Some(last),
            } => {
                assert_eq!(message, "acme is down");
                assert_eq!(last.windows[0].used_percent, 42.0);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn extension_usage_sources_vanish_when_extensions_are_off() {
        let codex_only = |state: &mut State| {
            let mut snap = snapshot(state);
            snap.revision = 0;
            snap.generation = String::new();
            snap
        };
        // Nothing installed (or the switch off): no sources at all.
        assert!(extension_sources_from(&NoUsageSources).is_empty());
        assert!(extension_discovered(extension_sources_from(&NoUsageSources)).is_empty());

        let mut before = State::default();
        sync_entries(&mut before, vec![test_codex_found()]);
        let mut with_none = State::default();
        let mut found = vec![test_codex_found()];
        found.extend(extension_discovered(extension_sources_from(
            &*FakeUsageSources::new(),
        )));
        sync_entries(&mut with_none, found);
        // The snapshot is what it was before phase two, written the same.
        let plain = codex_only(&mut before);
        let none = codex_only(&mut with_none);
        assert_eq!(plain, none);
        let json = serde_json::to_value(&none).unwrap();
        assert!(json["reports"][0].get("extension").is_none());

        // Listed while on, then the switch goes off: the report leaves the
        // next snapshot.
        let fake = FakeUsageSources::new();
        fake.add(
            source("acme.usage", "acme", "Acme AI"),
            Ok(UsageReportResult::default()),
        );
        let mut state = State::default();
        let mut found = vec![test_codex_found()];
        found.extend(extension_discovered(extension_sources_from(&*fake)));
        sync_entries(&mut state, found);
        assert_eq!(snapshot(&mut state).reports.len(), 2);
        sync_entries(&mut state, vec![test_codex_found()]);
        let after = snapshot(&mut state);
        assert_eq!(after.reports.len(), 1);
        assert_eq!(after.reports[0].source, UsageSource::Codex);
    }

    #[test]
    fn extension_usage_balances_map_units_and_drop_numbers_that_are_not_finite() {
        let usd = balance_of(ExtensionUsageBalance {
            id: "spend".into(),
            label: "Spent".into(),
            unit: " usd ".into(),
            used: Some(12.5),
            remaining: Some(f64::NAN),
            limit: Some(f64::INFINITY),
        });
        assert_eq!(usd.unit, BalanceUnit::Currency("USD".into()));
        assert_eq!(usd.used, Some(12.5));
        assert_eq!(usd.remaining, None);
        assert_eq!(usd.limit, None);
        assert_eq!(usd.topped_up, None);
        assert_eq!(usd.granted, None);
        let any_case = balance_of(ExtensionUsageBalance {
            unit: "Credits".into(),
            ..credits(1.0)
        });
        assert_eq!(any_case.unit, BalanceUnit::Credits);

        let window = window_of(ExtensionUsageWindow {
            resets_at: Some(1_800_000_000_123),
            ..weekly(10.0)
        });
        assert_eq!(
            window.resets_at.map(|at| at.timestamp_millis()),
            Some(1_800_000_000_123)
        );
        let unset = window_of(ExtensionUsageWindow {
            resets_at: None,
            duration_mins: None,
            ..weekly(10.0)
        });
        assert_eq!(unset.resets_at, None);
        assert_eq!(unset.duration_mins, None);
    }

    #[tokio::test]
    async fn extension_usage_accounts_expand_and_their_ids_find_the_source() {
        let fake = FakeUsageSources::new();
        let acme = source("dev:acme.usage", "acme", "Acme AI");
        fake.add(
            acme.clone(),
            Ok(UsageReportResult {
                accounts: vec![
                    account("alice", 10.0),
                    account("bob", 20.0),
                    // The same id again: dropped.
                    account("alice", 90.0),
                ],
            }),
        );
        let mut state = State::default();
        sync_entries(
            &mut state,
            extension_discovered(extension_sources_from(&*fake)),
        );
        read_into(&mut state, &*fake, &acme, at(0)).await;
        let snap = snapshot(&mut state);
        let ids: Vec<&str> = snap.reports.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "ext:dev:acme.usage:acme#alice",
                "ext:dev:acme.usage:acme#bob"
            ]
        );
        assert_eq!(
            snap.reports[0].state.figures().unwrap().windows[0].used_percent,
            10.0
        );
        // A refresh of one account's report reads its source's entry.
        for id in &ids {
            assert_eq!(entry_id_of(id), "ext:dev:acme.usage:acme");
            assert!(state.entries.contains_key(entry_id_of(id)));
        }
        assert_eq!(
            entry_id_of("ext:dev:acme.usage:acme"),
            "ext:dev:acme.usage:acme"
        );
        assert_eq!(
            entry_id_of("claude:0123456789abcdef"),
            "claude:0123456789abcdef"
        );

        // An answer with no accounts: the source's own report again.
        let empty = FakeUsageSources::new();
        empty.add(acme.clone(), Ok(UsageReportResult::default()));
        read_into(&mut state, &*empty, &acme, at(100)).await;
        let snap = snapshot(&mut state);
        assert_eq!(snap.reports.len(), 1);
        assert_eq!(snap.reports[0].id, "ext:dev:acme.usage:acme");
        assert!(matches!(snap.reports[0].state, UsageState::Available(_)));
    }

    /// A commit gate over a fixed "current" activation per instance.
    struct FakeGate {
        current: std::sync::Mutex<Option<ActivationRef>>,
    }

    impl UsageCommitGate for FakeGate {
        fn activation(&self, instance: &InstanceId) -> Option<ActivationRef> {
            self.current
                .lock()
                .unwrap()
                .clone()
                .filter(|current| &current.instance == instance)
        }

        fn commit(&self, activation: &ActivationRef, apply: Box<dyn FnOnce() + '_>) -> bool {
            if self.current.lock().unwrap().as_ref() != Some(activation) {
                return false;
            }
            apply();
            true
        }
    }

    #[test]
    fn extension_usage_late_answers_are_dropped() {
        // `conflict` from the injection point: stale, neither figures nor a
        // failure. Any other error is the source's failure.
        let acme = source("acme.usage", "acme", "Acme AI");
        assert!(read_of(
            &acme,
            Err(ExtError::conflict(
                "the extension changed while it answered"
            ))
        )
        .is_none());
        assert!(read_of(&acme, Err(ExtError::timeout("slow"))).is_some());

        let a1 = codeg_extension::testing::activation("acme.usage", "a1");
        let gate = FakeGate {
            current: std::sync::Mutex::new(Some(a1.clone())),
        };
        let gated: &dyn UsageCommitGate = &gate;
        let ran = std::cell::Cell::new(0);
        let count = || ran.set(ran.get() + 1);

        // No host: answers count as they come.
        let ungated = read_ticket_with(None, &acme.instance);
        assert_eq!(ungated, ReadTicket::Ungated);
        assert!(commit_read_with(None, &ungated, Box::new(count)));
        // Asked a1, a1 still current: counts.
        let ticket = read_ticket_with(Some(gated), &acme.instance);
        assert_eq!(ticket, ReadTicket::Asked(a1.clone()));
        assert!(commit_read_with(Some(gated), &ticket, Box::new(count)));
        // Reloaded (a2) or disabled before the answer is folded in: dropped.
        *gate.current.lock().unwrap() =
            Some(codeg_extension::testing::activation("acme.usage", "a2"));
        assert!(!commit_read_with(Some(gated), &ticket, Box::new(count)));
        *gate.current.lock().unwrap() = None;
        assert!(!commit_read_with(Some(gated), &ticket, Box::new(count)));
        // Not active when the read started: never counts.
        let inactive = read_ticket_with(Some(gated), &acme.instance);
        assert_eq!(inactive, ReadTicket::Inactive);
        assert!(!commit_read_with(Some(gated), &inactive, Box::new(count)));
        assert_eq!(ran.get(), 2);
    }
}
