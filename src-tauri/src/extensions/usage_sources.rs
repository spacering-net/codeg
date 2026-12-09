//! The extensions' usage sources (plan §8.5 "额度来源", phase two): the
//! root crate's `codeg_extension::mounts::ExtensionUsageSources`, installed
//! for the usage limits service in `codeg-acp` (`usage_limits/service.rs`
//! asks it for the active sources and their reports).
//!
//! `sources()` lists every active instance's `contributes.usageSources`
//! (empty while the switch is off, or once the host is gone); `report()` is
//! `contrib_request::contrib_request(…, ContribKind::UsageReport, …)` read
//! as `UsageReportResult`.

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use codeg_extension::cli_wire::CallOutcome;
use codeg_extension::gate::InFlightKind;
use codeg_extension::ids::{ActivationRef, InstanceId};
use codeg_extension::mounts::{
    validate_contrib_result, ContribKind, ContribResult, ExtensionUsageSourceRef,
    ExtensionUsageSources, UsageReportResult,
};
use codeg_extension::runtime::{ActivationSet, ActivationSource};
use codeg_extension::{ExtError, ExtErrorCode, ExtResult};
use serde_json::json;

use super::contrib_request::contrib_request;
use super::ExtensionHost;
use crate::commands::experimental::ExtensionsSwitch;
use crate::usage_limits::sources::extensions::{install_commit_gate, UsageCommitGate};

/// The usage sources of the extensions `host` runs. Holds the host weakly:
/// it is installed process-wide and must not keep a stopped host alive.
pub struct ExtensionUsageReports {
    host: Weak<ExtensionHost>,
}

impl ExtensionUsageReports {
    /// The sources of `host`. Also installs them as the usage limits
    /// service's commit gate (first install wins, like the sources), so an
    /// answer is folded in only while the activation that gave it is
    /// current.
    pub fn new(host: &Arc<ExtensionHost>) -> Arc<Self> {
        let reports = Arc::new(Self {
            host: Arc::downgrade(host),
        });
        let _ = install_commit_gate(reports.clone());
        reports
    }
}

impl UsageCommitGate for ExtensionUsageReports {
    fn activation(&self, instance: &InstanceId) -> Option<ActivationRef> {
        let host = self.host.upgrade()?;
        if !host.is_enabled() {
            return None;
        }
        let set = host.activations().current();
        let active = set.get(instance)?;
        Some(active.activation.clone())
    }

    fn commit(&self, activation: &ActivationRef, apply: Box<dyn FnOnce() + '_>) -> bool {
        let Some(host) = self.host.upgrade() else {
            return false;
        };
        // Under the gate's read lock: a revocation either comes before (the
        // commit fails) or waits for `apply` to finish. The switch the same
        // way (`apply_while_on`).
        host.gate()
            .commit(
                std::slice::from_ref(activation),
                InFlightKind::Other("usage-report"),
                |_| apply_while_on(host.switch(), apply),
            )
            .is_ok()
    }
}

#[async_trait]
impl ExtensionUsageSources for ExtensionUsageReports {
    fn sources(&self) -> Vec<ExtensionUsageSourceRef> {
        let Some(host) = self.host.upgrade() else {
            return Vec::new();
        };
        let activations = host.activations();
        listed_sources(host.switch(), activations.as_ref())
    }

    async fn report(&self, source: &ExtensionUsageSourceRef) -> ExtResult<UsageReportResult> {
        // An `Arc`, not a lock: held across the request so the host outlives
        // it.
        let host = self
            .host
            .upgrade()
            .ok_or_else(|| ExtError::unavailable("extensions are not running"))?;
        if !host.is_enabled() {
            return Err(ExtError::unavailable("extensions are switched off"));
        }
        let asked = host
            .activations()
            .current()
            .get(&source.instance)
            .map(|active| active.activation.clone())
            .ok_or_else(|| {
                ExtError::not_found(format!("extension {} is not active", source.instance))
            })?;
        let outcome = contrib_request(
            &host,
            &source.instance,
            ContribKind::UsageReport,
            source.id.clone(),
            Some(json!({})),
        )
        .await?;
        // An answer from an activation that was revoked meanwhile (disabled,
        // reloaded, updated), or that came after the switch went off, is
        // stale: the service drops it (plan §8.5).
        let activations = host.activations();
        if !still_current(host.switch(), activations.as_ref(), &asked) {
            return Err(ExtError::conflict(
                "the extension changed while it answered",
            ));
        }
        usage_result_of(outcome)
    }
}

