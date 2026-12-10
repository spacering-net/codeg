//! Runtime and lifecycle contracts (plan §4, §5, §9.3, §10.3, §11.4.1
//! "运行时和生命周期").
//!
//! Who implements what:
//!
//! | Trait / type | Implemented by | Used by |
//! |---|---|---|
//! | [`ExtensionLifecycle`] | R1's coordinator only (`codeg/extensions/runtime/coordinator.rs`) | I0 (start, revoke, migrate), P1, P2, H, EV, G0 (`ensure_running`) |
//! | [`ActivationSource`] | R1's coordinator | U2, H, EV, G0, P1, P2, P3 |
//! | [`TransportLifecycle`] | R2 | R1 (hands it each process as a [`ProcessAttachment`]) |
//! | [`RuntimeHandle`] | R2 (one per attached process) | H, EV, U2, P2, R1, M3 |
//! | [`InboundDispatcher`] | G0 | R2 (process calls), FR (iframe calls) |
//! | [`DevLinkReload`] | I0 | R1's file watcher |
//! | [`SwitchToken`] | concrete; minted by I0 | R1 checks it when publishing |
//!
//! # Activation lifecycle
//!
//! I0 owns state switches. Under its switch ownership of an instance it mints
//! a [`SwitchToken`] and calls [`ExtensionLifecycle::start`]. The coordinator
//! mints a fresh [`ActivationId`], starts the process when the extension is
//! resident (it declares hooks, events, a status bar or a nav badge, plan §5),
//! waits for the handshake, and publishes the activation through
//! [`crate::gate::RevocationGate::publish`], checking the token in that same
//! critical section. On-demand extensions are published without a process;
//! the first command, panel request, tool call or iframe call starts it
//! through [`ExtensionLifecycle::ensure_running`].
//!
//! To stop, I0 revokes the token first (so a start in progress cannot publish
//! any more) and then calls [`ExtensionLifecycle::revoke_and_drain`]. Crash
//! restarts keep the activation; enable, reload and update mint a new one.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::api::logging::LogLevel;
use crate::capability::Capability;
use crate::error::ExtError;
use crate::gate::{ExpectedActivation, RevokeError};
use crate::ids::{
    ActivationId, ActivationRef, ContentSha256, ExtensionId, InstanceId, LinkGeneration,
};
use crate::manifest::Manifest;
use crate::protocol::InitializeResult;

// ---------------------------------------------------------------------------
// What an activation runs
// ---------------------------------------------------------------------------

/// How an extension process runs (the `mode` of `initialize`, plan §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum RunMode {
    /// Normal operation.
    #[default]
    Normal,
    /// Settings migration after an update (plan §3.2): the process only
    /// answers `settings/migrate`, sees no secret values, contributes nothing
    /// and may only call `log` and `settings/get`.
    Migrate,
}

/// Which bytes an activation runs.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Revision {
    /// An installed revision, named by its tree hash.
    Installed {
        /// The revision's tree hash (its directory name).
        content_sha256: ContentSha256,
    },
    /// A linked development folder, as of one link generation.
    Dev {
        /// The link's generation.
        link_generation: LinkGeneration,
    },
}

/// The settings an activation starts with, as `initialize.settings` carries
/// them.
///
/// In [`RunMode::Normal`] `values` holds secret values too; in
/// [`RunMode::Migrate`] it never does. `Debug` prints keys only, so the
/// values cannot reach a log by accident; never log `values` yourself.
#[derive(Clone, Default, PartialEq)]
pub struct LaunchSettings {
    /// Setting values by key.
    pub values: Map<String, Value>,
    /// Keys of secret settings that have a value (`setSecretKeys`).
    pub set_secret_keys: BTreeSet<String>,
}

impl fmt::Debug for LaunchSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchSettings")
            .field("keys", &self.values.keys().collect::<Vec<_>>())
            .field("set_secret_keys", &self.set_secret_keys)
            .finish()
    }
}

/// Everything the coordinator needs to start one activation (or one
/// migration run) of an instance. Built by I0 from the install record (or the
/// development link), after the eligibility checks passed.
#[derive(Debug, Clone)]
pub struct ActivationSpec {
    /// Which copy of which extension.
    pub instance: InstanceId,
    /// Which bytes.
    pub revision: Revision,
    /// The package root: `installs/<ext_id>/<contentSha256>/`, or the linked
    /// folder. Manifest paths (`runtime.main`, `bin/…`, `mcp/…`) are relative
    /// to it.
    pub package_dir: PathBuf,
    /// The instance's data directory (`data/<ext_id>/` or
    /// `data/dev/<ext_id>/`), from `crate::layout`.
    pub data_dir: PathBuf,
    /// The revision's manifest, validated.
    pub manifest: Arc<Manifest>,
    /// The capabilities the user granted.
    pub granted: BTreeSet<Capability>,
    /// The settings to start with.
    pub settings: LaunchSettings,
    /// Normal operation or settings migration.
    pub mode: RunMode,
}

/// A published activation, as the rest of the host sees it.
#[derive(Debug, Clone)]
pub struct ActiveExtension {
    /// Which instance and which activation.
    pub activation: ActivationRef,
    /// Which bytes it runs.
    pub revision: Revision,
    /// The package root.
    pub package_dir: PathBuf,
    /// The instance's data directory.
    pub data_dir: PathBuf,
    /// The revision's manifest.
    pub manifest: Arc<Manifest>,
    /// The granted capabilities.
    pub granted: BTreeSet<Capability>,
}

