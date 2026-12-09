//! The guard of official extensions (extensions plan §10.3 "guard", v2.2
//! §6.5; `harness/plugins/guard.rs` is the model). Stream I0.
//!
//! Only official installs are guarded; self-installed extensions are never
//! matched against SRN by id. The update check (`harness/updates`, D30)
//! asks `/resolve` about [`official_items`] together with the other
//! categories and hands the answers to [`enforce`].
//!
//! Rules kept from the plugins guard:
//!
//! - suspend only when an answer says so plainly ([`reason_for`]): item
//!   retired, removed or unavailable; the installed revision yanked or
//!   blocked; `VersionState.extension.approved` went false for a code
//!   extension (approval withdrawn); an advisory asks to disable or remove
//!   the revision. `Unknown` values, a missing revision, a missing
//!   `extension` part: do nothing. It only switches off, never on.
//! - read the records without the lock to find candidates; take
//!   `extensions.lock` only when there is one, re-read under it, and apply
//!   an answer only when the record is still official with the same SRN
//!   item id and revision the answer was asked for (a late answer about a
//!   replaced or updated install is dropped);
//! - write the `Suspend` stop intent (with the `suspension`) before taking
//!   switch ownership over and draining the activation; idempotent for an
//!   already suspended record;
//! - events after the lock is released.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use codeg_extension::ids::{ExtensionId, InstanceId};
use codeg_extension::install::{
    now_ms, InstallChannel, InstallRecord, ResolvedSource, StopIntent, Suspension, SuspensionReason,
};
use codeg_extension::runtime::RevokeReason;

use crate::harness::types::{Installed, ItemStatus, Resolved, VersionStatus};

use super::eligibility::Ineligible;
use super::transition::{self, hold, SwitchOp};
use super::{store, ExtensionsCtx, InstallError};

/// One `/resolve` answer and what it was asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct SrnAnswer {
    /// The item id and revision asked about.
    pub asked: Installed,
    /// SRN's answer.
    pub resolved: Resolved,
}

/// What the guard did for one extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardAction {
    /// Suspended (intent written, activation drained).
    Suspended {
        /// The extension.
        id: ExtensionId,
        /// Why.
        reason: SuspensionReason,
    },
    /// The answer no longer applied (the install was replaced or updated
    /// since it was asked for) and was dropped.
    Stale {
        /// The extension.
        id: ExtensionId,
    },
}

/// The SRN item id and revision an official record was installed from.
pub(super) fn srn_item(record: &InstallRecord) -> Option<(String, u64)> {
    if record.channel() != InstallChannel::Official {
        return None;
    }
    match &record.source.resolved {
        ResolvedSource::Srn {
            item_id, revision, ..
        } => Some((item_id.clone(), *revision)),
        _ => None,
    }
}

/// The official installs to ask about: `(SRN item id, revision)` of every
/// official record (from its `ResolvedSource::Srn`). No lock.
///
/// Remembers which extension each item is (in `ctx.updates`), so a late
/// answer about an item whose install was replaced can still be reported
/// as stale.
pub async fn official_items(ctx: &Arc<ExtensionsCtx>) -> Result<Vec<Installed>, InstallError> {
    let records = store::load_records(ctx).await?;
    let mut items = Vec::new();
    let mut known = BTreeMap::new();
    for (id, record) in &records.extensions {
        if let Some((item_id, revision)) = srn_item(record) {
            known.insert(item_id.clone(), id.clone());
            items.push(Installed {
                id: item_id,
                revision,
            });
        }
    }
    hold(&ctx.updates.official).extend(known);
    Ok(items)
}

/// Whether `answer` is about `record` as it is now: official channel, same
/// SRN item id, same revision.
pub fn answer_applies(record: &InstallRecord, answer: &SrnAnswer) -> bool {
    srn_item(record).is_some_and(|(item_id, revision)| {
        item_id == answer.asked.id && revision == answer.asked.revision
    })
}

