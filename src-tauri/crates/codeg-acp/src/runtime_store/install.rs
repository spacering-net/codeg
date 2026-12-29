//! Installing Codeg's copy of a CLI: resolve → download → verify → unpack →
//! `--version` → rename → switch the pointer; the plan shown beforehand;
//! auto-upgrade; adopting the binary Codeg has from before it drove the agent
//! itself.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use chrono::{DateTime, Utc};
use codeg_protocol::agent::ReadinessFix;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::cli::{is_prerelease, Cli, CompatPolicy, ReleaseSources};
use super::detect::{detect, rejection, CliCandidate, CliOrigin, DetectRequest, Detection};
use super::error::{io, StoreError};
use super::fetch::{Fetch, FetchError, HttpFetch, Transfer, DOCUMENT_LIMIT};
use super::platform::{has_avx2, Os, Platform};
use super::store::{
    contained_file, discard, file_identity, Activation, CheckedCopy, Receipt, RuntimeStore,
    SignatureState, Unusable,
};
use super::vendor::{self, Artifact, ArtifactKind, ReleaseInfo};
use super::version::{parse_version_output, run_version, shown, FIRST_START_TIMEOUT};
use crate::acp::{binary_cache, npm_package};
use crate::agents::catalog::Version;

/// How long a release stays out before auto-upgrade takes it (§4).
const SOAK: chrono::Duration = chrono::Duration::hours(24);
/// How long Pi's `npm ci` may take.
const NPM_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Inside a staging folder: the downloaded file, the unpacked archive, and
/// the tree that becomes the version folder.
const DOWNLOAD_DIR: &str = "download";
const UNPACK_DIR: &str = "unpacked";
const TREE_DIR: &str = "tree";
/// Pi's npm package, when the catalog names none.
const PI_NPM_PACKAGE: &str = "@earendil-works/pi-coding-agent";
/// The old Claude adapter and the SDK inside it that carries Claude's
/// release binary.
const CLAUDE_AGENT_ACP_PACKAGE: &str = "@agentclientprotocol/claude-agent-acp";
const CLAUDE_AGENT_SDK_PACKAGE: &str = "@anthropic-ai/claude-agent-sdk";
const CODEX_ACP_PACKAGE: &str = "@agentclientprotocol/codex-acp";
const PI_ACP_PACKAGE: &str = "pi-acp";

/// Which Claude release channel auto-upgrade follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeChannel {
    #[default]
    Latest,
    Stable,
}

impl ClaudeChannel {
    fn as_str(self) -> &'static str {
        match self {
            ClaudeChannel::Latest => "latest",
            ClaudeChannel::Stable => "stable",
        }
    }
}

/// Where an install is, for a progress bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallPhase {
    Resolving,
    Downloading { done: u64, total: Option<u64> },
    /// The connection was lost or never made: the next try is about to
    /// start.
    Retrying { done: u64, total: Option<u64> },
    Verifying,
    Unpacking,
    Validating,
    Activating,
}

impl InstallPhase {
    /// A rough overall percentage; `None` while a download of unknown size
    /// runs.
    pub fn percent(self) -> Option<u8> {
        match self {
            InstallPhase::Resolving => Some(0),
            InstallPhase::Downloading { done, total }
            | InstallPhase::Retrying { done, total } => total
                .filter(|total| *total > 0)
                .map(|total| (5 + done.min(total) * 80 / total) as u8),
            InstallPhase::Verifying => Some(86),
            InstallPhase::Unpacking => Some(90),
            InstallPhase::Validating => Some(95),
            InstallPhase::Activating => Some(99),
        }
    }
}

/// Checks the detached OpenPGP signature of Claude's release manifest.
pub trait SignatureVerifier: Send + Sync {
    /// `Ok` when `signature` is a valid signature over `data` by the key
    /// whose fingerprint is `fingerprint` (40 hex digits, spaces allowed).
    fn verify(
        &self,
        data: &[u8],
        signature: &[u8],
        fingerprint: &str,
    ) -> Result<(), SignatureError>;
}

/// Why a release's signature isn't accepted. Only a mismatch is the release's
/// fault.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SignatureError {
    /// There is none, or something else came in its place (a sign-in page).
    #[error("its signature could not be read ({0}); try again later or on another network")]
    Unreadable(String),
    /// A signature Codeg can't judge: by a key it doesn't know, as after the
    /// vendor changed its key, or made in another way.
    #[error("this version of Codeg cannot check its signature ({0}); update Codeg and try again")]
    Unsupported(String),
    /// Made with the expected key, but not for this data.
    #[error("it is not what the vendor signed; try again later or on another network")]
    Mismatch,
}

/// What an install works with.
pub struct InstallContext<'a> {
    pub fetch: &'a dyn Fetch,
    pub compat: &'a dyn CompatPolicy,
    pub platform: Platform,
    /// Checks Claude's manifest signature; `None` checks the sha256 only.
    pub signature: Option<&'a dyn SignatureVerifier>,
    pub progress: &'a (dyn Fn(InstallPhase) + Send + Sync),
    /// Ends the install ([`StoreError::Cancelled`]) until the new version is
    /// being put in place. The install cleans up after itself, so it is told
    /// this way and never dropped half way.
    pub cancel: CancellationToken,
}

impl InstallContext<'_> {
    fn go_on(&self) -> Result<(), StoreError> {
        if self.cancel.is_cancelled() {
            return Err(StoreError::Cancelled);
        }
        Ok(())
    }

    /// `work`, dropped when the install is cancelled: for the network and
    /// for child processes. Work on a blocking thread goes on when its
    /// future is dropped, into a folder that is being deleted, so it is
    /// waited for and followed by [`InstallContext::go_on`].
    async fn unless_cancelled<T, E: Into<StoreError>>(
        &self,
        work: impl std::future::Future<Output = Result<T, E>>,
    ) -> Result<T, StoreError> {
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Err(StoreError::Cancelled),
            result = work => result.map_err(Into::into),
        }
    }
}

/// A finished install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub cli: Cli,
    pub version: String,
    pub executable: PathBuf,
    /// A verified copy of the version was there already (installed before,
    /// or by a concurrent install that finished first); this one changed
    /// nothing but the pointer.
    pub already_present: bool,
    /// The copy in place's, as its receipt says.
    pub signature: SignatureState,
}

/// How an install gets the CLI (the API's `InstallPlan.route`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallPlanRoute {
    ManagedDownload,
    Npm,
    /// An ACP agent's per-platform archive; not produced for the native CLIs.
    BinaryRelease,
}

/// Something an install needs first (Node.js for Pi's npm route).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallPrerequisite {
    pub name: String,
    pub met: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<ReadinessFix>,
}

/// What an install will do, shown before it starts (C6's install dialog).
/// B7 adds the instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallPlan {
    pub route: InstallPlanRoute,
    pub version: String,
    /// The URL or package spec it comes from.
    pub source: String,
    /// The folder it goes into.
    pub directory: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// Unmet ones block the install up front.
    pub prerequisites: Vec<InstallPrerequisite>,
    /// A copyable equivalent, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

/// What auto-upgrade decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpgradeDecision {
    /// No managed copy: auto-upgrade never makes the first install.
    NotInstalled,
    UpToDate { version: String },
    /// A newer release, still inside its first 24 h.
    Soaking {
        version: String,
        ready_at: DateTime<Utc>,
    },
    /// A newer release auto-upgrade won't take.
    HeldBack {
        version: String,
        reason: HeldBackReason,
    },
    /// Upgrade `from` → `to` ([`RuntimeStore::auto_upgrade`]: done).
    Upgrade { from: String, to: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldBackReason {
    /// The compatibility manifest marks it broken.
    Broken,
    /// Outside the §4 range (Claude 2.1.x, Pi 1.x, Codex unsupported).
    OutsideRange,
    /// Its first start failed before, or installing it did.
    FailedBefore,
    /// The user asked for the version in place by its number.
    AskedFor,
    /// Another version became active (an activation, a rollback) while it
    /// downloaded; nothing was committed.
    ActiveChanged,
    /// Codeg's copies were removed while an earlier download was taken over;
    /// nothing was committed.
    Removed,
}

impl std::fmt::Display for HeldBackReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            HeldBackReason::Broken => "marked broken",
            HeldBackReason::OutsideRange => "outside the auto-upgrade range",
            HeldBackReason::FailedBefore => "it failed or was left before",
            HeldBackReason::AskedFor => "the version in place was asked for",
            HeldBackReason::ActiveChanged => "another version became active meanwhile",
            HeldBackReason::Removed => "it was removed meanwhile",
        })
    }
}