impl ActiveExtension {
    /// The instance.
    pub fn instance(&self) -> &InstanceId {
        &self.activation.instance
    }

    /// Whether `capability` was granted.
    pub fn has_capability(&self, capability: Capability) -> bool {
        self.granted.contains(&capability)
    }
}

/// Every published activation, at one moment.
#[derive(Debug, Clone, Default)]
pub struct ActivationSet {
    /// Increases with every change; two sets with the same version are the
    /// same set.
    pub version: u64,
    /// The active extensions.
    pub active: BTreeMap<InstanceId, Arc<ActiveExtension>>,
}

impl ActivationSet {
    /// The active extension of `instance`.
    pub fn get(&self, instance: &InstanceId) -> Option<&Arc<ActiveExtension>> {
        self.active.get(instance)
    }

    /// Whether `activation` is the published activation of its instance.
    pub fn is_current(&self, activation: &ActivationRef) -> bool {
        self.active
            .get(&activation.instance)
            .is_some_and(|active| active.activation.activation == activation.activation)
    }

    /// The active extensions in hook chain order: by extension id, the
    /// installed copy before the development link (plan §7.1).
    pub fn in_chain_order(&self) -> Vec<Arc<ActiveExtension>> {
        let mut all: Vec<Arc<ActiveExtension>> = self.active.values().cloned().collect();
        all.sort_by(|a, b| {
            a.instance()
                .extension_id()
                .cmp(b.instance().extension_id())
                .then_with(|| a.instance().is_dev().cmp(&b.instance().is_dev()))
        });
        all
    }

    /// How many extensions are active.
    pub fn len(&self) -> usize {
        self.active.len()
    }

    /// Whether none is.
    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }
}

/// Where the current set of activations comes from (U2, H, EV, G0 and the
/// ACP-side implementations read it). Implemented by R1's coordinator.
///
/// The set changes after the gate does: a new activation is published in the
/// [`crate::gate::RevocationGate`] first and appears here right after; a
/// revoked one is revoked in the gate first. Whatever acts on an activation
/// still goes through the gate.
pub trait ActivationSource: Send + Sync {
    /// The current set. Cheap; safe under any lock.
    fn current(&self) -> Arc<ActivationSet>;

    /// A receiver that observes every later set. Intermediate sets may be
    /// skipped when changes come quickly: diff against the set seen last.
    fn subscribe(&self) -> watch::Receiver<Arc<ActivationSet>>;
}

// ---------------------------------------------------------------------------
// Switch token
// ---------------------------------------------------------------------------

/// I0's proof of switch ownership of one instance (plan §10.3 step 7,
/// §11.4.1).
///
/// I0 mints one per state switch it runs and keeps a clone; when the switch
/// loses ownership (the user disables, uninstalls or unlinks meanwhile), I0
/// calls [`SwitchToken::revoke`]. The coordinator checks the token inside
/// [`crate::gate::RevocationGate::publish`] and gives up a start in progress
/// once [`SwitchToken::revoked`] fires. Clones share state.
#[derive(Clone)]
pub struct SwitchToken {
    instance: InstanceId,
    revoked: CancellationToken,
}

impl SwitchToken {
    /// A new, valid token for a switch of `instance`.
    pub fn new(instance: InstanceId) -> Self {
        Self {
            instance,
            revoked: CancellationToken::new(),
        }
    }

    /// The instance the switch is about.
    pub fn instance(&self) -> &InstanceId {
        &self.instance
    }

    /// Whether the switch still owns the instance.
    pub fn is_valid(&self) -> bool {
        !self.revoked.is_cancelled()
    }

    /// Ends the switch's ownership. Idempotent.
    pub fn revoke(&self) {
        self.revoked.cancel();
    }

    /// Completes when the token is revoked (at once if it already is). Cancel
    /// safe.
    pub async fn revoked(&self) {
        self.revoked.cancelled().await;
    }

    /// `Ok` while valid, [`LifecycleError::SwitchRevoked`] after: the check to
    /// pass to [`crate::gate::RevocationGate::publish`].
    pub fn check(&self) -> Result<(), LifecycleError> {
        if self.is_valid() {
            Ok(())
        } else {
            Err(LifecycleError::SwitchRevoked {
                instance: self.instance.clone(),
            })
        }
    }
}

impl fmt::Debug for SwitchToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SwitchToken")
            .field("instance", &self.instance)
            .field("valid", &self.is_valid())
            .finish()
    }
}

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

/// Why an activation is being revoked (logs, and the frontend's activation
/// change delta).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum RevokeReason {
    /// The user disabled the extension.
    Disabled,
    /// The extension is being uninstalled.
    Uninstalled,
    /// An update or a source replacement is switching revisions.
    Updated,
    /// A local development link is reloading.
    Reloaded,
    /// The development link was removed.
    Unlinked,
    /// The installed copy is paused while a development link of the same id
    /// runs.
    Paused,
    /// The official revision was suspended.
    Suspended,
    /// The official revision's approval was withdrawn.
    ApprovalWithdrawn,
    /// Codeg is shutting down.
    Shutdown,
    /// The activation failed (eligibility, settings or start).
    Failed,
}

/// What [`ExtensionLifecycle::start`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartOutcome {
    /// The published activation.
    pub activation: ActivationRef,
    /// Whether a process was started (resident extensions). On-demand
    /// extensions start on first use.
    pub process_started: bool,
}