/// Runs `apply` (folding an answer into the usage limits service) only while
/// `switch` is on, holding it there until `apply` returns: turning extensions
/// off either comes first (`Err`, nothing written) or waits for the write.
/// `apply` only takes the service's own lock; it never asks the switch.
fn apply_while_on(switch: &ExtensionsSwitch, apply: Box<dyn FnOnce() + '_>) -> Result<(), ()> {
    switch.when_on(apply).ok_or(())
}

/// The sources while `switch` is on: those of the activation set now.
fn listed_sources(
    switch: &ExtensionsSwitch,
    activations: &dyn ActivationSource,
) -> Vec<ExtensionUsageSourceRef> {
    if !switch.is_on() {
        return Vec::new();
    }
    usage_source_refs(&activations.current())
}

/// Whether `asked` is still the published activation of its instance, with
/// the switch on.
fn still_current(
    switch: &ExtensionsSwitch,
    activations: &dyn ActivationSource,
    asked: &ActivationRef,
) -> bool {
    switch.is_on() && activations.current().is_current(asked)
}

/// Every `usageSources` declaration of the extensions in `set`, in chain
/// order and declaration order. A revoked activation is not in the set, so
/// its sources are not either.
fn usage_source_refs(set: &ActivationSet) -> Vec<ExtensionUsageSourceRef> {
    let mut refs = Vec::new();
    for active in set.in_chain_order() {
        for declared in &active.manifest.contributes.usage_sources {
            refs.push(ExtensionUsageSourceRef {
                instance: active.instance().clone(),
                id: declared.id.as_str().to_owned(),
                title: declared.title.clone(),
            });
        }
    }
    refs
}