/// A CLI Codeg got while it ran the agent over ACP: the Claude release binary
/// inside an old claude-agent-acp install, or the OpenCode it downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterBinary {
    pub path: PathBuf,
    /// The version the SDK around Claude names (`claudeCodeVersion`), or the
    /// one OpenCode was downloaded as.
    pub version: String,
}

/// The facts auto-upgrade decides on.
#[derive(Debug, Clone)]
pub(crate) struct UpgradeFacts<'a> {
    pub current: Option<&'a str>,
    pub latest: &'a str,
    /// When the vendor published `latest`, if it says.
    pub released_at: Option<DateTime<Utc>>,
    /// When Codeg first saw `latest` offered.
    pub first_seen: DateTime<Utc>,
    pub now: DateTime<Utc>,
    /// Versions that failed before.
    pub failed: &'a [String],
    /// The version the user asked for by its number.
    pub asked_for: Option<&'a str>,
}

/// Whether version `a` is newer than `b`; never when one isn't a version.
fn is_newer(a: &str, b: &str) -> bool {
    matches!((Version::parse(a), Version::parse(b)), (Some(a), Some(b)) if a > b)
}

/// §4's policy: never a first install or a downgrade, never away from a
/// version the user asked for; a newer release only when not broken, not
/// failed before, inside the range, and out for 24 h (since its publication,
/// else since Codeg first saw it).
pub(crate) fn decide_upgrade(
    cli: Cli,
    facts: &UpgradeFacts<'_>,
    compat: &dyn CompatPolicy,
) -> UpgradeDecision {
    let Some(current) = facts.current else {
        return UpgradeDecision::NotInstalled;
    };
    if !is_newer(facts.latest, current) {
        return UpgradeDecision::UpToDate {
            version: current.to_owned(),
        };
    }
    let latest = facts.latest.to_owned();
    let held_back = |reason| UpgradeDecision::HeldBack {
        version: latest.clone(),
        reason,
    };
    if facts.asked_for == Some(current) {
        return held_back(HeldBackReason::AskedFor);
    }
    if compat.is_broken(cli, &latest) {
        return held_back(HeldBackReason::Broken);
    }
    if facts.failed.contains(&latest) {
        return held_back(HeldBackReason::FailedBefore);
    }
    if !cli.in_auto_range(&latest, compat) {
        return held_back(HeldBackReason::OutsideRange);
    }
    let ready_at = facts.released_at.unwrap_or(facts.first_seen) + SOAK;
    if facts.now < ready_at {
        return UpgradeDecision::Soaking {
            version: latest,
            ready_at,
        };
    }
    UpgradeDecision::Upgrade {
        from: current.to_owned(),
        to: latest,
    }
}

/// Where a version comes from, resolved.
enum Source {
    Download {
        artifact: Artifact,
        signature: SignatureState,
    },
    /// Pi on musl: its release's npm lockfile, installed with `npm ci`.
    PiNpm {
        spec: String,
        package_url: String,
        package_sha256: String,
        lock_url: String,
        lock_sha256: String,
    },
}

/// The newest release a channel offers.
struct Latest {
    version: String,
    released_at: Option<DateTime<Utc>>,
}

/// The install's log, kept when it fails.
#[derive(Debug, Default)]
pub(super) struct InstallLog {
    text: String,
}

impl InstallLog {
    fn line(&mut self, line: impl AsRef<str>) {
        use std::fmt::Write as _;
        let _ = writeln!(
            self.text,
            "{} {}",
            Utc::now().format("%Y-%m-%dT%H:%M:%SZ"),
            line.as_ref()
        );
    }
}

impl RuntimeStore {
    /// Installs `version` (default: the compatibility manifest's tested
    /// version) and makes it active. A version already installed is only
    /// activated. On failure nothing changes but the kept log.
    ///
    /// A version asked for by its number stays: auto-upgrade leaves it until
    /// the recommended (tested) or the newest one is installed. Asking for one
    /// older than the active one is going back: auto-upgrade doesn't offer the
    /// one left again.
    pub async fn install(
        &self,
        cli: Cli,
        version: Option<&str>,
        ctx: &InstallContext<'_>,
    ) -> Result<Installed, StoreError> {
        let before = self.active_executable(cli).map(|(version, _)| version);
        let installed = self
            .install_logged(cli, version, ctx, &Activation::Always)
            .await?;
        let chosen = installed.version.as_str();
        let left = before.filter(|before| version.is_some() && is_newer(before, chosen));
        let stays = version.is_some()
            && ctx.compat.tested_version(cli).as_deref() != Some(chosen)
            && self.newest_seen(cli).as_deref() != Some(chosen);
        if let Err(err) = self.record_choice(cli, left.as_deref(), stays.then_some(chosen)) {
            tracing::warn!(
                target: "codeg_lib::runtime_store::install",
                cli = cli.name(),
                version = chosen,
                "auto-upgrade isn't told which version was asked for: {err}"
            );
        }
        Ok(installed)
    }

    /// What [`RuntimeStore::install`] would do, read from the vendor's
    /// release data without downloading the build. `node_version` is the
    /// installed Node.js (`v22.19.0` or `22.19.0`), for Pi's npm route.
    pub async fn install_plan(
        &self,
        cli: Cli,
        version: Option<&str>,
        ctx: &InstallContext<'_>,
        node_version: Option<&str>,
    ) -> Result<InstallPlan, StoreError> {
        let version = target_version(cli, version, ctx.compat)?;
        let directory = self
            .version_dir(cli, &version)
            .ok_or_else(|| StoreError::BadVersion(version.clone()))?
            .to_string_lossy()
            .into_owned();
        let source = resolve(cli, &version, ctx, &mut InstallLog::default()).await?;
        Ok(match source {
            Source::Download { artifact, .. } => InstallPlan {
                route: InstallPlanRoute::ManagedDownload,
                version,
                source: artifact.url,
                directory,
                size_bytes: artifact.size,
                prerequisites: Vec::new(),
                command: None,
            },
            Source::PiNpm { spec, .. } => {
                let min_node = cli.npm_route().and_then(|(_, min_node)| min_node);
                let node = node_version.map(|version| version.trim().trim_start_matches('v'));
                let met = match (node.and_then(Version::parse), min_node.and_then(Version::parse)) {
                    (Some(node), Some(min)) => node >= min,
                    (Some(_), None) => true,
                    (None, _) => false,
                };
                let name = match min_node {
                    Some(min) => format!("Node.js {min} or newer"),
                    None => "Node.js".to_owned(),
                };
                // No copyable equivalent: `npm install -g` would replace the
                // user's own Pi and skip the release's lockfile.
                InstallPlan {
                    route: InstallPlanRoute::Npm,
                    version,
                    command: None,
                    source: spec,
                    directory,
                    size_bytes: None,
                    prerequisites: vec![InstallPrerequisite {
                        name,
                        met,
                        fix: (!met).then_some(ReadinessFix::InstallRuntime),
                    }],
                }
            }
        })
    }

    /// Whether Codeg's copy should move to the vendor's newest release
    /// (§4 policy, see [`UpgradeDecision`]). While that one can't be taken,
    /// the manifest's tested version is weighed by the same rules: the vendors
    /// release faster than versions are tested. Reads the vendor's channel
    /// through `fetch`; never installs.
    pub async fn check_auto_upgrade(
        &self,
        cli: Cli,
        fetch: &dyn Fetch,
        compat: &dyn CompatPolicy,
        channel: ClaudeChannel,
    ) -> Result<UpgradeDecision, StoreError> {
        let Some((current, _)) = self.active_executable(cli) else {
            return Ok(UpgradeDecision::NotInstalled);
        };
        let latest = latest_release(cli, fetch, channel).await?;
        let decision = self.weigh(cli, &current, &latest, compat)?;
        if !matches!(
            decision,
            UpgradeDecision::HeldBack { .. } | UpgradeDecision::Soaking { .. }
        ) {
            return Ok(decision);
        }
        let tested = compat
            .tested_version(cli)
            .filter(|tested| is_newer(&latest.version, tested) && is_newer(tested, &current));
        let Some(version) = tested else {
            return Ok(decision);
        };
        let tested = Latest {
            version,
            released_at: None,
        };
        Ok(match self.weigh(cli, &current, &tested, compat)? {
            upgrade @ UpgradeDecision::Upgrade { .. } => upgrade,
            _ => decision,
        })
    }

