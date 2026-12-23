//! Extensions, the Harness category `extension`: everything on the install
//! side (extensions plan §8.2 "设置密钥", §9.3, §10.3, §10.4, §11.4.1
//! "安装", "备份接口"; plan deltas D19–D41).
//!
//! [`ExtensionInstaller`] is the one entry point. The root crate builds it
//! once per process (inside `ExtensionHost`), with the extensions root it
//! computed (D25), the lifecycle coordinator (`ExtensionLifecycle`, stream
//! R1), the sources ([`Sources`], or a double) and the GitHub credentials the
//! root crate wraps around the forge accounts (D20). Tauri commands, Web
//! handlers and the CLI routes (`codeg/cli_run/extensions.rs`) only unpack
//! parameters and call it.
//!
//! # Files (owner after wave 0)
//!
//! | File | What | Owner |
//! |---|---|---|
//! | `mod.rs` | [`ExtensionInstaller`], [`ExtensionsCtx`], [`InstallError`] | integrator |
//! | [`store`] | `extensions.lock`, `records.json`, revision directories, settings snapshot files, staging, trash, startup recovery | I0 |
//! | [`install`] | preview (§10.3 steps 1–3), confirm (steps 4–8), the preview table | I0 |
//! | [`transition`] | switch ownership per instance, the activation entry point, stop intents, enable / disable / uninstall / restart, the revision switch (step 7), startup and shutdown | I0 |
//! | [`eligibility`] | the checks before any code runs: record, manifest, host and platform, settings | I0 |
//! | [`settings`] | `SettingsAccess`, settings snapshots, the migration of §3.2 | I0 |
//! | [`secrets_index`] | where secret values live ([`SecretBackend`]), the secret key index and the uninstall cleanup log | I0 |
//! | [`backup`] | `ExtensionsBackup` for stream BK | I0 |
//! | [`srn_status`] | official channel: which installs to ask SRN about, and what its kept answers say (shown only) | I0 |
//! | [`dev_link`] | local development links (`dev:<id>`), reload requests | I0 |
//! | [`update`] | update checks and update previews | I0 |
//! | [`view`] | list rows, the detail page, the one status of a row | I0 |
//! | [`sources`] | [`Sources`] (dispatch, real) and one file per source | integrator; I1–I5 per source |
//!
//! # Calls between the files
//!
//! ```text
//! mod.rs ─► view ─► store, eligibility, dev_link, update, transition (is_switching)
//!        ─► install::preview ─► sources (registry), store (staging), view (source view)
//!        ─► install::confirm ─► store (lock, records, place revision), secrets_index (replay cleanup),
//!                               transition (acquire, activate, switch_revision), eligibility
//!        ─► transition::switch_revision ─► settings::plan_switch ─► ExtensionLifecycle::run_migration
//!                                       ─► store (save records + snapshot in one write)
//!        ─► transition::{set_enabled, uninstall, restart} ─► store, secrets_index, ExtensionLifecycle
//!        ─► transition::activate ─► eligibility (+ settings::checked_launch_settings) ─► ExtensionLifecycle::start
//!        ─► transition::startup ─► store::recover, transition::replay_stop_intents,
//!                                   secrets_index::replay_all, transition::activate (each enabled)
//!        ─► dev_link ─► eligibility::check_dev, transition (acquire / take_over, activate, deactivate)
//!        ─► update ─► sources (check_update), install::preview
//!        ─► settings (InstallerSettings) ─► store, secrets_index, transition (switch ownership)
//!        ─► backup (ExtensionsBackupStore) ─► store (lock_blocking), secrets_index::replay_all
//! ```
//!
//! # Locks
//!
//! - **`extensions.lock`** ([`store::lock`]): the cross-process lock beside
//!   the extensions root (layout D25). Held for every write of
//!   `records.json`, of a revision directory, of a settings snapshot, and for
//!   every read-modify-write of the secret key index. Never nested inside
//!   another Harness lock (plugins, skills, MCP); a restore that needs
//!   several takes plugins → skills → extensions (D35). Not re-entrant.
//!   Never held while waiting for the network, for an extension process or
//!   for `ExtensionLifecycle::revoke_and_drain`.
//! - **Switch ownership** ([`transition::acquire`]): in memory, per
//!   instance. One state switch at a time per extension (install, update,
//!   source replacement, enable, restart, development link, reload, settings
//!   repair). A stop (disable, uninstall, unlink) takes it over:
//!   the running switch's `SwitchToken` is revoked and the switch gives up.
//!   Held across awaits (the token is the proof), never across a lock wait
//!   of `extensions.lock` in the other order.

pub mod backup;
pub mod dev_link;
pub mod eligibility;
pub mod install;
pub mod secrets_index;
pub mod settings;
pub mod sources;
pub mod srn_status;
pub mod store;
pub mod transition;
pub mod update;
pub mod view;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codeg_extension::cli_wire::{
    error_code, DevLinkResponse, DevUnlinkResponse, InstallConfirmResponse, InstallPreviewResponse,
    UninstallResponse, UpdatePreviewResponse,
};
use codeg_extension::ids::{ConsentSha256, ExtensionId, InstanceId};
// CCR(K0b-rt-1): the six view types are proposed for
// `codeg_extension::install::view`, re-exported from `codeg_extension::install`.
use codeg_extension::install::{
    CredentialError, DevLinkRecord, ExtensionDetail, ExtensionListItem, ExtensionSourcesView,
    ExtensionUpdateStatus, ExtensionsBackup, GitCredentialProvider, IndexError, IndexListing,
    IndexStatus, InstallRecords, SourceError, SourceOverrides, SourceRegistry, SourceSpec,
};
use codeg_extension::layout::ExtensionsLayout;
use codeg_extension::manifest::HostCompat;
use codeg_extension::runtime::{
    DevLinkReload, DevLinkReloadRequest, ExtensionLifecycle, LifecycleError, Revision,
};
use codeg_extension::settings::{
    SecretValue, SettingKey, SettingsAccess, SettingsError, SettingsTarget, SettingsView,
};
use codeg_extension::ExtError;
use sea_orm::DatabaseConnection;
use serde_json::json;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::harness::types::Installed;
use crate::harness::Harness;
use crate::web::event_bridge::EventEmitter;