/// What [`ExtensionLifecycle::revoke_and_drain`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokeOutcome {
    /// The activation that was revoked; `None` when nothing was current and
    /// [`ExpectedActivation::Current`] was asked for.
    pub revoked: Option<ActivationRef>,
    /// How many in-flight items were cancelled and drained.
    pub drained: usize,
    /// Whether the process (group or Job) had to be killed after the stop
    /// budget ran out.
    pub forced: bool,
}

/// How a state switch noted with [`ExtensionLifecycle::switch_began`] ended
/// (E2Efix5; CCR E2Efix5-1). One terminal outcome per switch, given when the
/// installer releases it (a failed attempt followed by a rollback that
/// started ends `Done`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SwitchEnd {
    /// Nothing is left to wait for: the switch published a new activation,
    /// or none is coming (a stop took the switch over, the eligibility check
    /// refused it, or it did not start anything). A hook chain that waited
    /// for it leaves it out unless a new activation is current.
    Done,
    /// The switch took the extension down and did not bring it back (a start
    /// failed, or the switch failed after the old activation was revoked).
    /// A hook chain that waited for it applies the extension's `onError`.
    Failed,
}

/// What [`ExtensionLifecycle::replace_settings`] found (plan deltas D91).
#[derive(Clone)]
pub enum SettingsDelivery {
    /// A process of the activation is attached and its connection is open:
    /// the caller sends it `settings/changed` through this handle.
    Running(Arc<dyn RuntimeHandle>),
    /// No process is attached: there is nothing for the caller to send. A
    /// later start uses the new settings; a start already in progress, which
    /// read the old ones, is sent `settings/changed` by the lifecycle once it
    /// is attached.
    NotRunning,
}

impl fmt::Debug for SettingsDelivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SettingsDelivery::Running(handle) => {
                f.debug_tuple("Running").field(handle.activation()).finish()
            }
            SettingsDelivery::NotRunning => f.write_str("NotRunning"),
        }
    }
}

/// The input of a settings migration run (plan §3.2, §4 `settings/migrate`).
#[derive(Debug, Clone, PartialEq)]
pub struct MigrationRequest {
    /// The settings version the kept values were written under.
    pub from_version: u32,
    /// The kept values, without any secret field.
    pub value: Map<String, Value>,
    /// Keys of secret settings that have a value.
    pub set_secret_keys: BTreeSet<String>,
}

/// Why a lifecycle operation failed.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum LifecycleError {
    /// The switch token was revoked: the switch lost ownership. Nothing was
    /// published.
    #[error("the state switch of extension {instance} was taken over")]
    SwitchRevoked {
        /// The instance.
        instance: InstanceId,
    },
    /// The expected activation was not current; nothing was revoked.
    #[error(transparent)]
    Revoke(#[from] RevokeError),
    /// The instance already has a current activation; revoke it first.
    #[error("extension {instance} is already active (activation {current})")]
    AlreadyActive {
        /// The instance.
        instance: InstanceId,
        /// Its current activation.
        current: ActivationId,
    },
    /// The activation is not (or no longer) published.
    #[error("extension activation {activation} is not active")]
    NotActive {
        /// The activation.
        activation: ActivationRef,
    },
    /// The extension has no `runtime`, so there is no process to run.
    #[error("extension {instance} has no runtime")]
    NoRuntime {
        /// The instance.
        instance: InstanceId,
    },
    /// No Node.js satisfying `runtime.node` was found (plan §5: marked "needs
    /// Node.js ≥ 20", never downloaded).
    #[error("extension {instance} needs Node.js {required}")]
    NodeUnavailable {
        /// The instance.
        instance: InstanceId,
        /// The manifest's `runtime.node` range.
        required: String,
        /// The version found, if any.
        found: Option<String>,
    },
    /// The process could not be started or did not complete the handshake.
    #[error("extension {instance} failed to start: {message}")]
    StartFailed {
        /// The instance.
        instance: InstanceId,
        /// What went wrong.
        message: String,
    },
    /// The migration run failed: the process failed, timed out, or returned
    /// something that is not an object.
    #[error("settings migration of extension {instance} failed: {message}")]
    MigrationFailed {
        /// The instance.
        instance: InstanceId,
        /// What went wrong.
        message: String,
    },
    /// Anything else, in the shared error vocabulary (also what skeletons
    /// return).
    #[error(transparent)]
    Ext(#[from] ExtError),
}

impl From<LifecycleError> for ExtError {
    fn from(error: LifecycleError) -> Self {
        let message = error.to_string();
        match error {
            LifecycleError::Ext(error) => error,
            LifecycleError::Revoke(error) => error.into(),
            LifecycleError::SwitchRevoked { .. } | LifecycleError::AlreadyActive { .. } => {
                ExtError::conflict(message)
            }
            LifecycleError::NoRuntime { .. } => ExtError::invalid_state(message),
            LifecycleError::MigrationFailed { .. } => ExtError::internal(message),
            LifecycleError::NotActive { .. }
            | LifecycleError::NodeUnavailable { .. }
            | LifecycleError::StartFailed { .. } => ExtError::unavailable(message),
        }
    }
}

/// What the runtime is doing for an instance (the extension list and the
/// CLI's `list` show it).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum RuntimeState {
    /// No process: not active, declarative, or on demand and idle.
    #[default]
    NotRunning,
    /// Starting and handshaking.
    Starting,
    /// Running.
    Running {
        /// The process id, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid: Option<u32>,
    },
    /// Restarting after a crash (at most 3 times: 0.5 s, 2 s, 5 s).
    Restarting {
        /// Which restart, from 1.
        attempt: u32,
    },
    /// Shutting down.
    Stopping,
    /// Crashed too often, or failed to start; stays stopped.
    Errored {
        /// What went wrong.
        message: String,
    },
    /// Needs a Node.js the host does not have.
    NeedsNode {
        /// The manifest's `runtime.node` range.
        required: String,
        /// The version found, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        found: Option<String>,
    },
}