    /// Whether Codeg's copy, at `current`, should move to `release`.
    fn weigh(
        &self,
        cli: Cli,
        current: &str,
        release: &Latest,
        compat: &dyn CompatPolicy,
    ) -> Result<UpgradeDecision, StoreError> {
        let now = Utc::now();
        let first_seen = self.first_seen(cli, &release.version, now)?;
        let failed = self.failed_versions(cli);
        let asked_for = self.asked_for(cli);
        let facts = UpgradeFacts {
            current: Some(current),
            latest: &release.version,
            released_at: release.released_at,
            first_seen,
            now,
            failed: &failed,
            asked_for: asked_for.as_deref(),
        };
        Ok(decide_upgrade(cli, &facts, compat))
    }

    /// [`RuntimeStore::check_auto_upgrade`], then the upgrade when it says
    /// so. An install that fails because of the release (bad data,
    /// checksum, package, `--version`) marks the version failed, so it isn't
    /// tried again; the network, the disk or a cached copy that vanished
    /// don't. Just before switching, under
    /// the store's lock, the decision's premise is checked again: if another
    /// version became active meanwhile (a newer upgrade, a rollback) or the
    /// target failed since, nothing is committed and the answer is
    /// `HeldBack` ([`HeldBackReason::ActiveChanged`] / `FailedBefore`).
    pub async fn auto_upgrade(
        &self,
        cli: Cli,
        ctx: &InstallContext<'_>,
        channel: ClaudeChannel,
    ) -> Result<UpgradeDecision, StoreError> {
        let decision = self
            .check_auto_upgrade(cli, ctx.fetch, ctx.compat, channel)
            .await?;
        let planned = match &decision {
            UpgradeDecision::Upgrade { from, to } => Some((from.clone(), to.clone())),
            _ => None,
        };
        let Some((from, to)) = planned else {
            return Ok(decision);
        };
        let activation = Activation::Upgrade { from };
        match self.install_logged(cli, Some(&to), ctx, &activation).await {
            Ok(_) => Ok(decision),
            Err(StoreError::Superseded { reason, .. }) => Ok(UpgradeDecision::HeldBack {
                version: to,
                reason,
            }),
            Err(err) => {
                if blames_the_release(&err) {
                    self.record_failed(cli, &to)?;
                }
                Err(err)
            }
        }
    }

    /// The release the user's own copy (at `current`) could update to, by
    /// auto-upgrade's policy: newer, out for 24 h, not broken, inside the
    /// range. Readiness shows it as `Advisory::UpdateAvailable`. Reads the
    /// vendor's channel through `fetch`; needs no managed copy and changes
    /// none (it only remembers when a release was first seen).
    pub async fn available_update(
        &self,
        cli: Cli,
        current: &str,
        fetch: &dyn Fetch,
        compat: &dyn CompatPolicy,
        channel: ClaudeChannel,
    ) -> Result<Option<String>, StoreError> {
        let latest = latest_release(cli, fetch, channel).await?;
        let now = Utc::now();
        let first_seen = self.first_seen(cli, &latest.version, now)?;
        let facts = UpgradeFacts {
            current: Some(current),
            latest: &latest.version,
            released_at: latest.released_at,
            first_seen,
            now,
            // Failed starts are about Codeg's copies, not the user's; so is
            // what was asked for.
            failed: &[],
            asked_for: None,
        };
        Ok(match decide_upgrade(cli, &facts, compat) {
            UpgradeDecision::Upgrade { to, .. } => Some(to),
            _ => None,
        })
    }

    /// The vendor's newest release, when an install would take it: a stable
    /// release at or above the catalog floor that isn't marked broken. No
    /// 24 h wait and no range: that is auto-upgrade's policy, and this one
    /// is offered to the user. Reads the vendor's channel through `fetch`.
    pub async fn latest_installable(
        &self,
        cli: Cli,
        fetch: &dyn Fetch,
        compat: &dyn CompatPolicy,
        channel: ClaudeChannel,
    ) -> Result<Option<String>, StoreError> {
        let latest = latest_release(cli, fetch, channel).await?.version;
        // For [`RuntimeStore::install`]: this number is the newest one's.
        self.first_seen(cli, &latest, Utc::now())?;
        let takes = !is_prerelease(&latest)
            && cli.meets_floor(&latest)
            && !compat.is_broken(cli, &latest);
        Ok(takes.then_some(latest))
    }

    /// Makes an old adapter's Claude binary Codeg's copy without a download,
    /// when its sha256 matches the release manifest for its version. It
    /// becomes active only when no version is.
    pub async fn adopt_claude(
        &self,
        binary: &AdapterBinary,
        ctx: &InstallContext<'_>,
    ) -> Result<Installed, StoreError> {
        let cli = Cli::Claude;
        let version = target_version(cli, Some(&binary.version), ctx.compat)?;
        let mut log = InstallLog::default();
        let reused = self.reuse(cli, &version, None, ctx, &mut log).await?;
        if let Some(installed) = reused {
            return Ok(installed);
        }
        log.line(format!(
            "adopting {} as {cli} {version}",
            binary.path.display()
        ));
        let Source::Download {
            artifact,
            signature,
        } = ctx
            .unless_cancelled(resolve(cli, &version, ctx, &mut log))
            .await?
        else {
            return Err(StoreError::UnsupportedPlatform { cli });
        };
        let staging = self.new_staging(cli)?;
        let result = self
            .adopt_staged(binary, &artifact, signature, &staging, ctx, &mut log)
            .await;
        discard(&staging).await;
        if let Err(err) = &result {
            log.line(format!("failed: {err}"));
            tracing::info!(
                target: "codeg_lib::runtime_store::install",
                path = %binary.path.display(),
                "not adopting the adapter's Claude binary: {err}"
            );
        }
        result
    }

    /// Makes the OpenCode Codeg downloaded to run it over ACP
    /// ([`downloaded_opencode`]) its managed copy, without a download. It
    /// becomes active only when no version is.
    ///
    /// `removals` is [`RuntimeStore::removals`] from before the caller looked
    /// for `binary`: once OpenCode was removed since, nothing is put in place
    /// ([`StoreError::Superseded`]).
    ///
    /// The release lists the checksums of its archives, not of the program
    /// in them, so there is nothing to compare the file with: it came from
    /// that release over HTTPS, and sessions ran it.
    pub async fn adopt_opencode(
        &self,
        binary: &AdapterBinary,
        removals: u64,
        ctx: &InstallContext<'_>,
    ) -> Result<Installed, StoreError> {
        let cli = Cli::OpenCode;
        let version = target_version(cli, Some(&binary.version), ctx.compat)?;
        let activation = Activation::TakeOver { removals };
        let mut log = InstallLog::default();
        let reused = self
            .reuse(cli, &version, Some(&activation), ctx, &mut log)
            .await?;
        if let Some(installed) = reused {
            return Ok(installed);
        }
        let staging = self.new_staging(cli)?;
        let result = self
            .adopt_unlisted(cli, &version, binary, &staging, ctx, &activation)
            .await;
        discard(&staging).await;
        match &result {
            Ok(_) => tracing::info!(
                target: "codeg_lib::runtime_store::install",
                path = %binary.path.display(),
                version = version.as_str(),
                "took over the OpenCode downloaded earlier"
            ),
            Err(err) => tracing::info!(
                target: "codeg_lib::runtime_store::install",
                path = %binary.path.display(),
                "not taking over the OpenCode downloaded earlier: {err}"
            ),
        }
        result
    }

    async fn adopt_unlisted(
        &self,
        cli: Cli,
        version: &str,
        binary: &AdapterBinary,
        staging: &Path,
        ctx: &InstallContext<'_>,
        activation: &Activation,
    ) -> Result<Installed, StoreError> {
        let tree = staging.join(TREE_DIR);
        std::fs::create_dir_all(&tree).map_err(|err| io(&tree, err))?;
        let entry = archive_entry(cli, ctx.platform);
        let copy = tree.join(&entry);
        copy_file(binary.path.clone(), copy.clone()).await?;
        ctx.go_on()?;
        set_executable(&copy)?;
        let receipt = Receipt {
            version: version.to_owned(),
            entry,
            sha256: file_sha256(copy).await?.0,
            entry_sha256: String::new(),
            source: binary.path.to_string_lossy().into_owned(),
            platform: ctx.platform.as_label(),
            signature: SignatureState::Unchecked,
            installed_at: Utc::now(),
        };
        self.validate_and_commit(cli, &tree, receipt, ctx, activation)
            .await
    }

