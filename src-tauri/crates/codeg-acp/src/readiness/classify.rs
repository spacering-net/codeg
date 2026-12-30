//! One snapshot from what is known about an instance: the launch state in
//! the brief's precedence order, its one fix, and the advisories. Pure, so
//! a manifest change re-evaluates every snapshot without probing anything.

use chrono::{DateTime, Duration, Utc};
use codeg_protocol::agent::{
    Advisory, AgentInstanceId, AuthState, BinaryOrigin, BlockReason, InstallState, LaunchState,
    ReadinessFix, ReadinessSnapshot,
};

use crate::agents::catalog::{self, Version};
use crate::agents::manifest::Compat;
use crate::driver::AuthReport;
use crate::models::agent::AgentType;
use crate::runtime_store::{CliOrigin, CliVerdict};

use super::seams::{CompatView, Detected};

/// A credential that expires within this many days shows the
/// `credential_expiring` advisory (Claude's `credential_expires_at`, §16.2).
pub const CREDENTIAL_EXPIRY_WARNING_DAYS: i64 = 3;

/// What is known about one instance.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Known<'a> {
    pub instance: &'a AgentInstanceId,
    /// The kind and (for an added one) the instance are both on.
    pub enabled: bool,
    /// The last detection; `None` before the first one finished.
    pub detected: Option<&'a Detected>,
    /// A detection or probe is running.
    pub checking: bool,
    /// The last sign-in probe; `None` before the first one.
    pub auth: Option<&'a AuthReport>,
    /// An auth failure was reported at launch since the last explicit
    /// refresh or a probe that found the instance signed in.
    pub auth_failed: bool,
    pub install: &'a InstallState,
    /// B4's shared-folder check found a conflict.
    pub shared_conflict: bool,
    /// The user chose the copy (`BinarySettings::is_automatic` is false).
    pub source_chosen: bool,
}

/// The sign-in state readiness shows: a reported failure wins, then the
/// probe's answer; never probed is `unknown`.
pub(crate) fn effective_auth(known: &Known<'_>) -> AuthState {
    if known.auth_failed {
        return AuthState::SignedOut;
    }
    known.auth.map_or(AuthState::Unknown, |report| report.state)
}

/// Whether `version` of `kind` is below the catalog floor. A version that
/// doesn't parse, or a kind without a floor, isn't.
pub(crate) fn below_floor(kind: AgentType, version: &str) -> bool {
    let floor = catalog::record(kind)
        .and_then(|record| record.floor_version.as_deref())
        .and_then(Version::parse);
    match (Version::parse(version), floor) {
        (Some(version), Some(floor)) => version < floor,
        _ => false,
    }
}

/// The snapshot of `known` under the manifest in force, at `now`.
pub(crate) fn classify(
    known: &Known<'_>,
    compat: &dyn CompatView,
    now: DateTime<Utc>,
) -> ReadinessSnapshot {
    let kind = known.instance.kind();
    let auth = effective_auth(known);
    let (launch, fix) = launch_state(known, auth, compat);
    let detected = known.detected;
    let used = detected.and_then(|detected| detected.used.as_ref());
    ReadinessSnapshot {
        instance: known.instance.clone(),
        launch,
        auth,
        install: known.install.clone(),
        advisories: advisories(known, compat, now),
        fix,
        source: used.map(|used| used.source.clone()),
        source_chosen: known.source_chosen,
        version: match used {
            Some(used) => used.version.clone(),
            None => detected
                .and_then(|detected| detected.too_old.clone())
                .filter(|version| !version.is_empty()),
        },
        min_version: catalog::record(kind).and_then(|record| record.floor_version.clone()),
        min_app_version: catalog::record(kind)
            .and_then(|record| record.floor_app_version.clone()),
        tested_version: compat.tested_version(kind),
        update_command: detected.and_then(|detected| detected.update_command.clone()),
        missing_runtime: detected
            .and_then(|detected| detected.missing_runtime)
            .map(|runtime| runtime.name().to_owned()),
    }
}

fn blocked(reason: BlockReason, fix: ReadinessFix) -> (LaunchState, Option<ReadinessFix>) {
    (LaunchState::Blocked { reason }, Some(fix))
}

