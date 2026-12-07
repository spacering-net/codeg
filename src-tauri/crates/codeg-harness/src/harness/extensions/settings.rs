//! Extension settings on the install side (extensions plan §3.2 "设置的版本",
//! §8.2 "扩展设置", "设置密钥", §10.3 step 7). Stream I0.
//!
//! - [`InstallerSettings`] implements `codeg_extension::settings::SettingsAccess`
//!   (used by M3, U4 and P1). Reads take no lock. Writes take switch
//!   ownership of the instance ([`super::transition::SwitchOp::Settings`]),
//!   check there that it exists, that its record (or link) generation still
//!   equals the form's `SettingsTarget`, and that it is not pending cleanup;
//!   then, under `extensions.lock`, write a new snapshot file and point the
//!   record (or link) at it in one atomic record write. A secret write
//!   records the key in the index first, then writes the value through the
//!   `SecretBackend`. Writes are allowed while the instance "needs settings
//!   repair"; when the write repairs it, the record's repair marker is
//!   cleared and the instance is activated. A successful write of a running
//!   instance sends it `settings/changed` (through the coordinator).
//! - [`plan_switch`]: what an update or a source replacement does with the
//!   settings (carry over, migrate through a migration-mode run of the new
//!   revision, or mark "needs repair"). Secrets never take part: they are
//!   kept by key, only the list of set keys is passed to the migration.
//! - [`launch_settings`]: the values an activation starts with.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use codeg_extension::ids::InstanceId;
use codeg_extension::install::{SettingsBinding, SettingsRepair};
use codeg_extension::manifest::{Manifest, SettingsSchema};
use codeg_extension::runtime::{LaunchSettings, RunMode, SwitchToken};
use codeg_extension::settings::{
    SecretInclusion, SecretValue, SettingKey, SettingsAccess, SettingsError, SettingsGeneration,
    SettingsTarget, SettingsView,
};
use codeg_extension::ExtError;
use serde_json::{Map, Value};

use super::{ExtensionsCtx, InstallError};

/// `SettingsAccess` over the installer's records, links, snapshots and
/// secret backend.
pub struct InstallerSettings {
    /// The installer state.
    pub ctx: Arc<ExtensionsCtx>,
}

impl InstallerSettings {
    /// The settings access of the installer `ctx`.
    pub fn new(ctx: Arc<ExtensionsCtx>) -> Self {
        Self { ctx }
    }
}

#[async_trait]
impl SettingsAccess for InstallerSettings {
    async fn view(&self, instance: &InstanceId) -> Result<SettingsView, SettingsError> {
        // NOT_IMPLEMENTED(I0)
        let _ = instance;
        Err(ExtError::not_implemented("I0").into())
    }

    async fn write_values(
        &self,
        instance: &InstanceId,
        expected: &SettingsTarget,
        values: Map<String, Value>,
    ) -> Result<SettingsView, SettingsError> {
        // NOT_IMPLEMENTED(I0)
        let _ = (instance, expected, values);
        Err(ExtError::not_implemented("I0").into())
    }

    async fn write_secret(
        &self,
        instance: &InstanceId,
        expected: &SettingsTarget,
        key: &SettingKey,
        value: Option<SecretValue>,
    ) -> Result<SettingsView, SettingsError> {
        // NOT_IMPLEMENTED(I0)
        let _ = (instance, expected, key, value);
        Err(ExtError::not_implemented("I0").into())
    }

    async fn resolve(
        &self,
        instance: &InstanceId,
        secrets: SecretInclusion,
    ) -> Result<Map<String, Value>, SettingsError> {
        // NOT_IMPLEMENTED(I0)
        let _ = (instance, secrets);
        Err(ExtError::not_implemented("I0").into())
    }
}

/// Resets the non-secret values to the schema's defaults (stores an empty
/// value map): the same checks as `write_values`.
pub async fn reset(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    target: &SettingsTarget,
) -> Result<SettingsView, SettingsError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, instance, target);
    Err(ExtError::not_implemented("I0").into())
}

/// The secret keys of `schema` that have a value for `instance` (asks the
/// backend for each recorded key). An unreadable store is an error, never
/// "none set". Blocking.
pub fn set_secret_keys(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    schema: &SettingsSchema,
) -> Result<BTreeSet<String>, SettingsError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, instance, schema);
    Err(ExtError::not_implemented("I0").into())
}