    async fn adopt_staged(
        &self,
        binary: &AdapterBinary,
        artifact: &Artifact,
        signature: SignatureState,
        staging: &Path,
        ctx: &InstallContext<'_>,
        log: &mut InstallLog,
    ) -> Result<Installed, StoreError> {
        let cli = Cli::Claude;
        let tree = staging.join(TREE_DIR);
        std::fs::create_dir_all(&tree).map_err(|err| io(&tree, err))?;
        let copy = tree.join(&artifact.file_name);
        copy_file(binary.path.clone(), copy.clone()).await?;
        ctx.go_on()?;
        (ctx.progress)(InstallPhase::Verifying);
        verify_file(&copy, &artifact.sha256, artifact.size, &artifact.file_name).await?;
        set_executable(&copy)?;
        log.line("checksum matches the release");
        let receipt = Receipt {
            version: artifact.version.clone(),
            entry: artifact.file_name.clone(),
            sha256: artifact.sha256.clone(),
            entry_sha256: String::new(),
            source: binary.path.to_string_lossy().into_owned(),
            platform: ctx.platform.as_label(),
            signature,
            installed_at: Utc::now(),
        };
        self.validate_and_commit(cli, &tree, receipt, ctx, &Activation::IfNoneActive)
            .await
    }

    /// The installed copy of `version` when it still matches its receipt
    /// (executable, same sha256), activated as `activation` says (`None`:
    /// left as it is). Hashing happens outside the store's lock; the copy is
    /// used only if, under the lock, it is still the one hashed and still
    /// executable ([`RuntimeStore::use_checked`]). `None` when it isn't installed,
    /// changed meanwhile, or is damaged (logged): the caller installs it
    /// the normal way and the commit replaces a damaged copy. A copy that
    /// can't be read is an error, not damage; a damaged copy in use is
    /// [`StoreError::InUse`] before anything is downloaded.
    async fn reuse(
        &self,
        cli: Cli,
        version: &str,
        activation: Option<&Activation>,
        ctx: &InstallContext<'_>,
        log: &mut InstallLog,
    ) -> Result<Option<Installed>, StoreError> {
        let (receipt, program) = match self.installed_copy(cli, version) {
            Ok(Some(found)) => found,
            Ok(None) => return Ok(None),
            Err(Unusable::Damaged(reason)) => return self.damaged(cli, version, &reason, log),
            Err(Unusable::Unreadable(err)) => return Err(err),
        };
        let identity = match file_identity(&program) {
            Ok(identity) => identity,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(io(&program, err)),
        };
        let sha256 = match file_sha256(program.clone()).await {
            Ok((sha256, _)) => sha256,
            Err(StoreError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                return Ok(None);
            }
            Err(err) => return Err(err),
        };
        if sha256 != receipt.entry_sha256 {
            let reason = format!("{} changed since it was installed", program.display());
            return self.damaged(cli, version, &reason, log);
        }
        ctx.go_on()?;
        (ctx.progress)(InstallPhase::Activating);
        let copy = CheckedCopy {
            receipt,
            program,
            identity,
        };
        let Some(receipt) = self.use_checked(cli, &copy, activation)? else {
            log.line("the installed copy changed while it was checked; installing again");
            return Ok(None);
        };
        Ok(Some(Installed {
            cli,
            version: version.to_owned(),
            executable: copy.program,
            already_present: true,
            signature: receipt.signature,
        }))
    }

    /// A damaged installed copy: logged, then installed again (`None`)
    /// unless a session uses it.
    fn damaged(
        &self,
        cli: Cli,
        version: &str,
        reason: &str,
        log: &mut InstallLog,
    ) -> Result<Option<Installed>, StoreError> {
        log.line(format!("the installed copy is damaged ({reason}); installing again"));
        tracing::warn!(
            target: "codeg_lib::runtime_store::install",
            cli = cli.name(),
            version,
            "the installed copy is damaged: {reason}"
        );
        if self.is_in_use(cli, version) {
            return Err(StoreError::InUse {
                cli,
                version: version.to_owned(),
            });
        }
        Ok(None)
    }

    async fn install_logged(
        &self,
        cli: Cli,
        version: Option<&str>,
        ctx: &InstallContext<'_>,
        activation: &Activation,
    ) -> Result<Installed, StoreError> {
        let mut log = InstallLog::default();
        let result = self.install_steps(cli, version, ctx, activation, &mut log).await;
        match &result {
            Ok(installed) => {
                if !installed.already_present {
                    self.record_install_log(cli, None);
                }
            }
            Err(StoreError::Superseded { version, reason, .. }) => {
                tracing::info!(
                    target: "codeg_lib::runtime_store::install",
                    cli = cli.name(),
                    version = version.as_str(),
                    "upgrade not committed: {reason}"
                );
            }
            Err(StoreError::Cancelled) => {
                tracing::info!(
                    target: "codeg_lib::runtime_store::install",
                    cli = cli.name(),
                    "install cancelled"
                );
            }
            Err(err) => {
                log.line(format!("failed: {err}"));
                self.record_install_log(cli, Some(&log.text));
                tracing::warn!(
                    target: "codeg_lib::runtime_store::install",
                    cli = cli.name(),
                    "install failed: {err}"
                );
            }
        }
        result
    }