pub use backup::ExtensionsBackupStore;
pub use secrets_index::{default_secret_backend, SecretBackend, SecretBackendError};
pub use settings::InstallerSettings;
pub use sources::{Sources, StandardSources};
pub use srn_status::SrnAnswer;
pub use transition::StartupReport;

/// How long a write waits for `extensions.lock` before answering "busy".
pub const LOCK_WAIT: Duration = Duration::from_secs(5);

/// Makes the SRN catalog client for one operation (`Harness::from_env` in
/// production; tests point it at a stand-in, see
/// `crate::harness::test_support`).
pub type HarnessFactory = Arc<dyn Fn() -> Harness + Send + Sync>;

/// The production [`HarnessFactory`]: `Harness::from_env(data_dir)` per call.
pub fn harness_from_env(data_dir: PathBuf) -> HarnessFactory {
    Arc::new(move || Harness::from_env(&data_dir))
}

/// What the root crate gives the installer.
pub struct InstallerDeps {
    /// The extensions root and the files beside it, computed by the root
    /// crate (`<data dir>/extensions`, or `extensions-dev` for the
    /// development desktop build, D25).
    pub layout: ExtensionsLayout,
    /// The data directory (the Harness HTTP cache lives under it).
    pub data_dir: PathBuf,
    /// The database: the index list and the npm registry setting are system
    /// settings in it (D41).
    pub db: DatabaseConnection,
    /// Where `extensions://installs-changed` goes.
    pub emitter: EventEmitter,
    /// The SRN catalog client (official channel: preview and download).
    pub harness: HarnessFactory,
    /// The lifecycle coordinator (stream R1); the installer drives it.
    pub lifecycle: Arc<dyn ExtensionLifecycle>,
    /// Every source behind one dispatcher ([`Sources::standard`] in
    /// production).
    pub sources: Arc<dyn SourceRegistry>,
    /// GitHub accounts by host, from the root crate (D20, D40).
    pub git_credentials: Arc<dyn GitCredentialProvider>,
    /// Where secret values are kept ([`default_secret_backend`] in
    /// production; tests use `secrets_index::MemorySecrets`).
    pub secrets: Arc<dyn SecretBackend>,
    /// Test address overrides (`SourceOverrides::from_env()` in production).
    pub overrides: SourceOverrides,
    /// The Codeg packages are checked against (`HostCompat::current()`).
    pub host: HostCompat,
}

/// The installer's shared state. Every internal function takes
/// `&Arc<ExtensionsCtx>`; the fields are public so the files of this module
/// (and their tests) reach them without accessors.
pub struct ExtensionsCtx {
    /// See [`InstallerDeps::layout`].
    pub layout: ExtensionsLayout,
    /// See [`InstallerDeps::data_dir`].
    pub data_dir: PathBuf,
    /// See [`InstallerDeps::db`].
    pub db: DatabaseConnection,
    /// See [`InstallerDeps::emitter`].
    pub emitter: EventEmitter,
    /// See [`InstallerDeps::harness`].
    pub harness: HarnessFactory,
    /// See [`InstallerDeps::lifecycle`].
    pub lifecycle: Arc<dyn ExtensionLifecycle>,
    /// See [`InstallerDeps::sources`].
    pub sources: Arc<dyn SourceRegistry>,
    /// See [`InstallerDeps::git_credentials`].
    pub git_credentials: Arc<dyn GitCredentialProvider>,
    /// See [`InstallerDeps::secrets`].
    pub secrets: Arc<dyn SecretBackend>,
    /// See [`InstallerDeps::overrides`].
    pub overrides: SourceOverrides,
    /// See [`InstallerDeps::host`].
    pub host: HostCompat,
    /// How long writes wait for `extensions.lock` ([`LOCK_WAIT`]).
    pub lock_wait: Duration,
    /// Switch ownership per instance.
    pub switches: transition::SwitchTable,
    /// Staged previews waiting for a confirm.
    pub previews: install::PreviewTable,
    /// Local development links (memory only, plan §9.3).
    pub dev_links: dev_link::DevLinks,
    /// Reload requests from R1's watcher, handled by the reload worker.
    pub reloads: dev_link::ReloadQueue,
    /// The last update check of each installed extension.
    pub updates: update::UpdateCache,
    /// The last fetch of each subscribed index.
    pub indexes: sources::index::IndexCache,
    /// Background tasks (reload worker, preview sweeper), joined by
    /// [`ExtensionInstaller::shutdown`].
    pub tasks: Mutex<Vec<JoinHandle<()>>>,
    /// Cancelled by [`ExtensionInstaller::shutdown`].
    pub shutdown: CancellationToken,
}

/// The install side of extensions (plan §10.3, §10.4, §9.3).
///
/// Cheap to share (`Arc`). Every method is safe to call concurrently; what
/// must not interleave is serialized by `extensions.lock` and the switch
/// ownership (see the module docs). Methods return [`InstallError`];
/// `ExtError::from(error)` gives the boundary error (with `data.reason` set
/// to [`InstallError::code`] for the refusals the interface branches on).
pub struct ExtensionInstaller {
    ctx: Arc<ExtensionsCtx>,
}

impl fmt::Debug for ExtensionInstaller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtensionInstaller")
            .field("root", &self.ctx.layout.root())
            .finish()
    }
}