/// Starts, stops and migrates extension activations (plan §11.4.1). Only R1's
/// coordinator implements it; I0 drives it.
#[async_trait]
pub trait ExtensionLifecycle: Send + Sync {
    /// Activates `spec.instance` (with `spec.mode == RunMode::Normal`) on
    /// behalf of the switch holding `token`.
    ///
    /// Mints a fresh activation id; for a resident extension starts the
    /// process and completes the handshake; then publishes the activation
    /// in the gate with `token.check()` in the same critical section and
    /// updates the [`ActivationSource`]. Gives up (killing what it started)
    /// as soon as the token is revoked.
    ///
    /// Errors: [`LifecycleError::SwitchRevoked`] (nothing published),
    /// [`LifecycleError::AlreadyActive`] (revoke first),
    /// [`LifecycleError::NodeUnavailable`], [`LifecycleError::StartFailed`].
    async fn start(
        &self,
        spec: ActivationSpec,
        token: SwitchToken,
    ) -> Result<StartOutcome, LifecycleError>;

    /// Revokes the instance's activation if it is `expected`, then drains it
    /// (plan §10.3 "运行期状态切换" steps 1–3): the gate stops accepting work
    /// for it and cancels in-flight items, contributions are withdrawn, the
    /// transport is drained (`shutdown`, then `exit`, 2 s), the process group
    /// or Job is ended (killed after 5 s), and the MCP servers and agent
    /// processes registered under it are ended. Returns when all of that is
    /// done.
    ///
    /// Errors: [`LifecycleError::Revoke`] when `expected` does not match
    /// (nothing revoked).
    async fn revoke_and_drain(
        &self,
        instance: &InstanceId,
        expected: ExpectedActivation,
        reason: RevokeReason,
    ) -> Result<RevokeOutcome, LifecycleError>;

    /// Runs `spec` (with `spec.mode == RunMode::Migrate`) in migration mode:
    /// starts the new revision's process, sends `settings/migrate`, ends the
    /// process, and returns the migrated value (an object; the caller
    /// validates it against the new schema and rejects secret fields).
    /// Publishes no activation; gives up when `token` is revoked.
    async fn run_migration(
        &self,
        spec: ActivationSpec,
        request: MigrationRequest,
        token: SwitchToken,
    ) -> Result<Map<String, Value>, LifecycleError>;

    /// Makes sure the process of `activation` runs and returns the handle
    /// bound to it (plan §11.4.1 "调用预约": call this outside the gate,
    /// then reserve the call inside a commit).
    ///
    /// For an on-demand extension that is not running, the spawn is
    /// committed through the gate (checked against `activation`, registered
    /// as in flight); the handshake runs outside it. No switch token is
    /// involved: it only serves the already published activation.
    ///
    /// Errors: [`LifecycleError::NotActive`], [`LifecycleError::NoRuntime`],
    /// [`LifecycleError::NodeUnavailable`], [`LifecycleError::StartFailed`].
    async fn ensure_running(
        &self,
        activation: &ActivationRef,
    ) -> Result<Arc<dyn RuntimeHandle>, LifecycleError>;

    /// Replaces the settings `activation` starts its processes with (plan
    /// deltas D91, after a settings write). Never starts a process.
    ///
    /// Under the same lock every start of the activation reads its spec
    /// under (the on-demand first start, the start after an idle reap, a
    /// crash restart), so each later start runs with `settings`. Returns the
    /// handle of the attached, open process, if any: the caller sends it
    /// `settings/changed` (`SettingsValues` of `settings.values`). A process
    /// still starting, which read the old settings, is not returned: the
    /// lifecycle sends it `settings/changed` itself once it is attached
    /// (after `initialized`), so it never runs on the old values unknowingly.
    ///
    /// Settings migration runs ([`RunMode::Migrate`]) are not touched: they
    /// are no activation and carry their own spec.
    ///
    /// Cheap and synchronous: one short lock, no await.
    ///
    /// Errors: [`LifecycleError::NotActive`] when `activation` is not (or no
    /// longer) the instance's published activation; nothing is replaced.
    fn replace_settings(
        &self,
        activation: &ActivationRef,
        settings: LaunchSettings,
    ) -> Result<SettingsDelivery, LifecycleError>;

    /// What the runtime is doing for `instance`. Cheap and synchronous.
    fn runtime_state(&self, instance: &InstanceId) -> RuntimeState;

    /// Whether `activation` is a settings migration run that is still live:
    /// [`ExtensionLifecycle::run_migration`] minted it and has not returned,
    /// the switch token it was given is still valid, and the lifecycle is
    /// not shutting down. The gateway admits a migrating process's calls
    /// (`log`, `settings/get`) with it, so a call that arrives after the
    /// switch lost ownership is refused at once, while the transport is
    /// still winding down.
    ///
    /// Cheap and synchronous: a brief lock, safe under any lock (it reads
    /// the token's state; it never waits). The default (no migration runs)
    /// refuses every migration call.
    fn migration_is_live(&self, activation: &ActivationRef) -> bool {
        let _ = activation;
        false
    }