/// The suspension `answer` plainly asks for, if any (see the module docs);
/// `None` for anything unclear.
pub fn reason_for(record: &InstallRecord, answer: &SrnAnswer) -> Option<SuspensionReason> {
    let resolved: &Resolved = &answer.resolved;
    match resolved.status {
        ItemStatus::Unavailable | ItemStatus::Retired | ItemStatus::Removed => {
            return Some(SuspensionReason::ItemUnavailable)
        }
        // never read as anything the catalog said
        ItemStatus::Unknown => return None,
        ItemStatus::Public | ItemStatus::Listed => {}
    }
    if let Some(state) = resolved
        .installed
        .as_ref()
        .filter(|state| state.revision == answer.asked.revision)
    {
        match state.status {
            VersionStatus::Yanked | VersionStatus::Blocked => {
                return Some(SuspensionReason::RevisionWithdrawn)
            }
            VersionStatus::Ok => {
                let withdrawn = state
                    .extension
                    .as_ref()
                    .is_some_and(|extension| !extension.approved);
                if withdrawn && record.grants.is_code() {
                    return Some(SuspensionReason::ApprovalWithdrawn);
                }
            }
            VersionStatus::Unknown => {}
        }
    }
    resolved
        .advisories
        .iter()
        .find(|advisory| advisory.disables(answer.asked.revision))
        .map(|advisory| SuspensionReason::Advisory {
            id: advisory.id.clone(),
        })
}

/// One suspension to carry out.
struct Candidate {
    id: ExtensionId,
    reason: SuspensionReason,
    answer: SrnAnswer,
}

/// Applies `answers` (see `ExtensionInstaller::apply_srn_answers`).
pub async fn enforce(
    ctx: &Arc<ExtensionsCtx>,
    answers: &[SrnAnswer],
) -> Result<Vec<GuardAction>, InstallError> {
    // Candidates first, without the lock: most checks have nothing to do.
    let records = store::load_records(ctx).await?;
    let known: BTreeMap<String, ExtensionId> = hold(&ctx.updates.official).clone();
    let mut actions = Vec::new();
    let mut candidates = Vec::new();
    for answer in answers {
        let record = records
            .extensions
            .values()
            .find(|record| answer_applies(record, answer));
        let Some(record) = record else {
            // Asked about an install that is no longer what was asked
            // (replaced, updated): dropped.
            if let Some(id) = known.get(&answer.asked.id) {
                actions.push(GuardAction::Stale { id: id.clone() });
            }
            continue;
        };
        if record.suspension.is_some() {
            continue;
        }
        if let Some(reason) = reason_for(record, answer) {
            candidates.push(Candidate {
                id: record.id.clone(),
                reason,
                answer: answer.clone(),
            });
        }
    }
    // Every candidate is stopped even when an earlier one's record write
    // failed; the first failure is reported after all of them.
    let mut failure = None;
    for candidate in candidates {
        match suspend(ctx, candidate).await {
            Ok(action) => actions.push(action),
            Err(error) => {
                if failure.is_none() {
                    failure = Some(error);
                }
            }
        }
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(actions),
    }
}

/// How long a suspension whose record write failed waits before trying the
/// write again, and how often it tries.
const PERSIST_RETRY_EVERY: Duration = Duration::from_secs(60);
const PERSIST_RETRIES: u32 = 10;

/// What the first write of a suspension found.
enum FirstWrite {
    /// Written (or the record was already suspended).
    Written,
    /// The answer no longer applies, or an uninstall is pending (it ends
    /// the extension anyway): nothing to do.
    Stale,
}