impl ExtensionInstaller {
    /// The installer over `deps`. Starts nothing: call [`Self::startup`]
    /// once the process is ready to run extensions.
    pub fn new(deps: InstallerDeps) -> Arc<Self> {
        let ctx = ExtensionsCtx {
            layout: deps.layout,
            data_dir: deps.data_dir,
            db: deps.db,
            emitter: deps.emitter,
            harness: deps.harness,
            lifecycle: deps.lifecycle,
            sources: deps.sources,
            git_credentials: deps.git_credentials,
            secrets: deps.secrets,
            overrides: deps.overrides,
            host: deps.host,
            lock_wait: LOCK_WAIT,
            switches: transition::SwitchTable::default(),
            previews: install::PreviewTable::default(),
            dev_links: dev_link::DevLinks::default(),
            reloads: dev_link::ReloadQueue::default(),
            updates: update::UpdateCache::default(),
            indexes: sources::index::IndexCache::default(),
            tasks: Mutex::new(Vec::new()),
            shutdown: CancellationToken::new(),
        };
        Arc::new(Self { ctx: Arc::new(ctx) })
    }

    /// The shared state (for the root crate's agent catalog, which reads
    /// the records, and for tests).
    pub fn ctx(&self) -> &Arc<ExtensionsCtx> {
        &self.ctx
    }

    /// The extensions root and the files beside it.
    pub fn layout(&self) -> &ExtensionsLayout {
        &self.ctx.layout
    }

    // ── Startup and shutdown ────────────────────────────────────────────

    /// The startup sequence (plan §10.3 "停止意图先落盘", §8.2 "设置密钥"):
    /// recovers the store (staging, trash, unreferenced revisions and
    /// settings snapshots; nothing is deleted when `records.json` cannot be
    /// read or is a newer Codeg's), replays unfinished stop intents, replays
    /// the uninstall cleanup log, then runs the eligibility check and
    /// activates every enabled installed extension. Starts the background
    /// tasks (reload worker, preview sweeper).
    ///
    /// Call it after a pending backup restore was applied (BK) and the
    /// lifecycle coordinator is up. Takes `extensions.lock` (startup wait,
    /// [`store::STARTUP_LOCK_WAIT`]) for the recovery and each record write,
    /// switch ownership per instance while activating. An extension that
    /// fails a check stays stopped with its status set; only failures of the
    /// whole sequence (the lock, an unreadable records file) are errors.
    #[codeg_macros::boxed_async]
    pub async fn startup(&self) -> Result<StartupReport, InstallError> {
        transition::startup(&self.ctx).await
    }

    /// Stops the background tasks and drops staged previews. Does not stop
    /// extension processes (the coordinator's shutdown does). Idempotent.
    #[codeg_macros::boxed_async]
    pub async fn shutdown(&self) {
        transition::shutdown(&self.ctx).await
    }

    // ── Reading ────────────────────────────────────────────────────────

    /// `records.json` as it is (a newer Codeg's file is read for showing).
    /// No lock (the file is replaced atomically).
    pub async fn records(&self) -> Result<InstallRecords, InstallError> {
        store::load_records(&self.ctx).await
    }

    /// The current development links.
    pub fn dev_links(&self) -> Vec<DevLinkRecord> {
        dev_link::records(&self.ctx)
    }

    /// The rows of the "Extensions" section (command `extensions_list`):
    /// installed extensions and development links, by id, installed first.
    /// Reads the records and the runtime state; no lock, no network.
    #[codeg_macros::boxed_async]
    pub async fn list(&self) -> Result<Vec<ExtensionListItem>, InstallError> {
        view::list(&self.ctx).await
    }

    /// The detail page of one instance (`extensions_get`), including the
    /// eligibility check's verdict on the files as of now (hashes the
    /// installed tree: blocking I/O off the async threads). No lock.
    ///
    /// Errors: [`InstallError::NotFound`].
    #[codeg_macros::boxed_async]
    pub async fn get(&self, instance: &InstanceId) -> Result<ExtensionDetail, InstallError> {
        view::detail(&self.ctx, instance).await
    }

    // ── Install, update, replace source ────────────────────────────────

    /// Plan §10.3 steps 1–3 (`extensions_preview_install`, CLI
    /// `install_preview`): resolves `spec`, downloads and unpacks it into a
    /// fresh staging directory, checks it, computes its tree hash, grants and
    /// consent fingerprint, and remembers which record generation was current
    /// (fresh install, update, source replacement or reinstall). Returns a
    /// preview id valid for `cli_wire::PREVIEW_TTL_MS`.
    ///
    /// `input` is what the user typed (kept in the record); `None` uses the
    /// spec's display form. No lock is held (only the network and the
    /// staging directory are touched). On failure the staging directory is
    /// removed; nothing else changed.
    ///
    /// Errors: [`InstallError::NetworkDisabled`] (`CODEG_HARNESS=off` and an
    /// SRN source, D39), [`InstallError::PendingCleanup`],
    /// [`InstallError::Source`].
    #[codeg_macros::boxed_async]
    pub async fn preview_install(
        &self,
        spec: SourceSpec,
        input: Option<String>,
    ) -> Result<InstallPreviewResponse, InstallError> {
        install::preview(&self.ctx, spec, input).await
    }

    /// Previews the update of an installed extension from its recorded
    /// source (`extensions_preview_update`, CLI `update_preview`): an update
    /// check, then [`Self::preview_install`] of the newer version.
    /// `UpToDate` when there is nothing newer or the source is pinned.
    ///
    /// Errors: [`InstallError::NotFound`], and those of
    /// [`Self::preview_install`].
    #[codeg_macros::boxed_async]
    pub async fn preview_update(
        &self,
        id: &ExtensionId,
    ) -> Result<UpdatePreviewResponse, InstallError> {
        update::preview_update(&self.ctx, id).await
    }