    /// Adds a line from Codeg (`LogSource::Host`) to `instance`'s log, the
    /// one `extension logs` and `extension dev` follow: why the installer
    /// stopped an instance or keeps it stopped when the runtime cannot know
    /// (a development link whose grants changed, E2E-A L1). Not for secrets.
    ///
    /// Cheap and synchronous: a brief lock, safe to call under the
    /// installer's locks and switch ownership. The default keeps nothing.
    fn host_log(&self, instance: &InstanceId, level: LogLevel, message: &str) {
        let _ = (instance, level, message);
    }

    /// Notes that the state switch `switch` (the installer's lease serial,
    /// unique per installer) of `instance` is on its way to a new
    /// activation: a reload, restart, update, source replacement, enable,
    /// settings repair or rollback revokes the old activation (if any) and
    /// then starts a new one (E2Efix5, plan §7.1: an extension still starting
    /// is waited for at most 5 s, then its `onError` applies). Called before
    /// the old activation is revoked, and again before each start of the
    /// switch (harmless). Until [`ExtensionLifecycle::switch_ended`], while
    /// neither an activation of the instance is current nor a start of it
    /// is in progress, the hook chain waits for the instance; what stands in
    /// for it meanwhile (which hooks it declares, its `onError`) is the
    /// activation current when the switch was noted, else `coming` (what
    /// the switch is about to start, as far as the installer knows it
    /// before its checks), else what an earlier note of the same switch
    /// had.
    ///
    /// Cheap and synchronous: a brief lock, safe to call under the
    /// installer's locks and switch ownership. The default keeps nothing.
    fn switch_began(&self, instance: &InstanceId, switch: u64, coming: Option<&ActivationSpec>) {
        let _ = (instance, switch, coming);
    }

    /// Ends what [`ExtensionLifecycle::switch_began`] noted for `switch`
    /// (`end` says how). An end for another switch than the one noted, or
    /// for one already ended, changes nothing.
    ///
    /// Cheap and synchronous: a brief lock, safe to call under the
    /// installer's locks and switch ownership. The default keeps nothing.
    fn switch_ended(&self, instance: &InstanceId, switch: u64, end: SwitchEnd) {
        let _ = (instance, switch, end);
    }
}

// ---------------------------------------------------------------------------
// Talking to a running extension
// ---------------------------------------------------------------------------

/// How long one host → extension request may take, and what cancels it.
#[derive(Debug, Clone)]
pub struct RequestOptions {
    /// When the request times out: the host sends `$/cancelRequest` and the
    /// call fails with `timeout`.
    pub timeout: Duration,
    /// Cancels the request the same way, failing it with `unavailable`.
    pub cancel: Option<CancellationToken>,
}

impl RequestOptions {
    /// A request that times out after `timeout`.
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            timeout,
            cancel: None,
        }
    }

    /// The same options, also cancelled by `token`.
    #[must_use]
    pub fn cancelled_by(mut self, token: CancellationToken) -> Self {
        self.cancel = Some(token);
        self
    }
}

/// A host → extension request that has been queued and not yet answered:
/// the result end of [`RuntimeHandle::reserve_call`].
///
/// Await it (it is a future) or use [`PendingCall::wait_timeout`]. Dropping
/// it, or calling [`PendingCall::cancel`], cancels the request: a frame not
/// yet written is dropped, a written one is followed by `$/cancelRequest`.
/// A late answer is discarded.
pub struct PendingCall {
    rx: oneshot::Receiver<Result<Value, ExtError>>,
    cancel: CancellationToken,
    settled: bool,
}

/// The completing end of a [`PendingCall`], held by the transport (R2) or a
/// test double.
pub struct CallCompleter {
    tx: oneshot::Sender<Result<Value, ExtError>>,
    cancel: CancellationToken,
}

impl PendingCall {
    /// A pending call and its completer. `cancel` becomes the call's
    /// cancellation token: the completer side watches it.
    pub fn new(cancel: CancellationToken) -> (PendingCall, CallCompleter) {
        let (tx, rx) = oneshot::channel();
        (
            PendingCall {
                rx,
                cancel: cancel.clone(),
                settled: false,
            },
            CallCompleter { tx, cancel },
        )
    }

    /// The call's cancellation token.
    pub fn cancellation(&self) -> &CancellationToken {
        &self.cancel
    }

    /// Cancels the call; awaiting it afterwards yields whatever the transport
    /// settles it with (usually `unavailable`).
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// Waits for the answer, cancelling the call after `timeout` (then the
    /// error is `timeout`).
    pub async fn wait_timeout(mut self, timeout: Duration) -> Result<Value, ExtError> {
        let outcome = tokio::time::timeout(timeout, &mut self).await;
        match outcome {
            Ok(result) => result,
            Err(_elapsed) => {
                self.cancel();
                Err(ExtError::timeout(format!(
                    "the extension did not answer within {} ms",
                    timeout.as_millis()
                )))
            }
        }
    }
}