    async fn install_steps(
        &self,
        cli: Cli,
        version: Option<&str>,
        ctx: &InstallContext<'_>,
        activation: &Activation,
        log: &mut InstallLog,
    ) -> Result<Installed, StoreError> {
        let version = target_version(cli, version, ctx.compat)?;
        log.line(format!("{cli} {version} for {}", ctx.platform.as_label()));
        let reused = self
            .reuse(cli, &version, Some(activation), ctx, log)
            .await?;
        if let Some(installed) = reused {
            return Ok(installed);
        }
        (ctx.progress)(InstallPhase::Resolving);
        let source = resolve_patiently(cli, &version, ctx, log).await?;
        let staging = self.new_staging(cli)?;
        let result = self
            .stage_and_commit(cli, &version, &source, &staging, ctx, activation, log)
            .await;
        discard(&staging).await;
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn stage_and_commit(
        &self,
        cli: Cli,
        version: &str,
        source: &Source,
        staging: &Path,
        ctx: &InstallContext<'_>,
        activation: &Activation,
        log: &mut InstallLog,
    ) -> Result<Installed, StoreError> {
        let (tree, receipt) = match source {
            Source::Download {
                artifact,
                signature,
            } => {
                let (tree, entry) = stage_download(cli, artifact, staging, ctx, log).await?;
                let receipt = Receipt {
                    version: version.to_owned(),
                    entry,
                    sha256: artifact.sha256.clone(),
                    entry_sha256: String::new(),
                    source: artifact.url.clone(),
                    platform: ctx.platform.as_label(),
                    signature: *signature,
                    installed_at: Utc::now(),
                };
                (tree, receipt)
            }
            Source::PiNpm {
                spec,
                lock_sha256,
                ..
            } => {
                let tree = staging.join(TREE_DIR);
                let entry = stage_pi_npm(source, &tree, ctx, log).await?;
                let receipt = Receipt {
                    version: version.to_owned(),
                    entry,
                    sha256: lock_sha256.clone(),
                    entry_sha256: String::new(),
                    source: spec.clone(),
                    platform: ctx.platform.as_label(),
                    signature: SignatureState::Unchecked,
                    installed_at: Utc::now(),
                };
                (tree, receipt)
            }
        };
        self.validate_and_commit(cli, &tree, receipt, ctx, activation)
            .await
    }

    /// The entry must be a file inside `tree` and `--version` must print
    /// the version; its sha256 goes into the receipt, then the tree is
    /// renamed into place and the pointer switched.
    async fn validate_and_commit(
        &self,
        cli: Cli,
        tree: &Path,
        mut receipt: Receipt,
        ctx: &InstallContext<'_>,
        activation: &Activation,
    ) -> Result<Installed, StoreError> {
        (ctx.progress)(InstallPhase::Validating);
        let version = receipt.version.clone();
        let invalid = |reason: String, ran: bool| StoreError::Validate {
            cli,
            version: version.clone(),
            reason,
            ran,
        };
        let program = contained_file(tree, &receipt.entry, true)
            .map_err(|reason| invalid(reason.to_string(), false))?;
        let output = ctx
            .unless_cancelled(async {
                run_version(cli, &program, &[], None, FIRST_START_TIMEOUT)
                    .await
                    .map_err(|failure| invalid(failure.reason, failure.ran))
            })
            .await?;
        match parse_version_output(cli, &output) {
            Some(said) if said == version => {}
            Some(said) => return Err(invalid(format!("--version says {said}"), true)),
            None => {
                let said = format!("--version says {:?}", shown(&output));
                return Err(invalid(said, true));
            }
        }
        receipt.entry_sha256 = file_sha256(program).await?.0;
        // The last moment to cancel: from here on it is put in place.
        ctx.go_on()?;
        (ctx.progress)(InstallPhase::Activating);
        let committed = self
            .commit_patiently(cli, tree, &receipt, activation)
            .await?;
        let executable = self
            .executable(cli, &version)
            .ok_or_else(|| StoreError::NotInstalled {
                cli,
                version: version.clone(),
            })?;
        tracing::info!(
            target: "codeg_lib::runtime_store::install",
            cli = cli.name(),
            version = version.as_str(),
            already_present = committed.already_present,
            "installed"
        );
        Ok(Installed {
            cli,
            version,
            executable,
            already_present: committed.already_present,
            signature: committed.receipt.signature,
        })
    }
}

/// Whether a failed auto-upgrade install proves the release itself bad, so
/// it isn't offered again: a complete download with another sha256, a
/// signature that doesn't fit, a damaged package, a build that ran and didn't
/// say its version. Anything this computer or its network can cause doesn't
/// count: release data or a length that isn't the vendor's (a sign-in page
/// answers for it), a slow first start, a full disk. Nor does a signature by
/// a key only a newer Codeg knows.
pub(super) fn blames_the_release(err: &StoreError) -> bool {
    matches!(
        err,
        StoreError::Checksum { .. }
            | StoreError::Signature {
                reason: SignatureError::Mismatch,
                ..
            }
            | StoreError::Unpack(_)
            | StoreError::Validate { ran: true, .. }
    )
}

/// The version to install: the requested one, else the tested one; strict,
/// not broken, not below the catalog floor.
fn target_version(
    cli: Cli,
    requested: Option<&str>,
    compat: &dyn CompatPolicy,
) -> Result<String, StoreError> {
    let version = match requested {
        Some(version) => version.to_owned(),
        None => compat
            .tested_version(cli)
            .ok_or(StoreError::NoVersion { cli })?,
    };
    if Version::parse(&version).is_none() {
        return Err(StoreError::BadVersion(version));
    }
    if compat.is_broken(cli, &version) {
        return Err(StoreError::Broken { cli, version });
    }
    if !cli.meets_floor(&version) {
        return Err(StoreError::BelowFloor {
            cli,
            floor: cli.floor_version().unwrap_or_default().to_owned(),
            version,
        });
    }
    Ok(version)
}

/// Reads the vendor's release data for `version` on this platform.
async fn resolve(
    cli: Cli,
    version: &str,
    ctx: &InstallContext<'_>,
    log: &mut InstallLog,
) -> Result<Source, StoreError> {
    let sources = cli.release_sources();
    match cli {
        Cli::Claude => {
            let manifest_url = vendor::claude_manifest_url(&sources.primary, version);
            log.line(format!("manifest {manifest_url}"));
            let body = ctx.fetch.get(&manifest_url, DOCUMENT_LIMIT).await?;
            // Read before its signature is checked: a page that came in its
            // place would be taken for a release the vendor didn't sign.
            let artifact = vendor::claude_artifact(
                &sources.primary,
                version,
                &manifest_url,
                &body,
                ctx.platform,
            )?;
            let signature = claude_signature(&sources, version, &body, ctx, log).await?;
            Ok(Source::Download {
                artifact,
                signature,
            })
        }
        Cli::Codex => {
            let github = sources.fallback.as_deref();
            let own_url = vendor::codex_release_url(&sources.primary, version);
            log.line(format!("release {own_url}"));
            let release = match fetch_release(ctx.fetch, &own_url, vendor::CODEX_TAG_PREFIX).await
            {
                Ok(release) => release,
                Err(err) => {
                    let Some(api) = github.and_then(vendor::github_api_releases) else {
                        return Err(err);
                    };
                    let url = format!("{api}/tags/{}{version}", vendor::CODEX_TAG_PREFIX);
                    log.line(format!("{err}; trying {url}"));
                    fetch_release(ctx.fetch, &url, vendor::CODEX_TAG_PREFIX).await?
                }
            };
            if release.version != version {
                return Err(vendor::vendor_error(
                    &release.url,
                    format!("the release is {}, not {version}", release.version),
                ));
            }
            let artifact =
                vendor::codex_artifact(&release, &sources.primary, github, ctx.platform)?;
            Ok(Source::Download {
                artifact,
                signature: SignatureState::Unchecked,
            })
        }
        Cli::Pi => {
            let sums_url = vendor::sums_url(&sources.primary, version);
            let sums = fetch_sums(&sums_url, ctx, log).await?;
            if ctx.platform.pi_asset().is_some() {
                let artifact =
                    vendor::pi_artifact(&sources.primary, version, &sums_url, &sums, ctx.platform)?;
                return Ok(Source::Download {
                    artifact,
                    signature: SignatureState::Unchecked,
                });
            }
            let listed = |name: &str| {
                sums.get(name)
                    .cloned()
                    .ok_or_else(|| vendor::vendor_error(&sums_url, format!("{name} is not listed")))
            };
            let package = cli
                .npm_route()
                .map_or(PI_NPM_PACKAGE, |(package, _)| package);
            Ok(Source::PiNpm {
                spec: format!("{package}@{version}"),
                package_url: vendor::version_download_url(
                    &sources.primary,
                    version,
                    vendor::PI_INSTALL_PACKAGE,
                ),
                package_sha256: listed(vendor::PI_INSTALL_PACKAGE)?,
                lock_url: vendor::version_download_url(
                    &sources.primary,
                    version,
                    vendor::PI_INSTALL_LOCK,
                ),
                lock_sha256: listed(vendor::PI_INSTALL_LOCK)?,
            })
        }
        Cli::OpenCode => {
            let sums_url = vendor::sums_url(&sources.primary, version);
            let sums = fetch_sums(&sums_url, ctx, log).await?;
            let artifact = vendor::opencode_artifact(
                &sources.primary,
                version,
                &sums_url,
                &sums,
                ctx.platform,
                has_avx2(),
            )?;
            Ok(Source::Download {
                artifact,
                signature: SignatureState::Unchecked,
            })
        }
    }
}

/// A release's `SHA256SUMS`: file name → sha256.
async fn fetch_sums(
    url: &str,
    ctx: &InstallContext<'_>,
    log: &mut InstallLog,
) -> Result<BTreeMap<String, String>, StoreError> {
    log.line(format!("checksums {url}"));
    let body = ctx.fetch.get(url, DOCUMENT_LIMIT).await?;
    Ok(vendor::parse_sha256sums(&String::from_utf8_lossy(&body)))
}

/// [`resolve`] for an install, tried again when it fails for a reason that
/// may pass: a computer that is offline finds out here, before the first
/// byte of the download.
async fn resolve_patiently(
    cli: Cli,
    version: &str,
    ctx: &InstallContext<'_>,
    log: &mut InstallLog,
) -> Result<Source, StoreError> {
    let mut waits = ctx.fetch.retry_waits().iter();
    loop {
        let err = match ctx.unless_cancelled(resolve(cli, version, ctx, log)).await {
            Ok(source) => return Ok(source),
            Err(err) => err,
        };
        let may_pass = matches!(&err, StoreError::Fetch(err) if err.may_pass());
        let Some(wait) = waits.next().filter(|_| may_pass) else {
            return Err(err);
        };
        log.line(format!("{err}; trying again in {} s", wait.as_secs()));
        (ctx.progress)(InstallPhase::Retrying {
            done: 0,
            total: None,
        });
        ctx.unless_cancelled(async {
            tokio::time::sleep(*wait).await;
            Ok::<_, StoreError>(())
        })
        .await?;
    }
}

/// Checks the manifest's signature when a verifier and the catalog's key are
/// there. Without a signature that fits, the release isn't installed.
async fn claude_signature(
    sources: &ReleaseSources,
    version: &str,
    manifest: &[u8],
    ctx: &InstallContext<'_>,
    log: &mut InstallLog,
) -> Result<SignatureState, StoreError> {
    let (Some(verifier), Some(fingerprint)) = (ctx.signature, sources.signing_key.as_deref())
    else {
        return Ok(SignatureState::Unchecked);
    };
    let url = vendor::claude_signature_url(&sources.primary, version);
    log.line(format!("signature {url}"));
    let refused = |reason| StoreError::Signature {
        cli: Cli::Claude,
        version: version.to_owned(),
        reason,
    };
    let signature = match ctx.fetch.get(&url, DOCUMENT_LIMIT).await {
        Err(err @ FetchError::Status { status: 404, .. }) => {
            return Err(refused(SignatureError::Unreadable(err.to_string())));
        }
        fetched => fetched?,
    };
    verifier
        .verify(manifest, &signature, fingerprint)
        .map_err(refused)?;
    Ok(SignatureState::Verified)
}

async fn fetch_release(
    fetch: &dyn Fetch,
    url: &str,
    tag_prefix: &str,
) -> Result<ReleaseInfo, StoreError> {
    let body = fetch.get(url, DOCUMENT_LIMIT).await?;
    vendor::parse_release(url, &body, tag_prefix)
}

/// The newest release the vendor offers Codeg's copy.
async fn latest_release(
    cli: Cli,
    fetch: &dyn Fetch,
    channel: ClaudeChannel,
) -> Result<Latest, StoreError> {
    let sources = cli.release_sources();
    match cli {
        Cli::Claude => {
            let url = vendor::claude_channel_url(&sources.primary, channel.as_str());
            let body = fetch.get(&url, DOCUMENT_LIMIT).await?;
            let version = vendor::parse_version_text(&url, &body)?;
            let manifest_url = vendor::claude_manifest_url(&sources.primary, &version);
            let released_at = match fetch.get(&manifest_url, DOCUMENT_LIMIT).await {
                Ok(body) => vendor::claude_build_date(&body),
                Err(_) => None,
            };
            Ok(Latest {
                version,
                released_at,
            })
        }
        Cli::Codex => {
            let own_url = vendor::codex_channel_url(&sources.primary);
            let release = match fetch_release(fetch, &own_url, vendor::CODEX_TAG_PREFIX).await {
                Ok(release) => release,
                Err(err) => {
                    let Some(api) = sources
                        .fallback
                        .as_deref()
                        .and_then(vendor::github_api_releases)
                    else {
                        return Err(err);
                    };
                    fetch_release(fetch, &format!("{api}/latest"), vendor::CODEX_TAG_PREFIX)
                        .await?
                }
            };
            Ok(Latest {
                version: release.version,
                released_at: release.released_at,
            })
        }
        Cli::Pi | Cli::OpenCode => {
            let api = vendor::github_api_releases(&sources.primary).ok_or_else(|| {
                vendor::vendor_error(&sources.primary, "not a GitHub releases page")
            })?;
            let url = format!("{api}/latest");
            let release = fetch_release(fetch, &url, vendor::VERSION_TAG_PREFIX).await?;
            Ok(Latest {
                version: release.version,
                released_at: release.released_at,
            })
        }
    }
}

/// Downloads and unpacks in `staging`; returns the folder that is to become
/// the version's, and the entry in it.
///
/// An unpacked package stays where it is until the commit, which waits for
/// other programs ([`RuntimeStore::commit_patiently`]): an antivirus still
/// looks at the new files, and Windows doesn't move a folder then.
async fn stage_download(
    cli: Cli,
    artifact: &Artifact,
    staging: &Path,
    ctx: &InstallContext<'_>,
    log: &mut InstallLog,
) -> Result<(PathBuf, String), StoreError> {
    if artifact.kind == ArtifactKind::Binary {
        let tree = staging.join(TREE_DIR);
        std::fs::create_dir_all(&tree).map_err(|err| io(&tree, err))?;
        let program = tree.join(&artifact.file_name);
        download_verified(artifact, &program, ctx, log).await?;
        set_executable(&program)?;
        return Ok((tree, artifact.file_name.clone()));
    }
    let downloads = staging.join(DOWNLOAD_DIR);
    std::fs::create_dir_all(&downloads).map_err(|err| io(&downloads, err))?;
    let archive = downloads.join(&artifact.file_name);
    download_verified(artifact, &archive, ctx, log).await?;
    (ctx.progress)(InstallPhase::Unpacking);
    let unpacked = staging.join(UNPACK_DIR);
    unpack(artifact.kind, archive, unpacked.clone()).await?;
    ctx.go_on()?;
    let tree = single_folder(&unpacked).unwrap_or(unpacked);
    let _ = std::fs::remove_dir_all(&downloads);
    // Links were checked while unpacking; again now that the tree may leave
    // its wrapper folder behind.
    check_links(&tree)?;
    let entry = archive_entry(cli, ctx.platform);
    let mut executables = required_members(cli, &tree, ctx.platform);
    executables.push(entry.clone());
    for member in &executables {
        // A regular file inside the tree, not a link: chmod and `--version`
        // follow links.
        let path = contained_file(&tree, member, false)
            .map_err(|reason| StoreError::Unpack(format!("the package's {member}: {reason}")))?;
        set_executable(&path)?;
    }
    log.line(format!("unpacked {}", executables.join(", ")));
    Ok((tree, entry))
}

/// The executable inside an unpacked package.
fn archive_entry(cli: Cli, platform: Platform) -> String {
    match cli {
        Cli::Claude => platform.exe("claude"),
        Cli::Codex => format!("bin/{}", platform.exe("codex")),
        Cli::Pi => platform.exe("pi"),
        Cli::OpenCode => platform.exe("opencode"),
    }
}

/// The files a package must hold besides its entry (Codex's helpers, as
/// Codex's own installer checks them).
fn required_members(cli: Cli, tree: &Path, platform: Platform) -> Vec<String> {
    if cli != Cli::Codex {
        return Vec::new();
    }
    let exe = platform.exe_suffix();
    let mut members = vec![
        format!("bin/codex-code-mode-host{exe}"),
        format!("codex-path/rg{exe}"),
    ];
    match platform.os {
        Os::Linux => members.push("codex-resources/bwrap".to_owned()),
        Os::Windows => {
            members.push("codex-resources/codex-command-runner.exe".to_owned());
            members.push("codex-resources/codex-windows-sandbox-setup.exe".to_owned());
        }
        Os::Macos => {}
    }
    // A package that advertises the executor must carry it.
    let advertises_exec_server = std::fs::read(tree.join("codex-package.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .is_some_and(|package| package.get("execServer").is_some());
    if advertises_exec_server {
        members.push(format!("bin/codex-exec-server{exe}"));
    }
    members
}

/// Pi on musl: the release's `package.json` and lockfile, checked against
/// its `SHA256SUMS`, installed with `npm ci --ignore-scripts` (Node needed).
async fn stage_pi_npm(
    source: &Source,
    tree: &Path,
    ctx: &InstallContext<'_>,
    log: &mut InstallLog,
) -> Result<String, StoreError> {
    let Source::PiNpm {
        package_url,
        package_sha256,
        lock_url,
        lock_sha256,
        ..
    } = source
    else {
        return Err(StoreError::Other("not an npm install".to_owned()));
    };
    std::fs::create_dir_all(tree).map_err(|err| io(tree, err))?;
    (ctx.progress)(InstallPhase::Downloading {
        done: 0,
        total: None,
    });
    for (url, sha256, name) in [
        (package_url, package_sha256, "package.json"),
        (lock_url, lock_sha256, "package-lock.json"),
    ] {
        log.line(format!("download {url}"));
        let bytes = ctx
            .unless_cancelled(ctx.fetch.get(url, DOCUMENT_LIMIT))
            .await?;
        let actual = sha256_bytes(&bytes);
        if actual != *sha256 {
            return Err(StoreError::Checksum {
                what: url.clone(),
                expected: sha256.clone(),
                actual,
            });
        }
        let path = tree.join(name);
        std::fs::write(&path, bytes).map_err(|err| io(&path, err))?;
    }
    (ctx.progress)(InstallPhase::Unpacking);
    let npm = which::which("npm")
        .map_err(|_| StoreError::Other("npm is not installed (Node.js is needed)".to_owned()))?;
    log.line(format!("{} ci --ignore-scripts", npm.display()));
    let mut command = crate::process::tokio_command(&npm);
    command
        .args([
            "ci",
            "--ignore-scripts",
            "--omit=dev",
            "--include=optional",
            "--no-fund",
            "--no-audit",
            "--progress=false",
        ])
        .current_dir(tree)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = crate::process::spawn_retrying_exec_busy(|| command.spawn())
        .await
        .map_err(|err| StoreError::Other(format!("cannot run {}: {err}", npm.display())))?;
    let output = ctx
        .unless_cancelled(async {
            tokio::time::timeout(NPM_TIMEOUT, child.wait_with_output())
                .await
                .map_err(|_| StoreError::Other("npm ci did not finish in 15 minutes".to_owned()))?
                .map_err(|err| StoreError::Other(format!("npm ci: {err}")))
        })
        .await?;
    log.line(String::from_utf8_lossy(&output.stdout));
    log.line(String::from_utf8_lossy(&output.stderr));
    if !output.status.success() {
        return Err(StoreError::Other(format!(
            "npm ci exited with {}: {}",
            output.status,
            shown(&String::from_utf8_lossy(&output.stderr))
        )));
    }
    // npm's `.bin` links point into the tree; nothing may point out of it.
    check_links(tree)?;
    Ok("node_modules/.bin/pi".to_owned())
}

/// Downloads `artifact` to `dest` and checks size and sha256. The fallback
/// address is for a download that can't be had from the first; a disk that
/// can't take the file ends it. A mismatch is never looked for elsewhere,
/// but a file put together from several answers is fetched once more in one.
pub(super) async fn download_verified(
    artifact: &Artifact,
    dest: &Path,
    ctx: &InstallContext<'_>,
    log: &mut InstallLog,
) -> Result<(), StoreError> {
    let progress = |at: Transfer| {
        let (done, total) = (at.done, at.total.or(artifact.size));
        (ctx.progress)(if at.retrying {
            InstallPhase::Retrying { done, total }
        } else {
            InstallPhase::Downloading { done, total }
        })
    };
    let mut failure: Option<FetchError> = None;
    let mut downloaded_again = false;
    let urls = [Some(&artifact.url), artifact.fallback_url.as_ref()];
    for url in urls.into_iter().flatten() {
        loop {
            log.line(format!("download {url}"));
            let transfer = ctx.fetch.download(url, dest, artifact.size, &progress);
            let downloaded = match ctx.unless_cancelled(transfer).await {
                Ok(downloaded) => downloaded,
                Err(StoreError::Fetch(err)) if !matches!(err, FetchError::Io { .. }) => {
                    log.line(err.to_string());
                    failure = Some(err);
                    break;
                }
                Err(err) => return Err(err),
            };
            log.line(format!("{} bytes", downloaded.size));
            (ctx.progress)(InstallPhase::Verifying);
            let checked =
                verify_file(dest, &artifact.sha256, artifact.size, &artifact.file_name).await;
            ctx.go_on()?;
            match checked {
                Err(err @ StoreError::Checksum { .. })
                    if downloaded.resumed && !downloaded_again =>
                {
                    log.line(format!("{err}; downloading it again in one piece"));
                    downloaded_again = true;
                }
                checked => {
                    checked?;
                    log.line(format!("sha256 {} matches", artifact.sha256));
                    return Ok(());
                }
            }
        }
    }
    Err(match failure {
        Some(err) => StoreError::Fetch(err),
        None => StoreError::Other("nothing to download".to_owned()),
    })
}

async fn verify_file(
    path: &Path,
    sha256: &str,
    size: Option<u64>,
    what: &str,
) -> Result<(), StoreError> {
    let (actual, length) = file_sha256(path.to_path_buf()).await?;
    if let Some(expected) = size {
        if expected != length {
            return Err(StoreError::Size {
                what: what.to_owned(),
                expected,
                actual: length,
            });
        }
    }
    if actual != sha256 {
        return Err(StoreError::Checksum {
            what: what.to_owned(),
            expected: sha256.to_owned(),
            actual,
        });
    }
    Ok(())
}

/// The file's sha256 (lower-case hex) and length.
async fn file_sha256(path: PathBuf) -> Result<(String, u64), StoreError> {
    tokio::task::spawn_blocking(move || hash_file(&path))
        .await
        .map_err(|err| StoreError::Other(format!("hashing stopped: {err}")))?
}

pub(crate) fn hash_file(path: &Path) -> Result<(String, u64), StoreError> {
    let mut file = std::fs::File::open(path).map_err(|err| io(path, err))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut length = 0_u64;
    loop {
        let read = file.read(&mut buffer).map_err(|err| io(path, err))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        length += read as u64;
    }
    Ok((format!("{:x}", hasher.finalize()), length))
}

pub(crate) fn sha256_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

async fn copy_file(from: PathBuf, to: PathBuf) -> Result<(), StoreError> {
    tokio::task::spawn_blocking(move || {
        std::fs::copy(&from, &to)
            .map(|_| ())
            .map_err(|err| io(&from, err))
    })
    .await
    .map_err(|err| StoreError::Other(format!("copying stopped: {err}")))?
}

async fn unpack(kind: ArtifactKind, archive: PathBuf, dest: PathBuf) -> Result<(), StoreError> {
    tokio::task::spawn_blocking(move || unpack_blocking(kind, &archive, &dest))
        .await
        .map_err(|err| StoreError::Other(format!("unpacking stopped: {err}")))?
}

/// A package being read, which remembers that reading failed. The archive
/// matched its sha256, so that is damage in the package, while any other
/// error of the same call is about writing it out.
struct PackageReader<'a, R> {
    inner: R,
    damaged: &'a Cell<bool>,
}

impl<R: Read> Read for PackageReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf).inspect_err(|err| {
            if err.kind() != std::io::ErrorKind::Interrupted {
                self.damaged.set(true);
            }
        })
    }
}