    /// Plan §10.3 steps 4–8 (`extensions_confirm_install`, CLI
    /// `install_confirm`): commits exactly the staged bytes of `preview_id`.
    ///
    /// Re-resolves a movable source and refuses when it moved; checks
    /// `consent` against the staged fingerprint (official channel: and
    /// SRN's fresh `consentSha256`, approval, revision state); takes switch
    /// ownership of the id and marks it switching; under `extensions.lock`
    /// checks the record is still the generation the preview saw and replays
    /// a pending secret cleanup; moves the staged tree to
    /// `installs/<id>/<contentSha256>/`; writes the record (fresh install)
    /// or runs the revision switch (update, source replacement: old
    /// activation drained, settings carried over or migrated, revision and
    /// settings snapshot in one atomic record write, then the new revision
    /// activated through the eligibility check).
    ///
    /// On any failure before the record write the old record and revision
    /// stay as they were (and the old activation is restarted when this
    /// switch still owns the id and the record is enabled without a stop
    /// intent); the staging directory is removed.
    ///
    /// Errors: [`InstallError::PreviewExpired`],
    /// [`InstallError::ConsentMismatch`], [`InstallError::SelectorMoved`],
    /// [`InstallError::RecordChanged`], [`InstallError::Busy`],
    /// [`InstallError::PendingCleanup`], [`InstallError::NotEligible`]
    /// (official channel refused at confirm).
    #[codeg_macros::boxed_async]
    pub async fn confirm_install(
        &self,
        preview_id: &str,
        consent: &ConsentSha256,
    ) -> Result<InstallConfirmResponse, InstallError> {
        install::confirm(&self.ctx, preview_id, consent).await
    }

    /// Drops a preview and its staging directory (`extensions_discard_preview`,
    /// CLI `preview_discard`); an unknown id is a success. No lock.
    #[codeg_macros::boxed_async]
    pub async fn discard_preview(&self, preview_id: &str) -> Result<(), InstallError> {
        install::discard(&self.ctx, preview_id).await
    }

    // ── Runtime state switches ─────────────────────────────────────────

    /// Enables or disables an installed extension (`extensions_set_enabled`).
    ///
    /// Disable (plan §10.3 "运行期状态切换"): takes switch ownership over
    /// (a running switch is cancelled), marks the activation invalid in
    /// memory, writes the stop intent under `extensions.lock` and only then
    /// answers; drains the activation (`revoke_and_drain`), then writes
    /// `enabled: false` and clears the intent. A failed intent write is an
    /// error, but the activation stays invalid in memory.
    ///
    /// Enable: switch ownership, `enabled: true` under the lock, then the
    /// activation entry point (eligibility check; a failing check leaves it
    /// enabled but not running, with its status).
    ///
    /// Errors: [`InstallError::NotFound`], [`InstallError::Busy`] (enable
    /// while another switch runs), [`InstallError::PendingCleanup`].
    #[codeg_macros::boxed_async]
    pub async fn set_enabled(
        &self,
        id: &ExtensionId,
        enabled: bool,
    ) -> Result<ExtensionListItem, InstallError> {
        transition::set_enabled(&self.ctx, id, enabled).await
    }

    /// Uninstalls (`extensions_uninstall`, CLI `uninstall`): takes switch
    /// ownership over, writes the `Uninstall` stop intent, drains the
    /// activation, marks the id "pending cleanup" in the secret key index
    /// and deletes its settings secrets (each confirmed gone before the entry
    /// is dropped), removes the revision, data and settings directories and
    /// the record. A cleanup that cannot finish leaves the pending marker,
    /// which blocks installing, activating and linking the id until a replay
    /// succeeds. `removed: false` when it was not installed.
    #[codeg_macros::boxed_async]
    pub async fn uninstall(&self, id: &ExtensionId) -> Result<UninstallResponse, InstallError> {
        transition::uninstall(&self.ctx, id).await
    }

    /// Restarts an instance (`extensions_restart`): under switch ownership
    /// drains the current activation and runs the activation entry point
    /// again (a fresh activation id). Also the manual retry of "errored".
    ///
    /// Errors: [`InstallError::NotFound`], [`InstallError::Busy`].
    #[codeg_macros::boxed_async]
    pub async fn restart(&self, instance: &InstanceId) -> Result<ExtensionListItem, InstallError> {
        transition::restart(&self.ctx, instance).await
    }

    /// The "answer permissions automatically" switch of an instance
    /// (`extensions_set_auto_answer_permissions`, plan §7.4): persisted with
    /// the record (installed) or the link (development); takes effect at
    /// once. Under `extensions.lock` for an installed extension.
    #[codeg_macros::boxed_async]
    pub async fn set_auto_answer_permissions(
        &self,
        instance: &InstanceId,
        enabled: bool,
    ) -> Result<(), InstallError> {
        transition::set_auto_answer_permissions(&self.ctx, instance, enabled).await
    }

    /// Whether `instance` may answer permissions automatically. Synchronous
    /// and cheap (memory only): the hook chain (H) and `permissions/respond`
    /// (M1) ask it on every call.
    pub fn auto_answer_permissions(&self, instance: &InstanceId) -> bool {
        transition::auto_answer_permissions(&self.ctx, instance)
    }

    /// The user's choice whether `instance`'s pages stay mounted while
    /// another page is shown (`extensions_set_keep_pages_alive`): persisted
    /// with the record (installed) or kept with the link (development).
    /// Under `extensions.lock` for an installed extension. The windows learn
    /// of it from the contributions (`ContributionStore`).
    ///
    /// Errors: [`InstallError::NotFound`], those of the records.
    #[codeg_macros::boxed_async]
    pub async fn set_keep_pages_alive(
        &self,
        instance: &InstanceId,
        enabled: bool,
    ) -> Result<(), InstallError> {
        transition::set_keep_pages_alive(&self.ctx, instance, enabled).await
    }

    /// What the user chose with
    /// [`ExtensionInstaller::set_keep_pages_alive`]; `None`: never chosen
    /// (the manifest's `keepPagesAlive` holds). Synchronous, memory only.
    pub fn keep_pages_alive(&self, instance: &InstanceId) -> Option<bool> {
        transition::keep_pages_alive(&self.ctx, instance)
    }