impl Future for PendingCall {
    type Output = Result<Value, ExtError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        match Pin::new(&mut this.rx).poll(cx) {
            Poll::Ready(Ok(result)) => {
                this.settled = true;
                Poll::Ready(result)
            }
            Poll::Ready(Err(_closed)) => {
                this.settled = true;
                Poll::Ready(Err(ExtError::unavailable(
                    "the extension runtime dropped the call without an answer",
                )))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for PendingCall {
    fn drop(&mut self) {
        if !self.settled {
            self.cancel.cancel();
        }
    }
}

impl fmt::Debug for PendingCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingCall")
            .field("settled", &self.settled)
            .field("cancelled", &self.cancel.is_cancelled())
            .finish()
    }
}

impl CallCompleter {
    /// Settles the call. `false` when the [`PendingCall`] is gone.
    pub fn complete(self, result: Result<Value, ExtError>) -> bool {
        self.tx.send(result).is_ok()
    }

    /// Whether the caller cancelled (or dropped) the call.
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// The call's cancellation token.
    pub fn cancellation(&self) -> &CancellationToken {
        &self.cancel
    }

    /// Whether the [`PendingCall`] was dropped.
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

impl fmt::Debug for CallCompleter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CallCompleter")
            .field("cancelled", &self.cancel.is_cancelled())
            .field("closed", &self.tx.is_closed())
            .finish()
    }
}

/// The write end of one running extension process, bound to one activation
/// (implemented by R2; obtained from [`ExtensionLifecycle::ensure_running`]).
///
/// Every frame goes through the process's single writer, in FIFO order;
/// before writing a request frame the writer commits "started writing"
/// through the gate, so frames of a revoked activation are never written.
/// Once the activation is revoked or the process is gone, every method fails
/// with `unavailable`.
#[async_trait]
pub trait RuntimeHandle: Send + Sync {
    /// The activation this handle writes for.
    fn activation(&self) -> &ActivationRef;

    /// Whether the transport still accepts frames.
    fn is_open(&self) -> bool;

    /// Sends a request and waits for its answer (plan §4), bounded by
    /// `options.timeout` and cancelled by `options.cancel`; on either the
    /// host sends `$/cancelRequest`. When the host-to-extension queue is
    /// full the request waits for a free slot (still bounded by the timeout
    /// and cancellation) instead of failing. Never hold a lock across it.
    ///
    /// Errors: the extension's own error as sent; `timeout`; `unavailable`
    /// (revoked, process gone, cancelled). Never `rate_limited`.
    async fn request(
        &self,
        method: &str,
        params: Value,
        options: RequestOptions,
    ) -> Result<Value, ExtError>;

    /// Queues a notification. Synchronous and never blocks; safe inside a
    /// gate commit.
    ///
    /// Errors: `unavailable` (revoked, process gone); `rate_limited` (queue
    /// full).
    fn notify(&self, method: &str, params: Value) -> Result<(), ExtError>;

    /// Queues a request synchronously and returns its [`PendingCall`]
    /// without waiting: the "call reservation" a gate `effect` can make
    /// (plan §11.4.1 "调用预约"). Await the pending call outside the gate.
    ///
    /// Errors (nothing is queued): `unavailable` (revoked, process gone);
    /// `rate_limited` (queue full).
    fn reserve_call(&self, method: &str, params: Value) -> Result<PendingCall, ExtError>;
}

// ---------------------------------------------------------------------------
// Handing a process to the transport
// ---------------------------------------------------------------------------

/// How an extension process ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessExit {
    /// The exit code, when it exited normally.
    pub code: Option<i32>,
    /// A description for logs, e.g. `exit status: 1` or `signal: 9`.
    pub description: String,
}

/// A freshly spawned extension process, handed by R1 to R2 (plan §11.4.1).
/// stderr stays with R1 (it is the extension's log).
pub struct ProcessAttachment {
    /// The activation the process serves.
    pub activation: ActivationRef,
    /// The process id, when known.
    pub pid: Option<u32>,
    /// The process's stdin: protocol frames out.
    pub stdin: Box<dyn AsyncWrite + Send + Unpin>,
    /// The process's stdout: protocol frames in.
    pub stdout: Box<dyn AsyncRead + Send + Unpin>,
    /// Resolves when the process has exited (the sender is dropped when R1
    /// loses track of it).
    pub exited: oneshot::Receiver<ProcessExit>,
}

impl fmt::Debug for ProcessAttachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProcessAttachment")
            .field("activation", &self.activation)
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

/// A process the transport has taken over and handshaken with.
pub struct AttachedRuntime {
    /// The handle bound to the activation.
    pub handle: Arc<dyn RuntimeHandle>,
    /// The extension's answer to `initialize` (plan §4): the handlers it
    /// registered and the initial status bar and navigation badge values.
    pub initialize_result: InitializeResult,
}

impl fmt::Debug for AttachedRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AttachedRuntime")
            .field("activation", self.handle.activation())
            .field("initialize_result", &self.initialize_result)
            .finish()
    }
}

/// Called by the transport exactly once per successful `initialize`: after the
/// extension's answer was parsed, before `initialized` is sent (plan deltas
/// D82). The coordinator publishes a resident extension's activation in it,
/// hands the process its in-flight item, and tells the contributions store, so
/// whatever the extension sends after `initialized` meets a current
/// activation.
///
/// Synchronous and quick; it calls the revocation gate, so the transport must
/// not hold any lock while calling it (the gate comes first in the lock
/// order). An `Err` refuses the process: the transport closes the connection
/// without sending `initialized`, and `attach` fails with that error. When the
/// handshake fails before the answer, the hook is dropped uncalled.
///
/// The hook running is not the end of the handshake: `attach` can still fail
/// after it (the process exits, or `initialized` is not written within the
/// 10 s), and then the caller undoes what the hook did (revokes the
/// activation it published).
pub type BeforeInitialized = Box<dyn FnOnce(&InitializeResult) -> Result<(), ExtError> + Send>;