/// One suspension: under the lock, the record must still be the official
/// install the answer was asked about; the `Suspend` intent is written
/// first, then switch ownership is taken over and the activation drained,
/// then (under the lock again, the answer checked again against the record)
/// the suspension is recorded and the intent cleared.
///
/// A failed intent write does not leave the code running: the activation
/// is revoked and drained all the same (every later activation asks SRN
/// afresh and is refused), and the suspension is written after the drain;
/// when that fails too, the instance shows as suspended, the write is
/// retried in the background and the failure is returned.
async fn suspend(
    ctx: &Arc<ExtensionsCtx>,
    candidate: Candidate,
) -> Result<GuardAction, InstallError> {
    let Candidate { id, reason, answer } = candidate;
    let at_ms = now_ms();
    let target = id.clone();
    let written_intent = StopIntent::Suspend {
        reason: reason.clone(),
        requested_at_ms: at_ms,
    };
    let checked = answer.clone();
    let written = store::update_records(ctx, move |_layout, _guard, records| {
        let Some(record) = records.extensions.get_mut(&target) else {
            return Ok(FirstWrite::Stale);
        };
        if !answer_applies(record, &checked)
            || matches!(record.stop_intent, Some(StopIntent::Uninstall { .. }))
        {
            return Ok(FirstWrite::Stale);
        }
        if record.suspension.is_some() {
            return Ok(FirstWrite::Written);
        }
        // A disable already written keeps the record (it is stopped either
        // way, and its own finish must still find it).
        let existing = record
            .stop_intent
            .as_ref()
            .map_or(0, transition::intent_rank);
        if transition::intent_rank(&written_intent) > existing {
            record.stop_intent = Some(written_intent);
            store::commit_change(record);
        }
        Ok(FirstWrite::Written)
    })
    .await;
    let instance = InstanceId::installed(id.clone());
    let failed = match written {
        Ok(FirstWrite::Stale) => return Ok(GuardAction::Stale { id }),
        Ok(FirstWrite::Written) => None,
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::harness::extensions::guard",
                %id,
                "[extensions] the suspension could not be written yet; stopping it anyway: {error}"
            );
            Some(error)
        }
    };
    transition::announce(ctx, Some(&instance));
    let lease = transition::take_over(ctx, &instance, SwitchOp::Suspend);
    let revoke = match reason {
        SuspensionReason::ApprovalWithdrawn => RevokeReason::ApprovalWithdrawn,
        _ => RevokeReason::Suspended,
    };
    transition::drain_logged(ctx, &lease, revoke).await;
    let suspension = Suspension {
        reason: reason.clone(),
        revision: answer.asked.revision,
        at_ms,
    };
    let recorded = record_suspension(ctx, &id, &answer, &suspension).await;
    drop(lease);
    if let Err(error) = recorded {
        transition::set_blocked(
            ctx,
            &instance,
            Some(Ineligible::Suspended {
                reason: reason.clone(),
            }),
        );
        spawn_persist_retry(ctx, id.clone(), answer, suspension);
        transition::announce(ctx, Some(&instance));
        return Err(failed.unwrap_or(error));
    }
    transition::announce(ctx, Some(&instance));
    tracing::warn!(
        target: "codeg_lib::harness::extensions::guard",
        %id,
        ?reason,
        "[extensions] SRN no longer vouches for the installed revision: suspended"
    );
    Ok(GuardAction::Suspended { id, reason })
}

/// The last write of a suspension, under the lock: only while the record is
/// still the official install `answer` was asked about (an uninstall and a
/// reinstall, or an update, during the drain make it another one), the
/// suspension is set and a suspension intent cleared.
async fn record_suspension(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
    answer: &SrnAnswer,
    suspension: &Suspension,
) -> Result<(), InstallError> {
    let target = id.clone();
    let answer = answer.clone();
    let suspension = suspension.clone();
    store::update_records(ctx, move |_layout, _guard, records| {
        let Some(record) = records
            .extensions
            .get_mut(&target)
            .filter(|record| answer_applies(record, &answer))
        else {
            return Ok(());
        };
        let before = record.clone();
        if record.suspension.is_none() {
            record.suspension = Some(suspension);
        }
        // Any suspension intent is carried out once the suspension is
        // recorded (this one, or an earlier one kept by the first write);
        // a disable or an uninstall intent stays for its own operation.
        if matches!(record.stop_intent, Some(StopIntent::Suspend { .. })) {
            record.stop_intent = None;
        }
        if *record != before {
            store::commit_change(record);
        }
        Ok(())
    })
    .await
}