/// Unpacks into `dest`, refusing anything that could reach outside it: an
/// absolute or `..` path, a link whose target leaves `dest`, a device or
/// fifo. Every link is checked again once unpacked ([`check_links`]).
pub(super) fn unpack_blocking(
    kind: ArtifactKind,
    archive: &Path,
    dest: &Path,
) -> Result<(), StoreError> {
    std::fs::create_dir_all(dest).map_err(|err| io(dest, err))?;
    let file = std::fs::File::open(archive).map_err(|err| io(archive, err))?;
    match kind {
        ArtifactKind::TarGz => unpack_tar(archive, file, dest)?,
        ArtifactKind::Zip => unpack_zip(archive, file, dest)?,
        ArtifactKind::Binary => {}
    }
    check_links(dest)
}

fn unpack_tar(archive: &Path, file: std::fs::File, dest: &Path) -> Result<(), StoreError> {
    let failed = |reason: String| StoreError::Unpack(format!("{}: {reason}", archive.display()));
    let damaged = Cell::new(false);
    let mut reader = tar::Archive::new(PackageReader {
        inner: flate2::read::GzDecoder::new(file),
        damaged: &damaged,
    });
    let entries = reader.entries().map_err(|err| failed(err.to_string()))?;
    for entry in entries {
        let mut entry = entry.map_err(|err| failed(err.to_string()))?;
        let kind = entry.header().entry_type();
        if kind.is_pax_global_extensions()
            || kind.is_pax_local_extensions()
            || kind.is_gnu_longname()
            || kind.is_gnu_longlink()
        {
            continue;
        }
        let path = entry
            .path()
            .map_err(|err| failed(err.to_string()))?
            .into_owned();
        let Some(relative) = enclosed(&path) else {
            return Err(failed(format!("{} leaves the archive", path.display())));
        };
        if relative.as_os_str().is_empty() {
            // The archive's own `./`.
            continue;
        }
        if kind.is_symlink() || kind.is_hard_link() {
            let target = entry
                .link_name()
                .map_err(|err| failed(err.to_string()))?
                .map(Cow::into_owned)
                .ok_or_else(|| failed(format!("{} links to nothing", path.display())))?;
            // A symlink's target is relative to its folder, a hard link's
            // to the archive's root.
            let base = if kind.is_symlink() {
                relative.parent().unwrap_or(Path::new(""))
            } else {
                Path::new("")
            };
            if !link_stays_inside(base, &target) {
                return Err(failed(format!(
                    "{} links outside the package, to {}",
                    path.display(),
                    target.display()
                )));
            }
        } else if !is_plain_entry(kind) {
            return Err(failed(format!(
                "{} is not a file, a folder or a link",
                path.display()
            )));
        }
        let unpacked = entry.unpack_in(dest).map_err(|err| {
            if damaged.get() {
                failed(err.to_string())
            } else {
                io(&dest.join(&relative), err)
            }
        })?;
        if !unpacked {
            return Err(failed(format!("{} leaves the archive", path.display())));
        }
    }
    Ok(())
}

