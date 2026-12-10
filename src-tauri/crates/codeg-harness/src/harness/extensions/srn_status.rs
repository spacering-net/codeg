//! What SRN says of the official extensions (extensions plan §10.3; plan
//! deltas D30). Stream I0.
//!
//! Only official installs are asked about; self-installed extensions are
//! never matched against SRN by id. The Harness update check
//! (`harness/updates`) asks `/resolve` about [`official_items`] together
//! with the other categories and keeps the answers in its cache
//! (`updates.json`); [`announce`] then tells the interface which rows the
//! new answers are about, and [`of`] reads what the kept answer says of a
//! row ([`SrnStatus`]).
//!
//! It is only shown. Nothing here stops, suspends or refuses an extension:
//! one the user installed runs whatever SRN says of it, and whether or not
//! SRN can be reached.

use std::sync::Arc;

use codeg_extension::contrib::{InstallsChanged, INSTALLS_CHANGED_EVENT};
use codeg_extension::ids::{ExtensionId, InstanceId};
use codeg_extension::install::{InstallChannel, InstallRecord, ResolvedSource, SrnStatus};

use crate::harness::types::{Installed, ItemStatus, Resolved, VersionStatus};
use crate::harness::updates::{self, Answer};
use crate::web::event_bridge::emit_event;

use super::{store, ExtensionsCtx, InstallError};

/// One `/resolve` answer and what it was asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct SrnAnswer {
    /// The item id and revision asked about.
    pub asked: Installed,
    /// SRN's answer.
    pub resolved: Resolved,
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
pub async fn official_items(ctx: &Arc<ExtensionsCtx>) -> Result<Vec<Installed>, InstallError> {
    let records = store::load_records(ctx).await?;
    Ok(records
        .extensions
        .values()
        .filter_map(srn_item)
        .map(|(id, revision)| Installed { id, revision })
        .collect())
}

/// Whether `answer` is about `record` as it is now: official channel, same
/// SRN item id, same revision.
fn answer_applies(record: &InstallRecord, answer: &SrnAnswer) -> bool {
    srn_item(record).is_some_and(|(item_id, revision)| {
        item_id == answer.asked.id && revision == answer.asked.revision
    })
}

/// After a check that got answers (already kept by the update check): the
/// rows they are about are announced, so the interface reads their status
/// again. An answer about an install replaced or updated since is about no
/// row. No lock.
pub async fn announce(ctx: &Arc<ExtensionsCtx>, answers: &[SrnAnswer]) -> Result<(), InstallError> {
    let records = store::load_records(ctx).await?;
    for record in records.extensions.values() {
        if answers.iter().any(|answer| answer_applies(record, answer)) {
            announce_row(ctx, &record.id);
        }
    }
    Ok(())
}

/// Tells the interface that what a check says of the installed `id`
/// changed, so it reads the row again. Only the event: nothing is
/// committed, so the update check is not kicked again (unlike
/// `transition::announce`).
pub(super) fn announce_row(ctx: &ExtensionsCtx, id: &ExtensionId) {
    emit_event(
        &ctx.emitter,
        INSTALLS_CHANGED_EVENT,
        InstallsChanged {
            instance: Some(InstanceId::installed(id.clone())),
        },
    );
}

/// The answers the update check kept (`harness/updates/store.rs`); none
/// while the catalog is switched off (`CODEG_HARNESS=off`: nothing is asked,
/// so nothing kept is current). Blocking.
pub(super) fn kept_answers(ctx: &ExtensionsCtx) -> Vec<Answer> {
    if !(ctx.harness)().enabled() {
        return Vec::new();
    }
    updates::store::load(&updates::store::path_in(&ctx.data_dir)).answers
}

/// What SRN last said of `record`'s installed revision, from the answers
/// the update check kept (`kept`); `None` for a record that is not an
/// official install. Only what an answer says plainly counts, the most
/// pressing first; anything unclear reads as `ok`.
pub fn of(record: &InstallRecord, kept: &[Answer]) -> Option<SrnStatus> {
    let (item_id, revision) = srn_item(record)?;
    let Some(answer) = kept
        .iter()
        .find(|answer| answer.id == item_id && answer.revision == revision)
    else {
        return Some(SrnStatus::NotChecked);
    };
    if matches!(
        answer.status,
        ItemStatus::Unavailable | ItemStatus::Retired | ItemStatus::Removed
    ) {
        return Some(SrnStatus::ItemUnavailable);
    }
    if matches!(
        answer.version_status,
        Some(VersionStatus::Yanked | VersionStatus::Blocked)
    ) {
        return Some(SrnStatus::RevisionWithdrawn);
    }
    if let Some(extension) = &answer.extension {
        if record.grants.is_code() && !extension.approved {
            return Some(SrnStatus::ApprovalWithdrawn);
        }
        if extension
            .consent_sha256
            .as_ref()
            .is_some_and(|consent| *consent != record.consent_sha256)
        {
            return Some(SrnStatus::ConsentMismatch);
        }
    }
    if let Some(id) = &answer.advisory_id {
        return Some(SrnStatus::Advisory { id: id.clone() });
    }
    Some(SrnStatus::Ok)
}