    /// The web sites `instance`'s iframe panels may open with `ui/openUrl`
    /// without asking (`extensions_open_url_origins`), sorted: the record's
    /// (installed) or the link's (development). No lock.
    ///
    /// Errors: [`InstallError::NotFound`], reading the records.
    #[codeg_macros::boxed_async]
    pub async fn open_url_origins(
        &self,
        instance: &InstanceId,
    ) -> Result<Vec<String>, InstallError> {
        transition::open_url_origins(&self.ctx, instance).await
    }

    /// Always allows (`allowed`) or stops allowing one web site for
    /// `ui/openUrl` (`extensions_set_open_url_origin`); answers the new list.
    /// Persisted with the record (installed) or kept with the link
    /// (development). Under `extensions.lock` for an installed extension.
    ///
    /// Errors: [`InstallError::InvalidRequest`] for an `origin` that is not
    /// `http(s)://host[:port]`, [`InstallError::NotFound`], those of the
    /// records.
    #[codeg_macros::boxed_async]
    pub async fn set_open_url_origin(
        &self,
        instance: &InstanceId,
        origin: &str,
        allowed: bool,
    ) -> Result<Vec<String>, InstallError> {
        transition::set_open_url_origin(&self.ctx, instance, origin, allowed).await
    }

    // ── Updates and the official channel ───────────────────────────────

    /// Checks for updates now (`extensions_check_updates`): one installed
    /// extension, or all. Each source by its own rule (plan §10.1); only
    /// tells, never installs. A failed check is a row with `error`, not an
    /// error. No lock.
    #[codeg_macros::boxed_async]
    pub async fn check_updates(
        &self,
        id: Option<&ExtensionId>,
    ) -> Result<Vec<ExtensionUpdateStatus>, InstallError> {
        update::check(&self.ctx, id).await
    }

    /// The results of the last checks, without asking anyone.
    pub fn update_statuses(&self) -> Vec<ExtensionUpdateStatus> {
        update::last_results(&self.ctx)
    }

    /// The official installs to ask `/resolve` about (item id and revision),
    /// for the Harness update check (`harness/updates`, D30). No lock.
    pub async fn official_installs(&self) -> Result<Vec<Installed>, InstallError> {
        srn_status::official_items(&self.ctx).await
    }

    // ── Settings ───────────────────────────────────────────────────────

    /// The `SettingsAccess` implementation (M3 `settings/get`, U4's form
    /// commands, P1's `${setting:…}` expansion).
    pub fn settings_access(&self) -> Arc<dyn SettingsAccess> {
        Arc::new(InstallerSettings::new(self.ctx.clone()))
    }

    /// Resets the non-secret values to the schema defaults
    /// (`extensions_settings_reset`); secrets are untouched. Same rules as
    /// `SettingsAccess::write_values`.
    #[codeg_macros::boxed_async]
    pub async fn reset_settings(
        &self,
        instance: &InstanceId,
        target: &SettingsTarget,
    ) -> Result<SettingsView, SettingsError> {
        settings::reset(&self.ctx, instance, target).await
    }

    // ── The extension's own secrets (`secrets/*`, CCR M3-1, M3-3) ─────

    /// `secrets/get` of a running extension: the value of `key` in the
    /// instance's own store (`SecretStore::Secrets`). `Ok(None)` when it is
    /// not set; an unreadable store is an error, never `None`. Runs the
    /// backend off the async threads. No lock.
    #[codeg_macros::boxed_async]
    pub async fn get_own_secret(
        &self,
        instance: &InstanceId,
        key: &SettingKey,
    ) -> Result<Option<SecretValue>, InstallError> {
        secrets_index::get_own_secret(&self.ctx, instance, key).await
    }

    /// `secrets/set`: on the blocking pool, under `extensions.lock`:
    /// refuses while the instance is pending cleanup (`PendingCleanup`);
    /// refuses with `NotFound` when `still_current()` is false (this host
    /// revoked the caller) or, for `Revision::Installed`, when
    /// `records.json` has no record of the id or one of another revision;
    /// records `key` in the secret key index, then writes the value through
    /// the installer's own `SecretBackend`, the lock held until it is
    /// written. A development link needs no record. `still_current` must be
    /// quick and must not take `extensions.lock`. Errors never carry the
    /// value.
    #[codeg_macros::boxed_async]
    pub async fn set_own_secret(
        &self,
        instance: &InstanceId,
        key: &SettingKey,
        value: SecretValue,
        revision: Revision,
        still_current: Box<dyn Fn() -> bool + Send>,
    ) -> Result<(), InstallError> {
        secrets_index::set_own_secret(&self.ctx, instance, key, value, revision, still_current)
            .await
    }

    /// `secrets/delete`: `Ok(true)` when a value was there and is gone,
    /// `Ok(false)` when there was none. The key stays in the index. No
    /// `extensions.lock`.
    #[codeg_macros::boxed_async]
    pub async fn delete_own_secret(
        &self,
        instance: &InstanceId,
        key: &SettingKey,
    ) -> Result<bool, InstallError> {
        secrets_index::delete_own_secret(&self.ctx, instance, key).await
    }

    // ── Local development ─────────────────────────────────────────────

    /// Links a folder on the backend's machine as `dev:<id>`
    /// (`extensions_dev_link`, CLI `dev`, plan §9.3). Without `consent`, or
    /// with one that does not match the folder's grants now, answers
    /// `ConsentRequired` with a preview. Otherwise, under switch ownership of
    /// `dev:<id>`: pauses the installed copy of the same id (stop intent
    /// `PauseForDevLink` first), bumps the link generation, activates the
    /// link through the eligibility check.
    ///
    /// Errors: [`InstallError::InvalidRequest`] (not an absolute directory),
    /// [`InstallError::Source`] (not a valid package),
    /// [`InstallError::PendingCleanup`].
    #[codeg_macros::boxed_async]
    pub async fn dev_link(
        &self,
        path: &Path,
        consent: Option<&ConsentSha256>,
    ) -> Result<DevLinkResponse, InstallError> {
        dev_link::link(&self.ctx, path, consent).await
    }