/// The transport's side of a process's life (R2 implements, R1 calls).
#[async_trait]
pub trait TransportLifecycle: Send + Sync {
    /// Takes over a freshly spawned process's pipes and runs the handshake:
    /// `initialize` built from `spec` (settings, granted capabilities, mode),
    /// the extension's answer, `initialized`; at most 10 s, counted until
    /// `initialized` has been written. Calls and notifications the extension
    /// sends before that are held and handled afterwards.
    ///
    /// `before_initialized`, when given, runs between the extension's answer
    /// and `initialized` (see [`BeforeInitialized`]).
    ///
    /// After a crash R1 attaches the restarted process with the same
    /// activation; the previous transport of that activation is closed by
    /// then.
    async fn attach(
        &self,
        attachment: ProcessAttachment,
        spec: Arc<ActivationSpec>,
        before_initialized: Option<BeforeInitialized>,
    ) -> Result<AttachedRuntime, ExtError>;

    /// Winds the transport of `activation` down: fails what is still
    /// queued with `unavailable`, sends `shutdown` and waits up to `grace`
    /// for the answer, sends `exit`, and closes stdin. R1 ends the process
    /// afterwards. A no-op when nothing is attached.
    async fn drain(&self, activation: &ActivationRef, grace: Duration) -> Result<(), ExtError>;
}

// ---------------------------------------------------------------------------
// Calls from extensions
// ---------------------------------------------------------------------------

/// Where a call from an extension came from (the method table says which
/// methods each surface may call).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum CallSurface {
    /// The extension's process, over its stdio protocol.
    Process,
    /// One of its iframe panels, through the frame bridge.
    Frame,
}

/// Who is calling, as the gateway sees it (plan §6.1, §6.3). Built by the
/// transport (process calls) or the frame bridge (iframe calls) from the
/// authenticated connection, never from the request's own parameters.
#[derive(Debug, Clone)]
pub struct CallContext {
    /// The calling extension's instance and activation.
    pub activation: ActivationRef,
    /// Process or iframe.
    pub surface: CallSurface,
    /// The iframe instance, for [`CallSurface::Frame`].
    pub frame: Option<String>,
    /// Whether the call is made while handling a hook: when it arrives, it
    /// names a `hook/run` to its process that is still unanswered (a process
    /// that announced `hookScopedCalls`, API 1.4), or any `hook/run` to its
    /// process is unanswered (one that did not). Mutating methods then fail
    /// with `invalid_state` (plan §6.3).
    pub in_hook: bool,
    /// The process's mode; in [`RunMode::Migrate`] only `log` and
    /// `settings/get` are allowed.
    pub mode: RunMode,
    /// Fires when the extension cancels the call (`$/cancelRequest`) or its
    /// activation is revoked.
    pub cancel: CancellationToken,
}

impl CallContext {
    /// The calling instance.
    pub fn instance(&self) -> &InstanceId {
        &self.activation.instance
    }
}

/// Serves calls from extensions: the gateway (G0 implements; R2 and the
/// frame bridge call it).
#[async_trait]
pub trait InboundDispatcher: Send + Sync {
    /// Serves one request. The result, or the error, is sent back as the
    /// JSON-RPC response. The transport runs each request in its own task
    /// (at most 32 in flight per extension, 256 queued, then `rate_limited`),
    /// so this may take as long as the method needs.
    async fn dispatch(
        &self,
        ctx: CallContext,
        method: &str,
        params: Value,
    ) -> Result<Value, ExtError>;

    /// Handles one notification (`log`, `ui/panelPost`, `ui/statusBar`,
    /// `ui/navBadge`). Called one at a time per extension, in arrival order
    /// (panel state patches depend on it), so keep it short. Failures are
    /// logged, never answered.
    async fn notify(&self, ctx: CallContext, method: &str, params: Value);
}

// ---------------------------------------------------------------------------
// Local development reloads
// ---------------------------------------------------------------------------

/// A request to reload a local development link (plan §9.3, §11.4.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevLinkReloadRequest {
    /// The linked extension (its instance is `dev:<extension>`).
    pub extension: ExtensionId,
    /// The link generation the watcher was started for. I0 drops requests
    /// for any other generation.
    pub generation: LinkGeneration,
    /// The changed paths, when known (for logs).
    pub changed: Vec<PathBuf>,
}

/// Where R1's file watcher sends reload requests (I0 implements). The watcher
/// never restarts anything itself: I0 checks the link generation and the
/// grants under the instance's switch ownership, then restarts through
/// [`ExtensionLifecycle`] with a switch token, or drains the old activation
/// and keeps it stopped.
pub trait DevLinkReload: Send + Sync {
    /// Queues a reload. Synchronous and non-blocking; requests arriving in
    /// bursts may be coalesced.
    fn request_reload(&self, request: DevLinkReloadRequest);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn activation(id: &str, act: &str) -> ActivationRef {
        ActivationRef::new(
            id.parse().expect("valid instance id"),
            ActivationId::new(act).expect("valid activation id"),
        )
    }