/// The first state that applies, in order: disabled (with something
/// installed), checking, not installed, needs a runtime, too old, broken,
/// needs sign-in, ready.
fn launch_state(
    known: &Known<'_>,
    auth: AuthState,
    compat: &dyn CompatView,
) -> (LaunchState, Option<ReadinessFix>) {
    // One that isn't there offers its install, whoever switched it off; what
    // it said last stands while it is looked at again.
    let missing = known.detected.is_some_and(|detected| !detected.installed());
    if !known.enabled && !missing {
        return blocked(BlockReason::Disabled, ReadinessFix::Enable);
    }
    let checking = known.checking && known.enabled;
    let Some(detected) = known.detected.filter(|_| !checking) else {
        return (LaunchState::Checking, None);
    };
    let kind = known.instance.kind();
    let used = detected.used.as_ref();
    if missing {
        // After a failed install this retries it; the row offers choosing a
        // binary beside it.
        let fix = if detected.explicit && is_native(kind) {
            ReadinessFix::ChooseBinary
        } else {
            ReadinessFix::Install
        };
        return blocked(BlockReason::NotInstalled, fix);
    }
    if detected.missing_runtime.is_some() {
        return blocked(BlockReason::NeedsRuntime, ReadinessFix::InstallRuntime);
    }
    let used_version = used.and_then(|used| used.version.as_deref());
    // What can't run is Codeg's own copy, which Codeg replaces; the user's own
    // is left to them, with Codeg's beside it where there can be one.
    let own = match used {
        Some(used) => used.source.origin == BinaryOrigin::Codeg,
        None => detected.candidates.iter().any(|one| {
            one.origin == CliOrigin::Managed
                && matches!(one.verdict, CliVerdict::TooOld | CliVerdict::Broken)
        }),
    };
    let replacement = |without_codegs: ReadinessFix| {
        if own {
            ReadinessFix::Install
        } else if detected.managed_available {
            ReadinessFix::UseManaged
        } else {
            without_codegs
        }
    };
    let too_old = match used_version {
        Some(version) => below_floor(kind, version),
        None => used.is_none() && detected.too_old.is_some(),
    };
    if too_old {
        return blocked(BlockReason::TooOld, replacement(ReadinessFix::UpdateMine));
    }
    if known.shared_conflict {
        return blocked(BlockReason::Broken, ReadinessFix::RepairSharedFolder);
    }
    let broken = match used_version {
        Some(version) => compat.compat(kind, version) == Compat::Broken,
        None => used.is_none() && detected.broken.is_some(),
    };
    if broken {
        return blocked(BlockReason::Broken, replacement(ReadinessFix::ChooseBinary));
    }
    // D3: a provider endpoint that doesn't match the instance's binding is
    // also `Broken`; the Codex driver detects it at startup and reports it.
    if auth == AuthState::SignedOut {
        return blocked(BlockReason::NeedsSignIn, ReadinessFix::SignIn);
    }
    (LaunchState::Ready, None)
}

fn is_native(kind: AgentType) -> bool {
    crate::runtime_store::Cli::from_agent_type(kind).is_some()
}

fn advisories(known: &Known<'_>, compat: &dyn CompatView, now: DateTime<Utc>) -> Vec<Advisory> {
    let kind = known.instance.kind();
    let mut out = Vec::new();
    if let Some(detected) = known.detected {
        if let Some(version) = &detected.update_available {
            // A newer release the manifest doesn't support is held back.
            match compat.compat(kind, version) {
                Compat::Broken | Compat::Unsupported => out.push(Advisory::HeldBack {
                    version: version.clone(),
                }),
                Compat::Supported | Compat::Unknown => out.push(Advisory::UpdateAvailable {
                    version: version.clone(),
                }),
            }
        }
        if let Some(version) = &detected.held_back {
            if detected.update_available.as_ref() != Some(version) {
                out.push(Advisory::HeldBack {
                    version: version.clone(),
                });
            }
        }
        if let Some((from, to)) = &detected.rolled_back {
            out.push(Advisory::RolledBack {
                from: from.clone(),
                to: to.clone(),
            });
        }
        if let (Some(version), Some(used)) = (&detected.unused_install, &detected.used) {
            out.push(Advisory::UnusedInstall {
                version: version.clone(),
                path: used.program.to_string_lossy().into_owned(),
            });
        }
    }
    let expires_at = known
        .auth
        .filter(|_| !known.auth_failed)
        .and_then(|report| report.expires_at);
    if let Some(at) = expires_at {
        if at <= now + Duration::days(CREDENTIAL_EXPIRY_WARNING_DAYS) {
            out.push(Advisory::CredentialExpiring { at });
        }
    }
    out
}