    /// Removes the development link of `id` (`extensions_dev_unlink`):
    /// drains `dev:<id>`, forgets the link, resumes the installed copy it
    /// paused. `unlinked: false` when there was none.
    #[codeg_macros::boxed_async]
    pub async fn dev_unlink(&self, id: &ExtensionId) -> Result<DevUnlinkResponse, InstallError> {
        dev_link::unlink(&self.ctx, id).await
    }

    // ── Backup ─────────────────────────────────────────────────────────

    /// The backup interface for stream BK. Needs neither the database nor a
    /// running coordinator; BK may also build an [`ExtensionsBackupStore`]
    /// directly from the layout before the database opens.
    pub fn backup(&self) -> Arc<dyn ExtensionsBackup> {
        Arc::new(ExtensionsBackupStore::new(
            self.ctx.layout.clone(),
            self.ctx.secrets.clone(),
        ))
    }

    // ── Extension sources (indexes, npm registry) ─────────────────────

    /// The "extension sources" settings (`extensions_sources_get`).
    #[codeg_macros::boxed_async]
    pub async fn sources_view(&self) -> Result<ExtensionSourcesView, InstallError> {
        sources::sources_view(&self.ctx).await
    }

    /// Adds an index and fetches it once (`extensions_index_add`).
    #[codeg_macros::boxed_async]
    pub async fn index_add(&self, url: &str) -> Result<IndexStatus, InstallError> {
        sources::index::add(&self.ctx, url).await
    }

    /// Removes an index (`extensions_index_remove`); an unknown URL is a
    /// success.
    #[codeg_macros::boxed_async]
    pub async fn index_remove(&self, url: &str) -> Result<(), InstallError> {
        sources::index::remove(&self.ctx, url).await
    }

    /// Fetches one index, or all (`extensions_index_refresh`).
    #[codeg_macros::boxed_async]
    pub async fn index_refresh(&self, url: Option<&str>) -> Result<Vec<IndexStatus>, InstallError> {
        sources::index::refresh(&self.ctx, url).await
    }

    /// One index's entries for the discovery page (`extensions_index_entries`).
    #[codeg_macros::boxed_async]
    pub async fn index_entries(&self, url: &str) -> Result<IndexListing, InstallError> {
        sources::index::entries(&self.ctx, url).await
    }

    /// Sets (or, with `None`, resets to npm's public registry) the npm
    /// registry (`extensions_npm_set_registry`); returns the new view.
    #[codeg_macros::boxed_async]
    pub async fn npm_set_registry(
        &self,
        url: Option<String>,
    ) -> Result<ExtensionSourcesView, InstallError> {
        sources::npm::set_registry(&self.ctx, url).await?;
        self.sources_view().await
    }

    /// Stores (or clears) the token of the npm registry in effect, in
    /// Codeg's own secret store (`extensions_npm_set_token`); returns the
    /// new view.
    #[codeg_macros::boxed_async]
    pub async fn npm_set_token(
        &self,
        token: Option<SecretValue>,
    ) -> Result<ExtensionSourcesView, InstallError> {
        sources::npm::set_token(&self.ctx, token).await?;
        self.sources_view().await
    }
}

/// R1's file watcher sends its requests here (through the host's late-bound
/// relay): queued, and handled one at a time by the reload worker under the
/// link's switch ownership.
impl DevLinkReload for ExtensionInstaller {
    fn request_reload(&self, request: DevLinkReloadRequest) {
        dev_link::queue_reload(&self.ctx, request);
    }
}