fn is_plain_entry(kind: tar::EntryType) -> bool {
    kind.is_file() || kind.is_contiguous() || kind.is_gnu_sparse() || kind.is_dir()
}

/// Files and folders only (Pi's Windows build has no links).
fn unpack_zip(archive: &Path, file: std::fs::File, dest: &Path) -> Result<(), StoreError> {
    let failed = |reason: String| StoreError::Unpack(format!("{}: {reason}", archive.display()));
    let damaged = Cell::new(false);
    let mut reader = zip::ZipArchive::new(file).map_err(|err| failed(err.to_string()))?;
    for index in 0..reader.len() {
        let mut member = reader
            .by_index(index)
            .map_err(|err| failed(err.to_string()))?;
        let Some(relative) = member.enclosed_name() else {
            return Err(failed(format!("entry {index} leaves the archive")));
        };
        if member.is_symlink() {
            return Err(failed(format!("{} is a link", relative.display())));
        }
        let out = dest.join(&relative);
        if member.is_dir() {
            std::fs::create_dir_all(&out).map_err(|err| io(&out, err))?;
            continue;
        }
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|err| io(parent, err))?;
        }
        let mut written = std::fs::File::create(&out).map_err(|err| io(&out, err))?;
        let mut member = PackageReader {
            inner: &mut member,
            damaged: &damaged,
        };
        std::io::copy(&mut member, &mut written).map_err(|err| {
            if damaged.get() {
                failed(format!("{}: {err}", relative.display()))
            } else {
                io(&out, err)
            }
        })?;
    }
    Ok(())
}