#[cfg(test)]
mod tests {
    use codeg_extension::ids::ConsentSha256;
    use codeg_extension::testing::install::{code_manifest_json, minimal_manifest_json};
    use serde_json::{json, Value};

    use super::super::transition::test_kit::{instance, resolved, vouching, Kit};
    use super::super::view;
    use super::*;
    use crate::harness::test_support::{drain, DEFAULT_ITEM_ID};
    use crate::harness::updates::store::Outcome;
    use crate::harness::updates::ExtensionUpdates;

    fn asked(revision: u64) -> Installed {
        Installed {
            id: DEFAULT_ITEM_ID.to_owned(),
            revision,
        }
    }

    /// What the update check keeps of `value` asked about `revision`.
    fn kept(revision: u64, value: Value) -> Answer {
        Answer::of(&asked(revision), resolved(value))
    }

    /// An official code extension at revision 3.
    fn official(kit: &Kit) -> InstallRecord {
        let dir = kit.package(
            "board",
            &code_manifest_json("acme.board"),
            &[("dist/index.js", b"x".as_slice())],
        );
        kit.install_official(&dir, DEFAULT_ITEM_ID, 3)
    }

    #[tokio::test]
    async fn srn_status_reads_what_the_answer_says_plainly() {
        let kit = Kit::new().await;
        let record = official(&kit);
        let consent = record.consent_sha256.clone();
        let other = ConsentSha256::new("f".repeat(64)).expect("hex");
        let advisory = json!({ "status": "public",
            "installed": { "revision": 3, "status": "ok",
                "extension": { "consentSha256": consent.as_str(), "approved": true } },
            "advisories": [{ "id": "adv-1", "severity": "high", "action": "disable",
                "revisions": [3], "publishedAt": "2026-12-01T00:00:00Z" }] });
        let cases = [
            (vouching(3, &consent, true), SrnStatus::Ok),
            (json!({ "status": "retired" }), SrnStatus::ItemUnavailable),
            (json!({ "status": "removed" }), SrnStatus::ItemUnavailable),
            (
                json!({ "status": "public", "installed": { "revision": 3, "status": "yanked" } }),
                SrnStatus::RevisionWithdrawn,
            ),
            (vouching(3, &consent, false), SrnStatus::ApprovalWithdrawn),
            (vouching(3, &other, true), SrnStatus::ConsentMismatch),
            (
                advisory,
                SrnStatus::Advisory {
                    id: "adv-1".to_owned(),
                },
            ),
            // Unclear: nothing plainly said.
            (json!({ "status": "archived" }), SrnStatus::Ok),
            (
                json!({ "status": "public", "installed": { "revision": 3, "status": "ok" } }),
                SrnStatus::Ok,
            ),
        ];
        for (value, expected) in cases {
            let label = value.to_string();
            assert_eq!(of(&record, &[kept(3, value)]), Some(expected), "{label}");
        }
        // No answer about the installed revision yet.
        assert_eq!(of(&record, &[]), Some(SrnStatus::NotChecked));
        assert_eq!(
            of(&record, &[kept(2, json!({ "status": "removed" }))]),
            Some(SrnStatus::NotChecked)
        );
    }

    #[tokio::test]
    async fn srn_status_self_installed_has_none() {
        let kit = Kit::new().await;
        kit.install_manifest("board", &minimal_manifest_json("acme.board"), &[])
            .await;
        let record = kit.record("acme.board");
        assert_eq!(
            of(&record, &[kept(1, json!({ "status": "removed" }))]),
            None
        );
        assert!(official_items(&kit.ctx).await.expect("items").is_empty());
    }

    // An update check that hears the revision was yanked stops nothing: the
    // row shows it, the extension keeps running and starts again.
    #[tokio::test]
    async fn srn_status_yanked_is_shown_and_stops_nothing() {
        let kit = Kit::new().await;
        official(&kit);
        let board = instance("acme.board");
        kit.installer.restart(&board).await.expect("start");
        let starts = kit.starts("acme.board");
        let revokes = kit.revokes("acme.board").len();
        let before = kit.record("acme.board");
        let mut events = kit.events.subscribe();

        let yanked =
            json!({ "status": "public", "installed": { "revision": 3, "status": "yanked" } });
        updates::store::record(
            &updates::store::path_in(&kit.ctx.data_dir),
            chrono::Utc::now(),
            Outcome::Answered(vec![kept(3, yanked.clone())]),
        );
        kit.installer
            .apply_answers(vec![SrnAnswer {
                asked: asked(3),
                resolved: resolved(yanked),
            }])
            .await;

        assert!(drain(&mut events)
            .iter()
            .any(|(channel, payload)| channel == INSTALLS_CHANGED_EVENT
                && payload["instance"] == json!("acme.board")));
        assert_eq!(kit.record("acme.board"), before, "the record is unchanged");
        assert_eq!(
            kit.revokes("acme.board").len(),
            revokes,
            "nothing was stopped"
        );
        let row = view::list_item(&kit.ctx, &board).await.expect("row");
        assert_eq!(row.srn_status, Some(SrnStatus::RevisionWithdrawn));
        assert_eq!(row.approved, Some(true));
        kit.installer.restart(&board).await.expect("restart");
        assert_eq!(kit.starts("acme.board"), starts + 1, "still starts");
    }
}