/// The settings an activation of `instance` starts with: the snapshot
/// `binding` names over the schema's defaults, plus the secret values in
/// `RunMode::Normal` (never in `RunMode::Migrate`).
pub async fn launch_settings(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    schema: Option<&SettingsSchema>,
    binding: Option<SettingsBinding>,
    mode: RunMode,
) -> Result<LaunchSettings, SettingsError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, instance, schema, binding, mode);
    Err(ExtError::not_implemented("I0").into())
}

/// What a revision switch does with the settings.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsPlan {
    /// The snapshot the new record names (`None` when the new revision
    /// declares no settings).
    pub binding: Option<SettingsBinding>,
    /// Set when the settings do not fit the new revision: it is switched to
    /// but stays inactive until they are repaired.
    pub repair: Option<SettingsRepair>,
    /// A snapshot written for this switch, not yet referenced by any
    /// record: deleted again if the switch does not commit.
    pub written: Option<SettingsGeneration>,
}

/// Plan §3.2 for an update or a source replacement of `instance`, under the
/// switch holding `token`, before the record write:
///
/// 1. the kept values (`current`'s snapshot without secret and undeclared
///    keys) checked against `manifest`'s schema
///    (`codeg_extension::settings::carry_over`): fitting → new snapshot of
///    them;
/// 2. not fitting, a larger `settings.version` and `migrate: true`: run the
///    new revision (at `package_dir`) in migration mode
///    (`ExtensionLifecycle::run_migration`, non-secret values and the set
///    secret keys only), check the result
///    (`validate_migration_result`), write it as a new snapshot;
/// 3. otherwise (no migration, version not larger, migration failed or
///    invalid): keep the old snapshot unreferenced-but-intact and return a
///    `repair` marker.
///
/// The old values stay on disk until the record write succeeds. A required
/// secret not yet set also gives a `repair` marker.
pub async fn plan_switch(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    current: Option<SettingsBinding>,
    manifest: Arc<Manifest>,
    package_dir: &Path,
    token: &SwitchToken,
) -> Result<SettingsPlan, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, instance, current, manifest, package_dir, token);
    Err(ExtError::not_implemented("I0").into())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn settings_write_values_checks_the_generation() {
        // view → target; an update bumps the record generation; write_values
        // with the old target is `Stale` and nothing is written.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn settings_dev_link_writes_check_the_link_generation() {
        // write to dev:<id> with an older LinkGeneration (re-linked
        // meanwhile) is `Stale`.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn settings_secret_values_never_reach_snapshots_or_views() {
        // write_secret stores the value in MemorySecrets only; the snapshot
        // file and the view's `values` never contain it; `setSecretKeys`
        // lists the key.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn settings_unreadable_secret_store_is_not_none_set() {
        // MemorySecrets unreadable: view is a `Storage` error, not an empty
        // `setSecretKeys`.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn settings_repair_write_clears_the_marker_and_activates() {
        // A record with `settings_repair`: a fitting write_values clears it
        // and FakeLifecycle.start is called.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn settings_migration_runs_when_version_grows_and_values_do_not_fit() {
        // §11.10 设置迁移: schema v1 → v2 with migrate: true and an
        // incompatible field: FakeLifecycle.run_migration receives
        // fromVersion 1, the non-secret values and the set secret keys; its
        // valid result becomes the new snapshot bound in the record.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn settings_failed_migration_keeps_old_values_and_marks_repair() {
        // §11.10 设置迁移 "迁移失败保留旧值": run_migration fails (or returns
        // a secret field): plan has `repair`, the old snapshot file is
        // untouched, and a retry after fixing works.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn settings_fitting_values_carry_over_without_migration() {
        // The same version (or a larger one) whose schema still accepts the
        // values: no run_migration call, the values are carried over.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn settings_secrets_are_kept_by_key_across_updates() {
        // A secret the new schema no longer declares stays in MemorySecrets
        // after the update and is only deleted at uninstall.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn settings_launch_settings_exclude_secrets_in_migrate_mode() {
        // launch_settings(Migrate) has no secret values; Normal has them.
    }
}