/// `path` without its `.` parts; `None` when it is absolute or has `..`.
fn enclosed(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

/// Whether a link in `base` (a relative folder, `..`-free) to `target`
/// stays under the archive's root, read lexically.
fn link_stays_inside(base: &Path, target: &Path) -> bool {
    let mut depth = base.components().count();
    for component in target.components() {
        match component {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    true
}

/// Every link under `root` must lead to something that exists inside it,
/// links followed.
fn check_links(root: &Path) -> Result<(), StoreError> {
    let canonical_root = std::fs::canonicalize(root).map_err(|err| io(root, err))?;
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let entries = std::fs::read_dir(&folder).map_err(|err| io(&folder, err))?;
        for entry in entries {
            let entry = entry.map_err(|err| io(&folder, err))?;
            let path = entry.path();
            let kind = entry.file_type().map_err(|err| io(&path, err))?;
            if kind.is_symlink() {
                let inside = std::fs::canonicalize(&path)
                    .is_ok_and(|real| real.starts_with(&canonical_root));
                if !inside {
                    return Err(StoreError::Unpack(format!(
                        "{} links outside the package or to nothing",
                        path.display()
                    )));
                }
            } else if kind.is_dir() {
                folders.push(path);
            }
        }
    }
    Ok(())
}

/// The one folder an archive wraps everything in (Pi's `pi/`), if that is
/// all it holds.
fn single_folder(dir: &Path) -> Option<PathBuf> {
    let mut entries = std::fs::read_dir(dir).ok()?.flatten();
    let only = entries.next()?;
    if entries.next().is_some() {
        return None;
    }
    let kind = only.file_type().ok()?;
    kind.is_dir().then(|| only.path())
}

fn set_executable(path: &Path) -> Result<(), StoreError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .map_err(|err| io(path, err))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// The Claude binaries inside old claude-agent-acp installs under the given
/// npm prefixes (`<prefix>/lib/node_modules` or, on Windows,
/// `<prefix>/node_modules`): the bundled SDK's platform package, found the
/// way node finds it, with the version the SDK names.
pub fn claude_adapter_binaries(npm_prefixes: &[PathBuf], platform: Platform) -> Vec<AdapterBinary> {
    let platform_package = format!("{CLAUDE_AGENT_SDK_PACKAGE}-{}", platform.claude_key());
    let mut found: Vec<AdapterBinary> = Vec::new();
    for adapter in global_packages(npm_prefixes, CLAUDE_AGENT_ACP_PACKAGE) {
        let Some(sdk) = npm_package::resolve_from(&adapter, CLAUDE_AGENT_SDK_PACKAGE) else {
            continue;
        };
        let Some(version) = npm_package::field(&sdk, "claudeCodeVersion")
            .filter(|version| Version::parse(version).is_some())
        else {
            continue;
        };
        let Some(package) = npm_package::resolve_from(&sdk, &platform_package) else {
            continue;
        };
        let path = package.join(platform.exe("claude"));
        if path.is_file() && !found.iter().any(|binary| binary.path == path) {
            found.push(AdapterBinary { path, version });
        }
    }
    found
}

/// The newest OpenCode Codeg downloaded to run it over ACP.
pub fn downloaded_opencode() -> Option<AdapterBinary> {
    let cli = Cli::OpenCode;
    match binary_cache::find_best_cached_binary_for_agent(cli.agent_type(), cli.name()) {
        Ok(found) => found.map(|(path, version)| AdapterBinary { path, version }),
        Err(err) => {
            tracing::warn!(
                target: "codeg_lib::runtime_store::install",
                "cannot look for an OpenCode downloaded earlier: {err}"
            );
            None
        }
    }
}

/// [`detect`], for what a launch runs and what readiness shows of it. When
/// there is no OpenCode to run, the one Codeg downloaded to run it over ACP
/// is taken over first ([`RuntimeStore::adopt_opencode`]), so an update of
/// Codeg neither takes the agent away nor downloads it again. One Codeg can't
/// drive is listed as its copy, with the reason.
pub async fn detect_or_adopt(request: &DetectRequest<'_>) -> Detection {
    detect_or_adopt_from(request, downloaded_opencode).await
}

pub(super) async fn detect_or_adopt_from(
    request: &DetectRequest<'_>,
    downloaded: impl FnOnce() -> Option<AdapterBinary> + Send + 'static,
) -> Detection {
    let mut detection = detect(request).await;
    // A program the user named is used as it is, or not at all.
    let named = detection
        .candidates
        .first()
        .is_some_and(|candidate| candidate.origin == CliOrigin::Explicit);
    if request.cli != Cli::OpenCode
        || detection.chosen.is_some()
        || named
        || !request.source.allows_managed()
        || request.store.active(request.cli).is_some()
    {
        return detection;
    }
    // Before the look: what is removed from here on isn't put back.
    let removals = request.store.removals(request.cli);
    let Ok(Some(binary)) = tokio::task::spawn_blocking(downloaded).await else {
        return detection;
    };
    if let Some((verdict, why)) = rejection(request.cli, &binary.version, request.compat) {
        detection.candidates.push(CliCandidate {
            path: binary.path.to_string_lossy().into_owned(),
            version: Some(binary.version),
            origin: CliOrigin::Managed,
            verdict,
            detail: Some(why),
        });
        return detection;
    }
    if request.store.is_passed_over(&binary.path) {
        return detection;
    }
    let fetch = HttpFetch::default();
    let progress = |_: InstallPhase| {};
    let ctx = InstallContext {
        fetch: &fetch,
        compat: request.compat,
        platform: request.host.platform,
        signature: None,
        progress: &progress,
        cancel: CancellationToken::new(),
    };
    match request.store.adopt_opencode(&binary, removals, &ctx).await {
        Ok(_) => detect(request).await,
        Err(StoreError::Superseded { .. }) => detection,
        Err(_) => {
            request.store.pass_over(binary.path);
            detection
        }
    }
}

/// Whether the npm package that earlier releases ran `cli` through is
/// installed under one of `npm_prefixes`. OpenCode had none.
pub fn has_old_adapter(cli: Cli, npm_prefixes: &[PathBuf]) -> bool {
    let adapter = match cli {
        Cli::Claude => CLAUDE_AGENT_ACP_PACKAGE,
        Cli::Codex => CODEX_ACP_PACKAGE,
        Cli::Pi => PI_ACP_PACKAGE,
        Cli::OpenCode => return false,
    };
    !global_packages(npm_prefixes, adapter).is_empty()
}

/// The folders of the package `name`, installed globally under `npm_prefixes`.
fn global_packages(npm_prefixes: &[PathBuf], name: &str) -> Vec<PathBuf> {
    npm_prefixes
        .iter()
        .flat_map(|prefix| [prefix.join("lib").join("node_modules"), prefix.join("node_modules")])
        .map(|modules| name.split('/').fold(modules, |dir, part| dir.join(part)))
        .filter(|package| npm_package::is_package(package, name))
        .collect()
}