    #[test]
    fn runtime_switch_token_revocation_is_shared_by_clones() {
        let token = SwitchToken::new("acme.board".parse().expect("valid instance"));
        let held_by_coordinator = token.clone();
        assert!(held_by_coordinator.is_valid());
        assert!(held_by_coordinator.check().is_ok());
        token.revoke();
        assert!(!held_by_coordinator.is_valid());
        assert_eq!(
            held_by_coordinator.check(),
            Err(LifecycleError::SwitchRevoked {
                instance: "acme.board".parse().expect("valid instance"),
            })
        );
    }

    #[tokio::test]
    async fn runtime_switch_token_revoked_future_completes() {
        let token = SwitchToken::new("acme.board".parse().expect("valid instance"));
        let waiter = token.clone();
        token.revoke();
        waiter.revoked().await;
    }

    #[tokio::test]
    async fn runtime_pending_call_resolves_with_the_completers_result() {
        let (pending, completer) = PendingCall::new(CancellationToken::new());
        assert!(!completer.is_cancelled());
        assert!(completer.complete(Ok(json!({ "ok": true }))));
        assert_eq!(pending.await, Ok(json!({ "ok": true })));
    }

    #[tokio::test]
    async fn runtime_pending_call_dropped_completer_is_unavailable() {
        let (pending, completer) = PendingCall::new(CancellationToken::new());
        drop(completer);
        let error = pending.await.expect_err("no answer");
        assert!(error.is(crate::error::ExtErrorCode::Unavailable));
    }

    #[tokio::test]
    async fn runtime_pending_call_drop_cancels_the_call() {
        let (pending, completer) = PendingCall::new(CancellationToken::new());
        drop(pending);
        assert!(completer.is_cancelled());
        assert!(completer.is_closed());
        assert!(!completer.complete(Ok(Value::Null)));
    }

    #[tokio::test(start_paused = true)]
    async fn runtime_pending_call_wait_timeout_cancels() {
        let (pending, completer) = PendingCall::new(CancellationToken::new());
        let error = pending
            .wait_timeout(Duration::from_secs(30))
            .await
            .expect_err("times out");
        assert!(error.is(crate::error::ExtErrorCode::Timeout));
        assert!(completer.is_cancelled());
    }

    #[tokio::test]
    async fn runtime_pending_call_settled_drop_does_not_cancel() {
        let token = CancellationToken::new();
        let (pending, completer) = PendingCall::new(token.clone());
        assert!(completer.complete(Ok(Value::Null)));
        assert_eq!(pending.await, Ok(Value::Null));
        assert!(!token.is_cancelled());
    }

    #[test]
    fn runtime_launch_settings_debug_hides_values() {
        let mut settings = LaunchSettings::default();
        settings
            .values
            .insert("token".to_owned(), json!("s3cr3t-value"));
        settings.set_secret_keys.insert("token".to_owned());
        let printed = format!("{settings:?}");
        assert!(printed.contains("token"));
        assert!(!printed.contains("s3cr3t-value"));
    }

    #[test]
    fn runtime_wire_enums() {
        assert_eq!(
            serde_json::to_value(RunMode::Migrate).expect("serialize"),
            json!("migrate")
        );
        assert_eq!(
            serde_json::to_value(RuntimeState::Running { pid: Some(7) }).expect("serialize"),
            json!({ "kind": "running", "pid": 7 })
        );
        assert_eq!(
            serde_json::to_value(RuntimeState::NotRunning).expect("serialize"),
            json!({ "kind": "notRunning" })
        );
        let revision = Revision::Dev {
            link_generation: LinkGeneration::new(3),
        };
        assert_eq!(
            serde_json::to_value(&revision).expect("serialize"),
            json!({ "kind": "dev", "linkGeneration": 3 })
        );
        assert_eq!(
            serde_json::to_value(RevokeReason::ApprovalWithdrawn).expect("serialize"),
            json!("approvalWithdrawn")
        );
        assert_eq!(
            serde_json::to_value(CallSurface::Frame).expect("serialize"),
            json!("frame")
        );
    }

    #[test]
    fn runtime_lifecycle_errors_map_to_ext_codes() {
        use crate::error::ExtErrorCode;
        let instance: InstanceId = "acme.board".parse().expect("valid instance");
        let cases = [
            (
                LifecycleError::SwitchRevoked {
                    instance: instance.clone(),
                },
                ExtErrorCode::Conflict,
            ),
            (
                LifecycleError::NotActive {
                    activation: activation("acme.board", "a1"),
                },
                ExtErrorCode::Unavailable,
            ),
            (
                LifecycleError::NoRuntime {
                    instance: instance.clone(),
                },
                ExtErrorCode::InvalidState,
            ),
            (
                LifecycleError::Ext(ExtError::not_implemented("R1")),
                ExtErrorCode::Unavailable,
            ),
        ];
        for (error, code) in cases {
            let ext: ExtError = error.into();
            assert!(ext.is(code), "{ext}");
        }
    }

    #[test]
    fn runtime_request_options_builder() {
        let token = CancellationToken::new();
        let options =
            RequestOptions::with_timeout(Duration::from_secs(3)).cancelled_by(token.clone());
        assert_eq!(options.timeout, Duration::from_secs(3));
        token.cancel();
        assert!(options.cancel.as_ref().is_some_and(|t| t.is_cancelled()));
    }
}