/// Why an install-side operation failed.
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    /// `CODEG_HARNESS=off`: the official extension center (SRN) is refused
    /// (D39 as revised); npm, GitHub, archive URLs, indexes, directories and
    /// development links still work.
    #[error("The official extension center is switched off on this Codeg (CODEG_HARNESS=off), so {kind} sources are refused; npm, GitHub, archive, index and directory sources still work")]
    NetworkDisabled {
        /// The source kind refused (`srn`).
        kind: String,
    },
    /// No such extension, instance or development link.
    #[error("{instance} is not installed")]
    NotFound {
        /// The instance or id asked for.
        instance: String,
    },
    /// The request does not make sense (a relative path, an unknown index).
    #[error("invalid request: {message}")]
    InvalidRequest {
        /// Why.
        message: String,
    },
    /// The preview id is unknown or expired: preview again.
    #[error("the preview {preview_id} expired; preview again")]
    PreviewExpired {
        /// The preview id.
        preview_id: String,
    },
    /// The consent sent is not the staged package's.
    #[error("the consent does not match the previewed package; preview again")]
    ConsentMismatch,
    /// The record changed since the preview (another install, update or
    /// uninstall happened in between).
    #[error("{id} changed since the preview; preview again")]
    RecordChanged {
        /// The extension.
        id: ExtensionId,
    },
    /// A movable selector (dist-tag, branch, latest release, index entry,
    /// SRN state) resolves to something else than at preview.
    #[error("the source changed since the preview: {message}")]
    SelectorMoved {
        /// What changed.
        message: String,
    },
    /// Another state switch owns the instance, or `extensions.lock` stayed
    /// busy.
    #[error("{instance} is busy with another operation")]
    Busy {
        /// The instance (or `extensions.lock`).
        instance: String,
    },
    /// The id waits for its uninstall cleanup (secrets still being
    /// deleted); nothing may install, activate or link it.
    #[error("{id} is still being cleaned up after an uninstall")]
    PendingCleanup {
        /// The extension.
        id: ExtensionId,
    },
    /// The eligibility check refused (staged files changed since the
    /// preview, …).
    #[error("{instance} cannot run: {message}")]
    NotEligible {
        /// The instance.
        instance: String,
        /// Why.
        message: String,
    },
    /// `records.json` was written by a newer Codeg: it is shown, never
    /// rewritten.
    #[error("the extension records were written by a newer Codeg")]
    NewerRecords,
    /// `extensions.lock` could not be taken (other than busy).
    #[error("extensions.lock: {message}")]
    Lock {
        /// What failed.
        message: String,
    },
    /// Local file I/O failed.
    #[error("cannot access {}: {error}", .path.display())]
    Io {
        /// The path.
        path: PathBuf,
        /// Why.
        #[source]
        error: std::io::Error,
    },
    /// A store (records, settings snapshots, the secret store, the
    /// database's settings) failed.
    #[error("storage failed: {message}")]
    Storage {
        /// What failed (never a secret).
        message: String,
    },
    /// A source could not resolve, fetch or check the package.
    #[error(transparent)]
    Source(Box<SourceError>),
    /// A settings read or write failed.
    #[error(transparent)]
    Settings(Box<SettingsError>),
    /// The lifecycle coordinator failed.
    #[error(transparent)]
    Lifecycle(Box<LifecycleError>),
    /// Credentials could not be read.
    #[error(transparent)]
    Credential(#[from] CredentialError),
    /// An index is not usable.
    #[error(transparent)]
    Index(#[from] IndexError),
    /// An extension-boundary error (skeletons return `not_implemented`).
    #[error(transparent)]
    Ext(Box<ExtError>),
}

impl From<SourceError> for InstallError {
    fn from(error: SourceError) -> Self {
        InstallError::Source(Box::new(error))
    }
}

impl From<SettingsError> for InstallError {
    fn from(error: SettingsError) -> Self {
        InstallError::Settings(Box::new(error))
    }
}

impl From<LifecycleError> for InstallError {
    fn from(error: LifecycleError) -> Self {
        InstallError::Lifecycle(Box::new(error))
    }
}

impl From<ExtError> for InstallError {
    fn from(error: ExtError) -> Self {
        InstallError::Ext(Box::new(error))
    }
}

impl InstallError {
    /// A stable camelCase code; the interface branches on it
    /// (`ExtError.data.reason`, `contract-draft/commands.md` #13).
    pub fn code(&self) -> &'static str {
        match self {
            InstallError::NetworkDisabled { .. } => "networkDisabled",
            InstallError::NotFound { .. } => "notFound",
            InstallError::InvalidRequest { .. } => "invalidRequest",
            InstallError::PreviewExpired { .. } => "previewExpired",
            InstallError::ConsentMismatch => "consentMismatch",
            InstallError::RecordChanged { .. } => "recordChanged",
            InstallError::SelectorMoved { .. } => "selectorMoved",
            InstallError::Busy { .. } => "busy",
            InstallError::PendingCleanup { .. } => "pendingCleanup",
            InstallError::NotEligible { .. } => "notEligible",
            InstallError::NewerRecords => "newerRecords",
            InstallError::Lock { .. } => "lock",
            InstallError::Io { .. } => "io",
            InstallError::Storage { .. } => "storage",
            InstallError::Source(error) => match error.as_ref() {
                SourceError::Drift { .. } => "selectorMoved",
                _ => "source",
            },
            InstallError::Settings(_) => "settings",
            InstallError::Lifecycle(_) => "lifecycle",
            InstallError::Credential(_) => "credential",
            InstallError::Index(_) => "index",
            InstallError::Ext(_) => "ext",
        }
    }

    /// The `error.code` of the CLI routes' error body
    /// (`codeg_extension::cli_wire::error_code`).
    pub fn cli_code(&self) -> &'static str {
        match self {
            InstallError::NotFound { .. } => error_code::NOT_FOUND,
            InstallError::PreviewExpired { .. } => error_code::PREVIEW_EXPIRED,
            InstallError::ConsentMismatch => error_code::CONSENT_MISMATCH,
            InstallError::RecordChanged { .. } => error_code::RECORD_CHANGED,
            InstallError::Busy { .. } | InstallError::Lock { .. } => error_code::BUSY,
            InstallError::Lifecycle(_) => error_code::NOT_RUNNING,
            InstallError::Settings(error) => match error.as_ref() {
                SettingsError::NotFound { .. } => error_code::NOT_FOUND,
                SettingsError::Stale { .. } => error_code::RECORD_CHANGED,
                _ => error_code::INVALID_REQUEST,
            },
            InstallError::Source(error) => match error.as_ref() {
                SourceError::Manifest(_)
                | SourceError::Unpack(_)
                | SourceError::Integrity { .. }
                | SourceError::IndexMismatch { .. } => error_code::INVALID_PACKAGE,
                _ => error_code::SOURCE_FAILED,
            },
            InstallError::NetworkDisabled { .. }
            | InstallError::SelectorMoved { .. }
            | InstallError::Credential(_)
            | InstallError::Index(_) => error_code::SOURCE_FAILED,
            InstallError::InvalidRequest { .. }
            | InstallError::PendingCleanup { .. }
            | InstallError::NotEligible { .. }
            | InstallError::NewerRecords
            | InstallError::Io { .. }
            | InstallError::Storage { .. }
            | InstallError::Ext(_) => error_code::INVALID_REQUEST,
        }
    }
}