/// A `usageReport` request's outcome as the report: the answer read and
/// checked again against the kind's type and limits (`contrib_request`
/// checked it already; this is the one place the service's data comes
/// from), or the extension's error — its `conflict` as `internal`, since
/// `conflict` from [`ExtensionUsageSources::report`] means "stale, drop it"
/// to the service.
fn usage_result_of(outcome: CallOutcome) -> ExtResult<UsageReportResult> {
    match outcome {
        CallOutcome::Ok { value } => {
            match validate_contrib_result(ContribKind::UsageReport, value)? {
                ContribResult::UsageReport(result) => Ok(result),
                _ => Err(ExtError::internal(
                    "the extension's usageReport answer is not a usage report",
                )),
            }
        }
        CallOutcome::Error { error } if error.code == ExtErrorCode::Conflict => {
            Err(ExtError::internal(error.message))
        }
        CallOutcome::Error { error } => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_extension::manifest::Manifest;
    use codeg_extension::mounts::ExtensionUsageAccount;
    use codeg_extension::testing::{
        activation, active_extension, instance, minimal_manifest, FakeActivationSource,
    };

    /// `acme.usage` declaring the usage sources "acme" and "acme-eu".
    fn manifest_with_usage_sources() -> Arc<Manifest> {
        let value = json!({
            "format": 1,
            "id": "acme.usage",
            "version": "1.0.0",
            "codeg": ">=0.0.0",
            "api": 1,
            "title": { "en": "Acme" },
            "contributes": {
                "usageSources": [
                    { "id": "acme", "title": { "en": "Acme AI", "zh-CN": "Acme 智能" }, "icon": "gauge" },
                    { "id": "acme-eu", "title": { "en": "Acme AI (EU)" } }
                ]
            }
        });
        Arc::new(serde_json::from_value(value).expect("manifest with usage sources"))
    }

    #[test]
    fn usage_sources_list_active_declarations_only_while_enabled() {
        let source = FakeActivationSource::new();
        let usage = activation("acme.usage", "a1");
        source.activate(active_extension(
            usage.clone(),
            manifest_with_usage_sources(),
        ));
        // Another active extension without `usageSources` lists nothing.
        source.activate(active_extension(
            activation("acme.board", "b1"),
            minimal_manifest("acme.board"),
        ));

        let on = ExtensionsSwitch::new(true);
        let listed = listed_sources(&on, &*source);
        let ids: Vec<(String, &str)> = listed
            .iter()
            .map(|s| (s.instance.to_string(), s.id.as_str()))
            .collect();
        assert_eq!(
            ids,
            [
                ("acme.usage".to_owned(), "acme"),
                ("acme.usage".to_owned(), "acme-eu")
            ]
        );
        assert_eq!(listed[0].instance, instance("acme.usage"));
        assert_eq!(listed[0].title.resolve("zh-CN"), "Acme 智能");
        assert_eq!(listed[1].title.resolve("en"), "Acme AI (EU)");

        // The switch off: none, whatever is active.
        let off = ExtensionsSwitch::new(false);
        assert!(listed_sources(&off, &*source).is_empty());

        // Revoked: its sources go with the activation.
        assert!(source.deactivate(&usage.instance).is_some());
        assert!(listed_sources(&on, &*source).is_empty());
    }

    #[test]
    fn usage_sources_report_asks_the_process_and_validates() {
        // The answer the process gave (as `contrib_request` returns it):
        // read as the report.
        let answer = json!({
            "accounts": [{
                "id": "team",
                "label": "team@acme.test",
                "plan": "Team",
                "windows": [{ "id": "weekly", "label": "Weekly", "usedPercent": 42.5, "resetsAt": 1_800_000_000_000_i64 }],
                "balances": [{ "id": "credits", "label": "Credits", "unit": "credits", "remaining": 120 }]
            }]
        });
        let report = usage_result_of(CallOutcome::Ok { value: answer }).expect("a report");
        assert_eq!(
            report.accounts,
            vec![ExtensionUsageAccount {
                id: "team".into(),
                label: "team@acme.test".into(),
                plan: Some("Team".into()),
                windows: vec![codeg_extension::mounts::ExtensionUsageWindow {
                    id: "weekly".into(),
                    label: "Weekly".into(),
                    used_percent: 42.5,
                    resets_at: Some(1_800_000_000_000),
                    duration_mins: None,
                }],
                balances: vec![codeg_extension::mounts::ExtensionUsageBalance {
                    id: "credits".into(),
                    label: "Credits".into(),
                    unit: "credits".into(),
                    used: None,
                    remaining: Some(120.0),
                    limit: None,
                }],
            }]
        );

        // Out of range: the answer is invalid (`internal`).
        let over = json!({
            "accounts": [{
                "id": "team",
                "label": "team",
                "windows": [{ "id": "weekly", "label": "Weekly", "usedPercent": 140 }]
            }]
        });
        let error = usage_result_of(CallOutcome::Ok { value: over }).expect_err("invalid");
        assert_eq!(error.code, ExtErrorCode::InternalError);
        // Not a report at all.
        let error = usage_result_of(CallOutcome::Ok {
            value: json!({ "kind": "insertText", "text": "x" }),
        })
        .expect_err("invalid");
        assert_eq!(error.code, ExtErrorCode::InternalError);

        // The extension's own error comes back as it is.
        let error = usage_result_of(CallOutcome::Error {
            error: ExtError::unavailable("acme is down"),
        })
        .expect_err("the extension's error");
        assert_eq!(error.code, ExtErrorCode::Unavailable);
        assert_eq!(error.message, "acme is down");
    }

    #[test]
    fn usage_sources_commit_writes_only_while_the_switch_is_on() {
        let on = ExtensionsSwitch::new(true);
        let mut written = false;
        assert_eq!(apply_while_on(&on, Box::new(|| written = true)), Ok(()));
        assert!(written);

        let off = ExtensionsSwitch::new(false);
        let mut written = false;
        assert_eq!(apply_while_on(&off, Box::new(|| written = true)), Err(()));
        assert!(!written, "nothing is written once extensions are off");
    }

    #[test]
    fn usage_sources_report_drops_an_answer_from_a_revoked_activation() {
        let source = FakeActivationSource::new();
        let a1 = activation("acme.usage", "a1");
        source.activate(active_extension(a1.clone(), manifest_with_usage_sources()));
        let on = ExtensionsSwitch::new(true);
        assert!(still_current(&on, &*source, &a1));
        assert!(!still_current(&ExtensionsSwitch::new(false), &*source, &a1));
        // Reloaded while it answered: another activation now.
        source.activate(active_extension(
            activation("acme.usage", "a2"),
            manifest_with_usage_sources(),
        ));
        assert!(!still_current(&on, &*source, &a1));
        // Disabled while it answered.
        source.deactivate(&a1.instance);
        assert!(!still_current(&on, &*source, &a1));

        // The extension's own `conflict` is not "stale".
        let error = usage_result_of(CallOutcome::Error {
            error: ExtError::conflict("busy"),
        })
        .expect_err("the extension's error");
        assert_eq!(error.code, ExtErrorCode::InternalError);
        assert_eq!(error.message, "busy");
    }
}
