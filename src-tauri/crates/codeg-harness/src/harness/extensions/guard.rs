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

use std::sync::Arc;

use codeg_extension::ids::ExtensionId;
use codeg_extension::install::{InstallRecord, SuspensionReason};
use codeg_extension::ExtError;

use crate::harness::types::{Installed, Resolved};

use super::{ExtensionsCtx, InstallError};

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

/// The official installs to ask about: `(SRN item id, revision)` of every
/// official record (from its `ResolvedSource::Srn`). No lock.
pub async fn official_items(ctx: &Arc<ExtensionsCtx>) -> Result<Vec<Installed>, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = ctx;
    Err(ExtError::not_implemented("I0").into())
}

/// Whether `answer` is about `record` as it is now: official channel, same
/// SRN item id, same revision.
pub fn answer_applies(record: &InstallRecord, answer: &SrnAnswer) -> bool {
    // NOT_IMPLEMENTED(I0)
    let _ = (record, answer);
    false
}

/// The suspension `answer` plainly asks for, if any (see the module docs);
/// `None` for anything unclear.
pub fn reason_for(record: &InstallRecord, answer: &SrnAnswer) -> Option<SuspensionReason> {
    // NOT_IMPLEMENTED(I0)
    let _ = (record, answer);
    None
}

/// Applies `answers` (see `ExtensionInstaller::apply_srn_answers`).
pub async fn enforce(
    ctx: &Arc<ExtensionsCtx>,
    answers: &[SrnAnswer],
) -> Result<Vec<GuardAction>, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, answers);
    Err(ExtError::not_implemented("I0").into())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn guard_suspended_extension_process_is_ended() {
        // §11.10 guard: an official install answered `retired`: the record
        // gets the Suspend intent then `suspension`, FakeLifecycle
        // revoke_and_drain is called with reason Suspended, and startup does
        // not start it again.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn guard_withdrawn_approval_suspends() {
        // `installed.extension.approved: false` for a code extension:
        // Suspended(ApprovalWithdrawn).
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn guard_self_installed_ignore_srn_advisories() {
        // §11.10 guard "自行安装的扩展不受 SRN advisories 影响": a
        // self-installed record with the same id as a suspended SRN item is
        // never in official_items and enforce leaves it alone.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn guard_late_answer_for_replaced_install_is_dropped() {
        // Ask for (item, r3); meanwhile the source is replaced by npm (or
        // updated to r4); the r3 answer saying `removed` yields Stale and
        // changes nothing.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn guard_unclear_answers_change_nothing() {
        // `status: "archived"` (Unknown), no revision, no extension part:
        // no action, no lock taken.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn guard_is_idempotent_and_never_enables() {
        // The same suspending answer twice: one action; an answer saying
        // everything is fine for a suspended record: still suspended.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn guard_writes_the_intent_before_draining() {
        // At the moment FakeLifecycle.revoke_and_drain runs, records.json
        // already carries the Suspend intent.
    }
}