impl From<InstallError> for ExtError {
    fn from(error: InstallError) -> Self {
        let message = error.to_string();
        let reason = json!({ "reason": error.code() });
        match error {
            InstallError::Ext(inner) => *inner,
            InstallError::Settings(inner) => ExtError::from(*inner),
            InstallError::Lifecycle(inner) => ExtError::from(*inner),
            InstallError::NotFound { .. } => ExtError::not_found(message),
            InstallError::InvalidRequest { .. } | InstallError::Index(_) => {
                ExtError::invalid_params(message).with_data(reason)
            }
            InstallError::PreviewExpired { .. }
            | InstallError::ConsentMismatch
            | InstallError::RecordChanged { .. }
            | InstallError::SelectorMoved { .. }
            | InstallError::Busy { .. }
            | InstallError::Lock { .. } => ExtError::conflict(message).with_data(reason),
            InstallError::PendingCleanup { .. }
            | InstallError::NotEligible { .. }
            | InstallError::NewerRecords => ExtError::invalid_state(message).with_data(reason),
            InstallError::NetworkDisabled { .. } | InstallError::Credential(_) => {
                ExtError::unavailable(message).with_data(reason)
            }
            InstallError::Io { .. } | InstallError::Storage { .. } => ExtError::internal(message),
            InstallError::Source(inner) => {
                let data = json!({ "reason": "source", "source": inner.code() });
                match *inner {
                    SourceError::Ext(ext) => *ext,
                    SourceError::NotFound { .. } => ExtError::not_found(message).with_data(data),
                    SourceError::Drift { .. } => ExtError::conflict(message)
                        .with_data(json!({ "reason": "selectorMoved", "source": "drift" })),
                    SourceError::RateLimited { .. } => {
                        ExtError::rate_limited(message).with_data(data)
                    }
                    SourceError::InvalidSpec { .. }
                    | SourceError::Integrity { .. }
                    | SourceError::IndexMismatch { .. }
                    | SourceError::Unpack(_)
                    | SourceError::Manifest(_)
                    | SourceError::Unsupported { .. } => {
                        ExtError::invalid_params(message).with_data(data)
                    }
                    SourceError::Network { .. }
                    | SourceError::AuthRequired { .. }
                    | SourceError::Credential(_)
                    | SourceError::Io { .. }
                    | SourceError::Cancelled => ExtError::unavailable(message).with_data(data),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use codeg_extension::ids::{InstanceId, RecordGeneration};
    use codeg_extension::manifest::ManifestError;
    use codeg_extension::ExtErrorCode;

    use super::*;

    fn reason(error: &ExtError) -> Option<&str> {
        error
            .data
            .as_ref()
            .and_then(|data| data.get("reason"))
            .and_then(|reason| reason.as_str())
    }

    fn board() -> ExtensionId {
        "acme.board".parse().expect("id")
    }

    #[test]
    fn installer_error_codes_reach_the_boundary_error() {
        let refusals = [
            (
                InstallError::PreviewExpired {
                    preview_id: "p".to_owned(),
                },
                "previewExpired",
            ),
            (InstallError::ConsentMismatch, "consentMismatch"),
            (InstallError::RecordChanged { id: board() }, "recordChanged"),
            (
                InstallError::SelectorMoved {
                    message: "moved".to_owned(),
                },
                "selectorMoved",
            ),
            (
                InstallError::Busy {
                    instance: "acme.board".to_owned(),
                },
                "busy",
            ),
        ];
        for (error, code) in refusals {
            assert_eq!(error.code(), code);
            let ext = ExtError::from(error);
            assert!(ext.is(ExtErrorCode::Conflict), "{ext}");
            assert_eq!(reason(&ext), Some(code));
        }
        let drift = InstallError::from(SourceError::Drift {
            message: "a new commit".to_owned(),
        });
        assert_eq!(drift.code(), "selectorMoved");
        let ext = ExtError::from(drift);
        assert!(ext.is(ExtErrorCode::Conflict));
        assert_eq!(reason(&ext), Some("selectorMoved"));
        let passed = ExtError::from(InstallError::from(ExtError::not_implemented("I1")));
        assert_eq!(passed.not_implemented_stream(), Some("I1"));
        let disabled = ExtError::from(InstallError::NetworkDisabled {
            kind: "srn".to_owned(),
        });
        assert!(disabled.is(ExtErrorCode::Unavailable));
        assert_eq!(reason(&disabled), Some("networkDisabled"));
    }

    #[test]
    fn installer_cli_codes_follow_cli_wire() {
        let invalid_package = [
            SourceError::Manifest(ManifestError::Io {
                path: PathBuf::from("/x/codeg-extension.json"),
                source: std::io::Error::other("unreadable"),
            }),
            SourceError::Integrity {
                expected: "a".to_owned(),
                actual: "b".to_owned(),
            },
            SourceError::IndexMismatch {
                expected_id: "acme.board".to_owned(),
                expected_version: "1.0.0".to_owned(),
                actual_id: "acme.other".to_owned(),
                actual_version: "1.0.0".to_owned(),
            },
        ];
        for error in invalid_package {
            assert_eq!(
                InstallError::from(error).cli_code(),
                error_code::INVALID_PACKAGE
            );
        }
        assert_eq!(
            InstallError::from(SourceError::Network {
                message: "offline".to_owned(),
            })
            .cli_code(),
            error_code::SOURCE_FAILED
        );
        let stale = SettingsError::Stale {
            expected: codeg_extension::settings::SettingsTarget::Installed {
                record: RecordGeneration::new(1),
            },
            current: codeg_extension::settings::SettingsTarget::Installed {
                record: RecordGeneration::new(2),
            },
        };
        assert_eq!(
            InstallError::from(stale).cli_code(),
            error_code::RECORD_CHANGED
        );
        let missing = SettingsError::NotFound {
            instance: InstanceId::installed(board()),
        };
        assert_eq!(
            InstallError::from(missing).cli_code(),
            error_code::NOT_FOUND
        );
        assert_eq!(
            InstallError::NotFound {
                instance: "acme.board".to_owned(),
            }
            .cli_code(),
            error_code::NOT_FOUND
        );
        assert_eq!(
            InstallError::Busy {
                instance: "acme.board".to_owned(),
            }
            .cli_code(),
            error_code::BUSY
        );
        assert_eq!(
            InstallError::ConsentMismatch.cli_code(),
            error_code::CONSENT_MISMATCH
        );
    }
}