/// Tries [`record_suspension`] again every [`PERSIST_RETRY_EVERY`], at most
/// [`PERSIST_RETRIES`] times, until it is written or the installer shuts
/// down (the next update check would find it unsuspended and act again).
fn spawn_persist_retry(
    ctx: &Arc<ExtensionsCtx>,
    id: ExtensionId,
    answer: SrnAnswer,
    suspension: Suspension,
) {
    let ctx = Arc::clone(ctx);
    tokio::spawn(async move {
        for _ in 0..PERSIST_RETRIES {
            tokio::select! {
                _ = ctx.shutdown.cancelled() => return,
                _ = tokio::time::sleep(PERSIST_RETRY_EVERY) => {}
            }
            match record_suspension(&ctx, &id, &answer, &suspension).await {
                Ok(()) => {
                    transition::announce(&ctx, Some(&InstanceId::installed(id.clone())));
                    return;
                }
                Err(error) => tracing::warn!(
                    target: "codeg_lib::harness::extensions::guard",
                    %id,
                    "[extensions] the suspension is still not written: {error}"
                ),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use codeg_extension::install::SourceSpec;
    use codeg_extension::testing::install::{code_manifest_json, minimal_manifest_json};
    use serde_json::{json, Value};

    use super::super::transition::test_kit::{id, resolved, Kit};
    use super::*;
    use crate::harness::test_support::DEFAULT_ITEM_ID;

    fn asked(revision: u64) -> Installed {
        Installed {
            id: DEFAULT_ITEM_ID.to_owned(),
            revision,
        }
    }

    fn answer(revision: u64, value: Value) -> SrnAnswer {
        SrnAnswer {
            asked: asked(revision),
            resolved: resolved(value),
        }
    }

    /// An official code extension at revision 3, running.
    async fn official(kit: &Kit) -> InstallRecord {
        let dir = kit.package(
            "board",
            &code_manifest_json("acme.board"),
            &[("dist/index.js", b"x".as_slice())],
        );
        let record = kit.install_official(&dir, DEFAULT_ITEM_ID, 3);
        official_items(&kit.ctx).await.expect("items");
        record
    }

    fn retired(revision: u64) -> SrnAnswer {
        answer(
            revision,
            json!({ "status": "retired", "installed": { "revision": revision, "status": "ok" } }),
        )
    }

    #[tokio::test]
    async fn guard_suspended_extension_process_is_ended() {
        let kit = Kit::new().await;
        official(&kit).await;
        let actions = enforce(&kit.ctx, &[retired(3)]).await.expect("guard");
        assert_eq!(
            actions,
            [GuardAction::Suspended {
                id: id("acme.board"),
                reason: SuspensionReason::ItemUnavailable,
            }]
        );
        let record = kit.record("acme.board");
        assert!(record.suspension.is_some());
        assert_eq!(record.stop_intent, None);
        assert!(kit
            .revokes("acme.board")
            .iter()
            .any(|(_, reason)| *reason == RevokeReason::Suspended));
        let starts = kit.starts("acme.board");
        kit.installer.startup().await.expect("startup");
        assert_eq!(kit.starts("acme.board"), starts, "not started again");
        kit.installer.shutdown().await;
    }

    #[tokio::test]
    async fn guard_withdrawn_approval_suspends() {
        let kit = Kit::new().await;
        let record = official(&kit).await;
        let withdrawn = answer(
            3,
            json!({ "status": "public", "installed": { "revision": 3, "status": "ok",
                "extension": { "consentSha256": record.consent_sha256.as_str(), "approved": false } } }),
        );
        let actions = enforce(&kit.ctx, &[withdrawn]).await.expect("guard");
        assert_eq!(
            actions,
            [GuardAction::Suspended {
                id: id("acme.board"),
                reason: SuspensionReason::ApprovalWithdrawn,
            }]
        );
        assert!(kit
            .revokes("acme.board")
            .iter()
            .any(|(_, reason)| *reason == RevokeReason::ApprovalWithdrawn));
    }

    #[tokio::test]
    async fn guard_self_installed_ignore_srn_advisories() {
        let kit = Kit::new().await;
        kit.install_manifest("board", &minimal_manifest_json("acme.board"), &[])
            .await;
        assert!(official_items(&kit.ctx).await.expect("items").is_empty());
        let before = kit.record("acme.board");
        let advisory = answer(
            1,
            json!({ "status": "public", "advisories": [{ "id": "adv-1", "severity": "high",
                "action": "disable", "revisions": [], "publishedAt": "2026-12-01T00:00:00Z" }] }),
        );
        let actions = enforce(&kit.ctx, &[retired(1), advisory])
            .await
            .expect("guard");
        assert!(actions.is_empty());
        assert_eq!(kit.record("acme.board"), before);
    }

    #[tokio::test]
    async fn guard_late_answer_for_replaced_install_is_dropped() {
        let kit = Kit::new().await;
        official(&kit).await;
        // Updated to r4 since r3 was asked about.
        store::modify_record(&kit.ctx, &id("acme.board"), |record| {
            if let ResolvedSource::Srn { revision, .. } = &mut record.source.resolved {
                *revision = 4;
            }
            Ok(())
        })
        .await
        .expect("update");
        let removed = answer(3, json!({ "status": "removed" }));
        let actions = enforce(&kit.ctx, &[removed]).await.expect("guard");
        assert_eq!(
            actions,
            [GuardAction::Stale {
                id: id("acme.board")
            }]
        );
        assert!(kit.record("acme.board").suspension.is_none());

        // Replaced by a self-installed source: the answer is dropped too.
        store::modify_record(&kit.ctx, &id("acme.board"), |record| {
            record.source.spec = SourceSpec::Npm {
                package: "@acme/board".to_owned(),
                selector: Default::default(),
            };
            Ok(())
        })
        .await
        .expect("replace");
        let actions = enforce(&kit.ctx, &[retired(4)]).await.expect("guard");
        assert_eq!(
            actions,
            [GuardAction::Stale {
                id: id("acme.board")
            }]
        );
        assert!(kit.record("acme.board").suspension.is_none());
    }

    #[tokio::test]
    async fn guard_unclear_answers_change_nothing() {
        let kit = Kit::new().await;
        let record = official(&kit).await;
        let unclear = [
            answer(3, json!({ "status": "archived" })),
            answer(3, json!({ "status": "public", "installed": null })),
            answer(
                3,
                json!({ "status": "public", "installed": { "revision": 3, "status": "ok" } }),
            ),
            answer(
                3,
                json!({ "status": "public", "installed": { "revision": 3, "status": "superseded" } }),
            ),
        ];
        // Holding the lock: an unclear answer must not even ask for it.
        let held = store::lock(kit.layout(), Duration::from_secs(1))
            .await
            .expect("lock");
        let actions = enforce(&kit.ctx, &unclear).await.expect("guard");
        drop(held);
        assert!(actions.is_empty());
        assert_eq!(kit.record("acme.board"), record);
    }

    #[tokio::test]
    async fn guard_is_idempotent_and_never_enables() {
        let kit = Kit::new().await;
        let record = official(&kit).await;
        assert_eq!(
            enforce(&kit.ctx, &[retired(3)]).await.expect("guard").len(),
            1
        );
        assert!(enforce(&kit.ctx, &[retired(3)])
            .await
            .expect("guard")
            .is_empty());
        let fine = answer(
            3,
            json!({ "status": "public", "installed": { "revision": 3, "status": "ok",
                "extension": { "consentSha256": record.consent_sha256.as_str(), "approved": true } } }),
        );
        assert!(enforce(&kit.ctx, &[fine]).await.expect("guard").is_empty());
        assert!(
            kit.record("acme.board").suspension.is_some(),
            "still suspended"
        );
    }

    #[tokio::test]
    async fn guard_writes_the_intent_before_draining() {
        let kit = Kit::new().await;
        official(&kit).await;
        enforce(&kit.ctx, &[retired(3)]).await.expect("guard");
        assert!(matches!(
            kit.lifecycle.intents().last(),
            Some(Some(StopIntent::Suspend { .. }))
        ));
        assert_eq!(
            kit.revokes("acme.board").last().map(|(_, reason)| *reason),
            Some(RevokeReason::Suspended)
        );
    }
}
