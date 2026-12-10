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
//!   cleared and the instance is activated. A successful write (secret or
//!   not) hands an active instance's coordinator the new start values and
//!   sends its running process `settings/changed` (plan deltas D91); only
//!   settings that no longer fit renew the activation.
//! - [`plan_switch`]: what an update or a source replacement does with the
//!   settings (carry over, migrate through a migration-mode run of the new
//!   revision, or mark "needs repair"). Secrets never take part: they are
//!   kept by key, only the list of set keys is passed to the migration.
//! - [`launch_settings`]: the values an activation starts with.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use codeg_extension::api::logging::LogLevel;
use codeg_extension::api::storage::SettingsValues;
use codeg_extension::ids::{ActivationRef, ContentSha256, InstanceId};
use codeg_extension::install::{now_ms, SettingsBinding, SettingsRepair};
use codeg_extension::layout::ExtensionsLayout;
use codeg_extension::manifest::{Manifest, SettingsSchema};
use codeg_extension::protocol::SETTINGS_CHANGED;
use codeg_extension::runtime::{
    ActivationSpec, LaunchSettings, LifecycleError, MigrationRequest, Revision, RevokeReason,
    RunMode, RuntimeHandle, SettingsDelivery, SwitchEnd, SwitchToken,
};
use codeg_extension::settings::{
    missing_required_secrets, validate_form_values, validate_values, with_defaults,
    SecretInclusion, SecretStore, SecretValue, SettingKey, SettingsAccess, SettingsError,
    SettingsGeneration, SettingsIssue, SettingsProblem, SettingsSnapshot, SettingsTarget,
    SettingsView,
};
use codeg_extension::{ExtError, ExtErrorCode};
use serde_json::{Map, Value};

use super::secrets_index::{self, SecretBackend};
use super::store::{self, StoreGuard};
use super::transition::{self, hold, ActivationCause, SwitchLease, SwitchOp};
use super::{dev_link, ExtensionsCtx, InstallError};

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
        view_now(&self.ctx, instance).await
    }

    async fn write_values(
        &self,
        instance: &InstanceId,
        expected: &SettingsTarget,
        values: Map<String, Value>,
    ) -> Result<SettingsView, SettingsError> {
        write_snapshot(&self.ctx, instance, expected, values, true).await
    }

    async fn write_secret(
        &self,
        instance: &InstanceId,
        expected: &SettingsTarget,
        key: &SettingKey,
        value: Option<SecretValue>,
    ) -> Result<SettingsView, SettingsError> {
        write_secret_value(&self.ctx, instance, expected, key, value).await
    }

    async fn resolve(
        &self,
        instance: &InstanceId,
        secrets: SecretInclusion,
    ) -> Result<Map<String, Value>, SettingsError> {
        resolve_values(&self.ctx, instance, secrets).await
    }
}

/// Resets the non-secret values to the schema's defaults (stores an empty
/// value map): the same checks as `write_values` (the generation, the
/// cleanup barrier), except that the empty map is not checked against the
/// schema (a required field without a default then shows as an issue).
pub async fn reset(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    target: &SettingsTarget,
) -> Result<SettingsView, SettingsError> {
    write_snapshot(ctx, instance, target, Map::new(), false).await
}

/// The secret keys of `schema` that have a value for `instance` (asks the
/// backend for each recorded key). An unreadable store is an error, never
/// "none set". Blocking.
pub fn set_secret_keys(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    schema: &SettingsSchema,
) -> Result<BTreeSet<String>, SettingsError> {
    secret_keys_set(&ctx.layout, ctx.secrets.as_ref(), instance, schema)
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
    let Some(schema) = schema.cloned() else {
        return Ok(LaunchSettings::default());
    };
    let layout = ctx.layout.clone();
    let secrets = Arc::clone(&ctx.secrets);
    let instance = instance.clone();
    blocking(move || {
        checked_launch_settings(&layout, secrets.as_ref(), &instance, &schema, binding, mode)
            .map(|(settings, _)| settings)
    })
    .await
}

/// [`launch_settings`] and what in the stored settings does not fit
/// `schema` ([`fit_issues`]), from one read of each secret field: the set
/// secret keys are the fields that came back with a value (each read may
/// ask the system keychain). The activation's eligibility check uses both
/// at once, so a start reads every secret once. Blocking.
pub(super) fn checked_launch_settings(
    layout: &ExtensionsLayout,
    secrets: &dyn SecretBackend,
    instance: &InstanceId,
    schema: &SettingsSchema,
    binding: Option<SettingsBinding>,
    mode: RunMode,
) -> Result<(LaunchSettings, Vec<SettingsIssue>), SettingsError> {
    let stored = stored_values(layout, instance, binding)?;
    let secret = secret_values(layout, secrets, instance, schema)?;
    let set_secret_keys: BTreeSet<String> = secret.keys().cloned().collect();
    let issues = validate_values(schema, &stored, &set_secret_keys)
        .err()
        .unwrap_or_default();
    let mut values = with_defaults(schema, &stored);
    if mode == RunMode::Normal {
        values.extend(secret);
    }
    Ok((
        LaunchSettings {
            values,
            set_secret_keys,
        },
        issues,
    ))
}

/// What a revision switch does with the settings. Nothing of it is on disk
/// yet: [`commit_plan`] writes it in the switch's record write.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsPlan {
    /// Values for a new snapshot, written under the lock of the record
    /// write that names it (cases 1 and 2); `None` keeps [`Self::keep`].
    pub write: Option<SettingsSnapshot>,
    /// The binding the new record keeps when nothing is written: the old
    /// one (case 3), or none when the new revision declares no settings.
    pub keep: Option<SettingsBinding>,
    /// Set when the settings do not fit the new revision: it is switched to
    /// but stays inactive until they are repaired.
    pub repair: Option<SettingsRepair>,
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
///    invalid): keep the old snapshot and return a `repair` marker.
///
/// Writes nothing: the new snapshot is written by [`commit_plan`] under the
/// same `extensions.lock` acquisition as the record write that names it, so
/// another Codeg's startup recovery never finds it unreferenced, and a
/// switch that does not commit leaves nothing behind. A required secret not
/// yet set also gives a `repair` marker.
///
/// In case 3 the plan keeps naming the old snapshot (`keep` is `current`),
/// so the settings form shows the old values to repair and a later retry
/// still has them; startup recovery keeps what a record names. A required
/// secret that is missing does not stop the values from being carried over
/// or migrated (secrets are set one at a time, in the form).
pub async fn plan_switch(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    current: Option<SettingsBinding>,
    manifest: Arc<Manifest>,
    package_dir: &Path,
    token: &SwitchToken,
) -> Result<SettingsPlan, InstallError> {
    let Some(schema) = manifest.settings_schema().cloned() else {
        return Ok(SettingsPlan {
            write: None,
            keep: None,
            repair: None,
        });
    };
    let layout = ctx.layout.clone();
    let secrets = Arc::clone(&ctx.secrets);
    let probe = instance.clone();
    let checked = schema.clone();
    let (old_values, set_keys) = store::off_thread(move || {
        let values = stored_values(&layout, &probe, current)?;
        let keys = secret_keys_set(&layout, secrets.as_ref(), &probe, &checked)?;
        Ok((values, keys))
    })
    .await?;

    let kept: Map<String, Value> = old_values
        .iter()
        .filter(|(key, _)| schema.field(key).is_some_and(|field| !field.secret))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let fitted = match validate_form_values(&schema, &kept, &set_keys) {
        Ok(()) => Ok(kept),
        Err(issues) => {
            let from_version = current
                .map(|binding| binding.schema_version)
                .filter(|from| schema.migrate && schema.version > *from);
            match from_version {
                Some(from_version) => {
                    migrate(
                        ctx,
                        instance,
                        &manifest,
                        &schema,
                        package_dir,
                        token,
                        from_version,
                        &old_values,
                        &set_keys,
                        issues,
                    )
                    .await?
                }
                None => Err(issues),
            }
        }
    };
    match fitted {
        Ok(values) => {
            let missing = missing_required_secrets(&schema, &set_keys);
            let repair = (!missing.is_empty()).then(|| SettingsRepair {
                issues: missing
                    .into_iter()
                    .map(|key| SettingsIssue::at(key, SettingsProblem::SecretRequired))
                    .collect(),
                since_ms: now_ms(),
            });
            Ok(SettingsPlan {
                write: Some(SettingsSnapshot::new(schema.version, values)),
                keep: None,
                repair,
            })
        }
        Err(issues) => Ok(SettingsPlan {
            write: None,
            keep: current,
            repair: Some(SettingsRepair {
                issues,
                since_ms: now_ms(),
            }),
        }),
    }
}

/// The settings part of a switch's record write, under its lock: writes
/// `write` as the next snapshot of `instance` (after the highest on disk and
/// after `bound`, the generation the record names now) and returns its
/// binding; without one, returns `keep`. Blocking.
pub(super) fn commit_plan(
    layout: &ExtensionsLayout,
    guard: &StoreGuard,
    instance: &InstanceId,
    bound: Option<SettingsGeneration>,
    write: Option<SettingsSnapshot>,
    keep: Option<SettingsBinding>,
) -> Result<Option<SettingsBinding>, InstallError> {
    let Some(snapshot) = write else {
        return Ok(keep);
    };
    let generation = store::next_settings_generation(layout, instance, bound)?;
    store::save_settings_snapshot(layout, guard, instance, generation, &snapshot)?;
    Ok(Some(SettingsBinding {
        generation,
        schema_version: snapshot.schema_version,
    }))
}

// ── Internals ──────────────────────────────────────────────────────────

/// What a settings operation reads of one instance (no lock).
struct Current {
    target: SettingsTarget,
    schema: Option<SettingsSchema>,
    binding: Option<SettingsBinding>,
}

fn storage(message: impl std::fmt::Display) -> SettingsError {
    SettingsError::Storage {
        message: message.to_string(),
    }
}

/// An installer error as the settings interface says it.
fn to_settings_error(instance: &InstanceId, error: InstallError) -> SettingsError {
    match error {
        InstallError::NotFound { .. } => SettingsError::NotFound {
            instance: instance.clone(),
        },
        InstallError::PendingCleanup { .. } => SettingsError::PendingCleanup {
            instance: instance.clone(),
        },
        InstallError::Settings(inner) => *inner,
        InstallError::Ext(inner) => SettingsError::Ext(inner),
        busy @ InstallError::Busy { .. } => {
            SettingsError::Ext(Box::new(ExtError::conflict(busy.to_string())))
        }
        other => storage(other),
    }
}

/// Runs blocking settings work off the async threads.
async fn blocking<T, F>(work: F) -> Result<T, SettingsError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, SettingsError> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| storage(format!("a settings task failed: {error}")))?
}

fn empty_schema() -> SettingsSchema {
    SettingsSchema {
        version: 1,
        migrate: false,
        fields: Vec::new(),
    }
}

async fn load_current(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
) -> Result<Current, SettingsError> {
    let (target, folder, binding) = match instance {
        InstanceId::Installed(id) => {
            let records = store::load_records(ctx)
                .await
                .map_err(|error| to_settings_error(instance, error))?;
            let record = records.get(id).ok_or_else(|| SettingsError::NotFound {
                instance: instance.clone(),
            })?;
            (
                SettingsTarget::Installed {
                    record: record.generation,
                },
                ctx.layout.revision_dir(id, &record.content_sha256),
                record.settings,
            )
        }
        InstanceId::Dev(id) => {
            let link = dev_link::link_record(ctx, id).ok_or_else(|| SettingsError::NotFound {
                instance: instance.clone(),
            })?;
            (
                SettingsTarget::Dev {
                    link: link.generation,
                },
                link.path.clone(),
                link.settings,
            )
        }
    };
    let manifest = blocking(move || store::read_manifest(&folder).map_err(storage)).await?;
    Ok(Current {
        target,
        schema: manifest.settings_schema().cloned(),
        binding,
    })
}

fn check_target(current: &Current, expected: &SettingsTarget) -> Result<(), SettingsError> {
    if current.target == *expected {
        Ok(())
    } else {
        Err(SettingsError::Stale {
            expected: *expected,
            current: current.target,
        })
    }
}

/// The stored non-secret values the snapshot `binding` names (none when it
/// names none, or its file is gone). Blocking.
pub(super) fn stored_values(
    layout: &ExtensionsLayout,
    instance: &InstanceId,
    binding: Option<SettingsBinding>,
) -> Result<Map<String, Value>, SettingsError> {
    let Some(binding) = binding else {
        return Ok(Map::new());
    };
    match store::load_settings_snapshot(layout, instance, binding.generation) {
        Ok(Some(snapshot)) => Ok(snapshot.values),
        Ok(None) => Ok(Map::new()),
        Err(error) => Err(storage(error)),
    }
}

/// The secret fields of `schema` with a value for `instance`, as the
/// backend answers for each declared secret field. The key index is not
/// consulted: it only drives the uninstall cleanup, and a value restored
/// with a backup (server mode's `settings-secrets.json`) is there even when
/// the index no longer lists its key. Blocking.
pub(super) fn secret_keys_set(
    layout: &ExtensionsLayout,
    secrets: &dyn SecretBackend,
    instance: &InstanceId,
    schema: &SettingsSchema,
) -> Result<BTreeSet<String>, SettingsError> {
    let _ = layout;
    let mut set = BTreeSet::new();
    for field in schema.secret_fields() {
        match secrets.get(instance, SecretStore::Settings, &field.key) {
            Ok(Some(_)) => {
                set.insert(field.key.as_str().to_owned());
            }
            Ok(None) => {}
            Err(error) => return Err(storage(error)),
        }
    }
    Ok(set)
}

/// The secret values of `schema`'s fields, as JSON strings. Blocking.
fn secret_values(
    layout: &ExtensionsLayout,
    secrets: &dyn SecretBackend,
    instance: &InstanceId,
    schema: &SettingsSchema,
) -> Result<Map<String, Value>, SettingsError> {
    let _ = layout;
    let mut values = Map::new();
    for field in schema.secret_fields() {
        match secrets.get(instance, SecretStore::Settings, &field.key) {
            Ok(Some(value)) => {
                values.insert(
                    field.key.as_str().to_owned(),
                    Value::String(value.into_inner()),
                );
            }
            Ok(None) => {}
            Err(error) => return Err(storage(error)),
        }
    }
    Ok(values)
}

/// What does not fit `schema` in the stored settings of `instance` (the
/// eligibility check's step 5). Blocking.
pub(super) fn fit_issues(
    layout: &ExtensionsLayout,
    secrets: &dyn SecretBackend,
    instance: &InstanceId,
    schema: &SettingsSchema,
    binding: Option<SettingsBinding>,
) -> Result<Vec<SettingsIssue>, SettingsError> {
    let values = stored_values(layout, instance, binding)?;
    let keys = secret_keys_set(layout, secrets, instance, schema)?;
    Ok(validate_values(schema, &values, &keys)
        .err()
        .unwrap_or_default())
}

async fn view_now(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
) -> Result<SettingsView, SettingsError> {
    let current = load_current(ctx, instance).await?;
    let layout = ctx.layout.clone();
    let secrets = Arc::clone(&ctx.secrets);
    let probe = instance.clone();
    let schema = current.schema.clone();
    let binding = current.binding;
    let (values, set_secret_keys) = blocking(move || {
        let values = stored_values(&layout, &probe, binding)?;
        let keys = match &schema {
            Some(schema) => secret_keys_set(&layout, secrets.as_ref(), &probe, schema)?,
            None => BTreeSet::new(),
        };
        Ok((values, keys))
    })
    .await?;
    let issues = current
        .schema
        .as_ref()
        .map(|schema| {
            validate_values(schema, &values, &set_secret_keys)
                .err()
                .unwrap_or_default()
        })
        .unwrap_or_default();
    Ok(SettingsView {
        instance: instance.clone(),
        target: current.target,
        schema: current.schema,
        values,
        set_secret_keys,
        issues,
        revision: Some(settings_revision(instance)),
    })
}

/// `SettingsView::revision` (CCR B2-2): a nonce of this process and a count
/// of the settings writes of each instance it made, so a secret written
/// again (which changes no other field of the view) still shows as a
/// change. Kept in memory: a restarted host has another nonce, so a value
/// read before never equals one read after.
struct SettingsRevisions {
    nonce: String,
    writes: Mutex<BTreeMap<InstanceId, u64>>,
}

static SETTINGS_REVISIONS: LazyLock<SettingsRevisions> = LazyLock::new(|| SettingsRevisions {
    nonce: uuid::Uuid::new_v4().simple().to_string(),
    writes: Mutex::new(BTreeMap::new()),
});

/// The current revision of `instance`'s settings.
fn settings_revision(instance: &InstanceId) -> String {
    let revisions = &*SETTINGS_REVISIONS;
    let writes = revisions
        .writes
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(instance)
        .copied()
        .unwrap_or(0);
    format!("{}:{writes}", revisions.nonce)
}

/// Moves `instance`'s settings revision on (after a successful write).
fn advance_settings_revision(instance: &InstanceId) {
    *SETTINGS_REVISIONS
        .writes
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(instance.clone())
        .or_insert(0) += 1;
}

async fn resolve_values(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    inclusion: SecretInclusion,
) -> Result<Map<String, Value>, SettingsError> {
    let current = load_current(ctx, instance).await?;
    let Some(schema) = current.schema else {
        return Ok(Map::new());
    };
    let layout = ctx.layout.clone();
    let secrets = Arc::clone(&ctx.secrets);
    let probe = instance.clone();
    let binding = current.binding;
    blocking(move || {
        let stored = stored_values(&layout, &probe, binding)?;
        let mut values = with_defaults(&schema, &stored);
        if inclusion == SecretInclusion::Include {
            values.extend(secret_values(&layout, secrets.as_ref(), &probe, &schema)?);
        }
        Ok(values)
    })
    .await
}

/// A form write of the non-secret values (and the reset): under switch
/// ownership, the generation and the cleanup barrier checked, a new
/// snapshot written and the record (or link) pointed at it under
/// `extensions.lock`; then the repair check and activation (D79).
async fn write_snapshot(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    expected: &SettingsTarget,
    values: Map<String, Value>,
    validate: bool,
) -> Result<SettingsView, SettingsError> {
    let lease = transition::acquire(ctx, instance, SwitchOp::Settings)
        .await
        .map_err(|error| to_settings_error(instance, error))?;
    let current = load_current(ctx, instance).await?;
    check_target(&current, expected)?;
    let schema = current.schema.clone().unwrap_or_else(empty_schema);
    {
        let layout = ctx.layout.clone();
        let secrets = Arc::clone(&ctx.secrets);
        let probe = instance.clone();
        let checked = schema.clone();
        let candidate = values.clone();
        blocking(move || {
            if secrets_index::is_pending_cleanup(&layout, &probe).map_err(storage)? {
                return Err(SettingsError::PendingCleanup { instance: probe });
            }
            if validate {
                let keys = secret_keys_set(&layout, secrets.as_ref(), &probe, &checked)?;
                validate_form_values(&checked, &candidate, &keys)
                    .map_err(|issues| SettingsError::Invalid { issues })?;
            }
            Ok(())
        })
        .await?;
    }
    let expected = *expected;
    let schema_version = schema.version;
    match instance {
        InstanceId::Installed(id) => {
            let guard = Arc::new(
                store::lock(&ctx.layout, ctx.lock_wait)
                    .await
                    .map_err(|error| to_settings_error(instance, error))?,
            );
            let id = id.clone();
            let owner = instance.clone();
            let token = lease.token.clone();
            let written =
                store::update_records_locked(ctx, &guard, move |layout, guard, records| {
                    let record =
                        records
                            .extensions
                            .get_mut(&id)
                            .ok_or_else(|| InstallError::NotFound {
                                instance: owner.to_string(),
                            })?;
                    let now = SettingsTarget::Installed {
                        record: record.generation,
                    };
                    if now != expected || !token.is_valid() {
                        return Err(InstallError::from(SettingsError::Stale {
                            expected,
                            current: now,
                        }));
                    }
                    let replaced = record.settings.map(|binding| binding.generation);
                    let generation = store::next_settings_generation(layout, &owner, replaced)?;
                    store::save_settings_snapshot(
                        layout,
                        guard,
                        &owner,
                        generation,
                        &SettingsSnapshot::new(schema_version, values),
                    )?;
                    record.settings = Some(SettingsBinding {
                        generation,
                        schema_version,
                    });
                    store::commit_change(record);
                    Ok((generation, replaced))
                })
                .await
                .map_err(|error| to_settings_error(instance, error))?;
            // Committed (the records are written): the older snapshots go,
            // under the same lock.
            let held = Arc::clone(&guard);
            let layout = ctx.layout.clone();
            let owner = instance.clone();
            let (generation, replaced) = written;
            let _ = store::locked(&guard, move || {
                store::prune_settings_snapshots(&layout, &held, &owner, generation, replaced);
                Ok(())
            })
            .await;
            drop(guard);
        }
        InstanceId::Dev(_) => {
            let guard = Arc::new(
                store::lock(&ctx.layout, ctx.lock_wait)
                    .await
                    .map_err(|error| to_settings_error(instance, error))?,
            );
            let held = Arc::clone(&guard);
            let layout = ctx.layout.clone();
            let owner = instance.clone();
            let links = Arc::clone(ctx);
            let token = lease.token.clone();
            // One critical section: the link generation and the switch
            // checked, the snapshot written and the link pointed at it; a
            // snapshot whose binding is refused is removed again, so a later
            // link never adopts values that were refused.
            store::locked(&guard, move || {
                let guard: &StoreGuard = &held;
                let InstanceId::Dev(id) = &owner else {
                    return Ok(());
                };
                let now = dev_link::link_record(&links, id).map(|link| SettingsTarget::Dev {
                    link: link.generation,
                });
                let bound = match now {
                    None => {
                        return Err(InstallError::NotFound {
                            instance: owner.to_string(),
                        })
                    }
                    Some(now) if now != expected || !token.is_valid() => {
                        return Err(InstallError::from(SettingsError::Stale {
                            expected,
                            current: now,
                        }))
                    }
                    Some(_) => dev_link::link_record(&links, id)
                        .and_then(|link| link.settings)
                        .map(|binding| binding.generation),
                };
                if secrets_index::is_pending_cleanup(&layout, &owner)? {
                    return Err(InstallError::PendingCleanup {
                        id: owner.extension_id().clone(),
                    });
                }
                let generation = store::next_settings_generation(&layout, &owner, bound)?;
                store::save_settings_snapshot(
                    &layout,
                    guard,
                    &owner,
                    generation,
                    &SettingsSnapshot::new(schema_version, values),
                )?;
                let bound_now = bind_dev_settings(
                    &links,
                    &owner,
                    expected,
                    &token,
                    SettingsBinding {
                        generation,
                        schema_version,
                    },
                );
                if let Err(error) = bound_now {
                    store::remove_settings_snapshot(&layout, guard, &owner, generation)?;
                    return Err(InstallError::from(error));
                }
                // Bound: the older snapshots go (a link made again picks up
                // the newest, this one).
                store::prune_settings_snapshots(&layout, guard, &owner, generation, bound);
                Ok(())
            })
            .await
            .map_err(|error| to_settings_error(instance, error))?;
            drop(guard);
        }
    }
    transition::announce(ctx, Some(instance));
    hand_over_written(ctx, instance, lease).await;
    view_now(ctx, instance).await
}

/// Points the link of `instance` at a new snapshot, when it is still the
/// link generation the form was read at and the write still owns the
/// instance (checked under the links' mutex, which an unlink removes the
/// link under after taking the switch over: a write that binds here
/// happened before the unlink).
fn bind_dev_settings(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    expected: SettingsTarget,
    token: &SwitchToken,
    binding: SettingsBinding,
) -> Result<(), SettingsError> {
    let mut links = hold(&ctx.dev_links.links);
    if !token.is_valid() {
        return Err(SettingsError::NotFound {
            instance: instance.clone(),
        });
    }
    let link = links
        .get_mut(instance.extension_id())
        .ok_or_else(|| SettingsError::NotFound {
            instance: instance.clone(),
        })?;
    let now = SettingsTarget::Dev {
        link: link.record.generation,
    };
    if now != expected {
        return Err(SettingsError::Stale {
            expected,
            current: now,
        });
    }
    link.record.settings = Some(binding);
    Ok(())
}

/// One secret field set or cleared: the key recorded in the index first,
/// durably, then the value, both under `extensions.lock`.
async fn write_secret_value(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    expected: &SettingsTarget,
    key: &SettingKey,
    value: Option<SecretValue>,
) -> Result<SettingsView, SettingsError> {
    let lease = transition::acquire(ctx, instance, SwitchOp::Settings)
        .await
        .map_err(|error| to_settings_error(instance, error))?;
    let current = load_current(ctx, instance).await?;
    check_target(&current, expected)?;
    let is_secret = current
        .schema
        .as_ref()
        .and_then(|schema| schema.field(key.as_str()))
        .is_some_and(|field| field.secret);
    if !is_secret {
        return Err(SettingsError::NotASecret {
            key: key.as_str().to_owned(),
        });
    }
    let guard = Arc::new(
        store::lock(&ctx.layout, ctx.lock_wait)
            .await
            .map_err(|error| to_settings_error(instance, error))?,
    );
    let held = Arc::clone(&guard);
    let layout = ctx.layout.clone();
    let secrets = Arc::clone(&ctx.secrets);
    let owner = instance.clone();
    let field = key.clone();
    let token = lease.token.clone();
    let target = *expected;
    let links = Arc::clone(ctx);
    // The commit and what follows it in one task that owns the lock guard
    // and the lease: the secret commits on the blocking pool whether or not
    // the request still waits, so a request dropped mid-write must not stop
    // the revision from moving.
    let commit = async move {
        let written = store::locked(&guard, move || {
            let guard: &StoreGuard = &held;
            if !token.is_valid() {
                return Err(InstallError::NotFound {
                    instance: owner.to_string(),
                });
            }
            // Checked again under the lock: another Codeg on this data
            // directory may have uninstalled or replaced it meanwhile.
            let now =
                match &owner {
                    InstanceId::Installed(id) => store::load_records_blocking(&layout)?
                        .get(id)
                        .map(|record| SettingsTarget::Installed {
                            record: record.generation,
                        }),
                    InstanceId::Dev(id) => {
                        dev_link::link_record(&links, id).map(|link| SettingsTarget::Dev {
                            link: link.generation,
                        })
                    }
                };
            match now {
                None => {
                    return Err(InstallError::NotFound {
                        instance: owner.to_string(),
                    })
                }
                Some(now) if now != target => {
                    return Err(InstallError::from(SettingsError::Stale {
                        expected: target,
                        current: now,
                    }))
                }
                Some(_) => {}
            }
            match value {
                Some(value) => {
                    secrets_index::record_key(
                        &layout,
                        guard,
                        &owner,
                        SecretStore::Settings,
                        &field,
                    )?;
                    secrets.set(&owner, SecretStore::Settings, &field, &value)?;
                }
                None => {
                    if secrets_index::is_pending_cleanup(&layout, &owner)? {
                        return Err(InstallError::PendingCleanup {
                            id: owner.extension_id().clone(),
                        });
                    }
                    secrets.delete(&owner, SecretStore::Settings, &field)?;
                }
            }
            Ok(())
        })
        .await;
        drop(guard);
        written
    };
    commit_and_hand_over(ctx, instance, lease, commit).await?;
    view_now(ctx, instance).await
}

/// What follows a committed settings write: [`after_write`] under the
/// write's `lease`, then the revision moves and the clients hear of it
/// again: only with the new settings handed to the extension (or its next
/// start carrying them) may a client take an answer as one given under them.
/// A refused hand-over retried later moves the revision once more when it
/// lands (`try_pending_settings`). In a task of its own, which owns the
/// lease: a dropped request does not stop it half-way, so the committed
/// write always moves the revision.
async fn hand_over_written(ctx: &Arc<ExtensionsCtx>, instance: &InstanceId, lease: SwitchLease) {
    let owner = Arc::clone(ctx);
    let written = instance.clone();
    let task = tokio::spawn(async move {
        after_write(&owner, &lease).await;
        advance_settings_revision(&written);
        transition::announce(&owner, Some(&written));
        drop(lease);
    });
    if let Err(error) = task.await {
        tracing::warn!(
            target: "codeg_lib::harness::extensions::settings",
            %instance,
            "[extensions] the settings were saved, but handing them over did not finish: {error}"
        );
    }
}

/// [`hand_over_written`] for a write that still has to commit, in one task
/// that owns the lease from the commit on: a dropped request stops neither
/// the commit nor what follows it, so a committed write always moves the
/// revision. The error is the commit's.
async fn commit_and_hand_over<F>(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    lease: SwitchLease,
    commit: F,
) -> Result<(), SettingsError>
where
    F: std::future::Future<Output = Result<(), InstallError>> + Send + 'static,
{
    let owner = Arc::clone(ctx);
    let written = instance.clone();
    let task = tokio::spawn(async move {
        let committed = commit.await;
        if committed.is_ok() {
            transition::announce(&owner, Some(&written));
            after_write(&owner, &lease).await;
            advance_settings_revision(&written);
            transition::announce(&owner, Some(&written));
        }
        drop(lease);
        committed
    });
    match task.await {
        Ok(committed) => committed.map_err(|error| to_settings_error(instance, error)),
        Err(error) => Err(to_settings_error(
            instance,
            InstallError::Storage {
                message: format!("the settings write did not finish: {error}"),
            },
        )),
    }
}

/// After a settings write (D79, D91), under the write's switch ownership.
/// An activation whose settings still fit keeps running: the coordinator
/// gets the new start values (`ExtensionLifecycle::replace_settings`, so a
/// later start, after an idle reap or a crash, uses them) and the running
/// process is told (`settings/changed`); a secret write is no different.
/// Only an activation whose settings no longer fit (a required secret
/// cleared), or one the coordinator no longer has, is drained and goes
/// through the eligibility check again. One that is not activated is
/// activated when it should run (that clears a repair marker the settings
/// no longer earn); a disabled one whose settings now fit loses its repair
/// marker.
async fn after_write(ctx: &Arc<ExtensionsCtx>, lease: &SwitchLease) {
    let instance = &lease.instance;
    if let Some(activation) = transition::current_activation(ctx, instance) {
        if settings_fit(ctx, instance).await && deliver_settings(ctx, lease, &activation).await {
            return;
        }
        if !lease.token.is_valid() {
            return;
        }
        transition::drain_logged(ctx, lease, RevokeReason::Reloaded).await;
    }
    let should_run = match instance {
        InstanceId::Installed(id) => {
            let record = match store::load_records(ctx).await {
                Ok(records) => records.get(id).cloned(),
                Err(_) => None,
            };
            let Some(record) = record else {
                // Uninstalled meanwhile: nothing comes back (E2Efix5).
                transition::settle_switch(lease, SwitchEnd::Done);
                return;
            };
            let runs = record.enabled && record.stop_intent.is_none();
            if !runs && record.settings_repair.is_some() {
                clear_repair_if_fits(ctx, &record).await;
            }
            runs
        }
        InstanceId::Dev(id) => dev_link::may_run(ctx, id),
    };
    if !should_run {
        // Not meant to run (disabled, stopping): a drain above
        // took nothing down that should come back (E2Efix5).
        transition::settle_switch(lease, SwitchEnd::Done);
        return;
    }
    if let Err(error) = transition::activate(ctx, lease, ActivationCause::SettingsRepaired).await {
        tracing::warn!(
            target: "codeg_lib::harness::extensions::settings",
            %instance,
            "[extensions] settings saved, but the extension did not start: {error}"
        );
    }
}

/// Whether the stored settings of `instance` fit its schema now (every
/// required secret set). `false` when they cannot be read.
async fn settings_fit(ctx: &Arc<ExtensionsCtx>, instance: &InstanceId) -> bool {
    let Ok(current) = load_current(ctx, instance).await else {
        return false;
    };
    let Some(schema) = current.schema else {
        return true;
    };
    let layout = ctx.layout.clone();
    let secrets = Arc::clone(&ctx.secrets);
    let probe = instance.clone();
    let binding = current.binding;
    blocking(move || fit_issues(&layout, secrets.as_ref(), &probe, &schema, binding))
        .await
        .is_ok_and(|issues| issues.is_empty())
}

/// Clears the repair marker of `record` when its settings fit now.
async fn clear_repair_if_fits(
    ctx: &Arc<ExtensionsCtx>,
    record: &codeg_extension::install::InstallRecord,
) {
    let layout = ctx.layout.clone();
    let secrets = Arc::clone(&ctx.secrets);
    let checked = record.clone();
    let fits = store::off_thread(move || {
        let instance = InstanceId::installed(checked.id.clone());
        let dir = layout.revision_dir(&checked.id, &checked.content_sha256);
        let manifest = store::read_manifest(&dir)?;
        let issues = match manifest.settings_schema() {
            Some(schema) => fit_issues(
                &layout,
                secrets.as_ref(),
                &instance,
                schema,
                checked.settings,
            )?,
            None => Vec::new(),
        };
        Ok(issues.is_empty())
    })
    .await;
    if let Ok(true) = fits {
        let cleared = store::modify_record(ctx, &record.id, |record| {
            record.settings_repair = None;
            Ok(())
        })
        .await;
        if let Err(error) = cleared {
            tracing::warn!(
                target: "codeg_lib::harness::extensions::settings",
                id = %record.id,
                "[extensions] the settings repair marker stays: {error}"
            );
        }
    }
}

/// Hands `activation` the settings as they are now (D91): the coordinator
/// replaces the values it starts processes of the activation with, and the
/// process attached right now, if any, is sent `settings/changed` (every
/// current value, secrets included, as `initialize.settings` carries them).
/// A process still starting is told by the coordinator once it runs.
///
/// The replacement and the notification happen while `lease` still owns the
/// instance, under the switch table's mutex: a write that was taken over
/// (and whose values a later write may have replaced since) hands nothing
/// over. `true` when the coordinator took them; `false` when the settings
/// could not be read, the lease was taken over, the activation is no
/// longer the coordinator's current one, or the open process refused the
/// notification (its queue is full): the caller then renews the activation
/// (it does nothing once taken over).
async fn deliver_settings(
    ctx: &Arc<ExtensionsCtx>,
    lease: &SwitchLease,
    activation: &ActivationRef,
) -> bool {
    let instance = &activation.instance;
    let current = match load_current(ctx, instance).await {
        Ok(current) => current,
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::harness::extensions::settings",
                %instance,
                "[extensions] the new settings were not handed to the extension: {error}"
            );
            return false;
        }
    };
    let settings = match launch_settings(
        ctx,
        instance,
        current.schema.as_ref(),
        current.binding,
        RunMode::Normal,
    )
    .await
    {
        Ok(settings) => settings,
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::harness::extensions::settings",
                %instance,
                "[extensions] the new settings were not handed to the extension: {error}"
            );
            return false;
        }
    };
    let params = match serde_json::to_value(SettingsValues {
        values: settings.values.clone(),
    }) {
        Ok(params) => params,
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::harness::extensions::settings",
                %instance,
                "[extensions] the new settings were not handed to the extension: {error}"
            );
            return false;
        }
    };
    // Synchronous from here: the replacement and the notification are
    // queued in the order the writes own the instance.
    let delivered = transition::while_owning(ctx, lease, || {
        let handle = match ctx.lifecycle.replace_settings(activation, settings) {
            Ok(SettingsDelivery::Running(handle)) => handle,
            Ok(SettingsDelivery::NotRunning) => return Some(None),
            Err(error) => {
                tracing::debug!(
                    target: "codeg_lib::harness::extensions::settings",
                    %activation,
                    "[extensions] the settings were not replaced: {error}"
                );
                return None;
            }
        };
        let mut sent = hold(&ctx.switches.settings_sent);
        let serial = {
            let latest = sent.entry(instance.clone()).or_insert(0);
            *latest += 1;
            *latest
        };
        match handle.notify(SETTINGS_CHANGED, params.clone()) {
            Ok(()) => Some(None),
            // Replaced already: a closed connection is a process that is
            // gone, and whatever starts next reads the new values.
            Err(_) if !handle.is_open() => Some(None),
            // Anything but a full queue will not pass on a retry either
            // (the settings do not fit in a message, say): the caller
            // renews the activation, whose start carries them.
            Err(error) if !error.is(ExtErrorCode::RateLimited) => {
                tracing::warn!(
                    target: "codeg_lib::harness::extensions::settings",
                    %activation,
                    "[extensions] settings/changed refused, restarting the extension: {error}"
                );
                None
            }
            // Its queue is full: kept for a retry, which a later delivery
            // supersedes. The activation keeps running.
            Err(error) => {
                tracing::debug!(
                    target: "codeg_lib::harness::extensions::settings",
                    %activation,
                    "[extensions] settings/changed not queued yet, retrying: {error}"
                );
                drop(sent);
                Some(Some(PendingSettings {
                    instance: instance.clone(),
                    serial,
                    handle,
                    params,
                }))
            }
        }
    });
    match delivered.flatten() {
        Some(Some(pending)) => {
            retry_settings_changed(ctx, pending);
            true
        }
        Some(None) => true,
        None => false,
    }
}

/// A `settings/changed` an open connection refused (its queue was full).
struct PendingSettings {
    instance: InstanceId,
    /// Its delivery serial ([`super::transition::SwitchTable::settings_sent`]).
    serial: u64,
    handle: Arc<dyn RuntimeHandle>,
    params: Value,
}

/// The first wait before a refused `settings/changed` is tried again
/// (doubling up to [`SETTINGS_RETRY_MAX`]).
const SETTINGS_RETRY: Duration = Duration::from_millis(50);

/// The longest wait between two tries of a refused `settings/changed`.
const SETTINGS_RETRY_MAX: Duration = Duration::from_secs(1);

/// Tries `pending` again until it is queued, a later delivery supersedes it,
/// the connection closes (whatever starts next reads the new values), or
/// the installer shuts down. A task the installer's shutdown joins.
fn retry_settings_changed(ctx: &Arc<ExtensionsCtx>, pending: PendingSettings) {
    let owner = Arc::clone(ctx);
    let shutdown = ctx.shutdown.clone();
    let task = tokio::spawn(async move {
        let mut delay = SETTINGS_RETRY;
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(delay) => {}
            }
            if !try_pending_settings(&owner, &pending) {
                return;
            }
            delay = (delay * 2).min(SETTINGS_RETRY_MAX);
        }
    });
    hold(&ctx.tasks).push(task);
}

/// One try of a refused `settings/changed`, under the delivery serial's
/// mutex. `true` when it is still pending (refused again while open).
fn try_pending_settings(ctx: &Arc<ExtensionsCtx>, pending: &PendingSettings) -> bool {
    let outcome = {
        let sent = hold(&ctx.switches.settings_sent);
        if sent.get(&pending.instance) != Some(&pending.serial) || !pending.handle.is_open() {
            return false;
        }
        pending
            .handle
            .notify(SETTINGS_CHANGED, pending.params.clone())
    };
    match outcome {
        Ok(()) => {
            // Handed over at last: answers given before were given under the
            // old settings (see `SettingsView::revision`).
            advance_settings_revision(&pending.instance);
            transition::announce(ctx, Some(&pending.instance));
            false
        }
        // Still a full queue: try again. Anything else will not pass on a
        // later try either; the next start carries the values.
        Err(error) => error.is(ExtErrorCode::RateLimited) && pending.handle.is_open(),
    }
}

/// Step 2 of [`plan_switch`]: the migration run of the new revision.
/// `Ok(Err(issues))` when it failed or its result does not fit (the
/// switch goes on with a repair marker); `Err` only when the switch lost
/// ownership meanwhile.
#[allow(clippy::too_many_arguments)]
async fn migrate(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    manifest: &Arc<Manifest>,
    schema: &SettingsSchema,
    package_dir: &Path,
    token: &SwitchToken,
    from_version: u32,
    old_values: &Map<String, Value>,
    set_keys: &BTreeSet<String>,
    carry_issues: Vec<SettingsIssue>,
) -> Result<Result<Map<String, Value>, Vec<SettingsIssue>>, InstallError> {
    // The revision directory is named after the tree hash.
    let content = package_dir
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| ContentSha256::new(name).ok());
    let Some(content) = content else {
        return Ok(Err(carry_issues));
    };
    let value: Map<String, Value> = old_values
        .iter()
        .filter(|(key, _)| !schema.field(key).is_some_and(|field| field.secret))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let spec = ActivationSpec {
        instance: instance.clone(),
        revision: Revision::Installed {
            content_sha256: content,
        },
        package_dir: package_dir.to_path_buf(),
        data_dir: ctx.layout.data_dir(instance),
        manifest: Arc::clone(manifest),
        granted: manifest.capabilities.clone(),
        settings: LaunchSettings {
            values: value.clone(),
            set_secret_keys: set_keys.clone(),
        },
        mode: RunMode::Migrate,
    };
    let request = MigrationRequest {
        from_version,
        value,
        set_secret_keys: set_keys.clone(),
    };
    match ctx
        .lifecycle
        .run_migration(spec, request, token.clone())
        .await
    {
        Ok(result) => {
            let secret: Vec<SettingsIssue> = result
                .keys()
                .filter(|key| schema.field(key).is_some_and(|field| field.secret))
                .map(|key| SettingsIssue::at(key.as_str(), SettingsProblem::SecretInValues))
                .collect();
            let checked = if secret.is_empty() {
                validate_form_values(schema, &result, set_keys).map(|()| result)
            } else {
                Err(secret)
            };
            if let Err(issues) = &checked {
                // E2E-A L3: the migration ran, but what it returned does not
                // fit; the switch goes on needing repair. Say why, in the
                // server's log and the extension's (keys and problems only,
                // never values).
                let listed = issues
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; ");
                tracing::warn!(
                    target: "codeg_lib::harness::extensions::settings",
                    %instance,
                    "[extensions] the settings migration returned settings the new version refuses: {listed}"
                );
                ctx.lifecycle.host_log(
                    instance,
                    LogLevel::Warn,
                    &format!(
                        "the settings migration returned settings this version refuses \
                         ({listed}); the old settings are kept and need repair"
                    ),
                );
            }
            Ok(checked)
        }
        Err(revoked @ LifecycleError::SwitchRevoked { .. }) => Err(InstallError::from(revoked)),
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::harness::extensions::settings",
                %instance,
                "[extensions] the settings migration failed: {error}"
            );
            Ok(Err(carry_issues))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use codeg_extension::cli_wire::DevLinkResponse;
    use codeg_extension::install::SettingsRepair;
    use codeg_extension::testing::install::{
        code_manifest_json, minimal_manifest_json, write_package,
    };
    use codeg_extension::testing::runtime::LifecycleCall;
    use serde_json::json;

    use super::super::transition::test_kit::{field, id, instance, with_settings, Kit};
    use super::*;

    fn values(value: Value) -> Map<String, Value> {
        value.as_object().cloned().expect("an object")
    }

    fn secret_field(key: &str, required: bool) -> Value {
        json!({ "key": key, "type": "string", "secret": true, "required": required, "title": { "en": key } })
    }

    fn key(raw: &str) -> SettingKey {
        SettingKey::new(raw).expect("key")
    }

    async fn link(kit: &Kit, dir: &Path) {
        let consent = match kit.installer.dev_link(dir, None).await.expect("preview") {
            DevLinkResponse::ConsentRequired { preview } => preview.consent_sha256,
            other => panic!("consent first: {other:?}"),
        };
        kit.installer
            .dev_link(dir, Some(&consent))
            .await
            .expect("link");
    }

    /// Installs a code package with `settings` and writes `stored` as its
    /// values; returns the spec and the package directory.
    async fn installed_with(
        kit: &Kit,
        settings: Value,
        stored: Value,
    ) -> (codeg_extension::install::SourceSpec, PathBuf) {
        let manifest = with_settings(code_manifest_json("acme.board"), settings);
        let installed = kit
            .install_manifest("board", &manifest, &[("dist/index.js", b"one".as_slice())])
            .await;
        let board = instance("acme.board");
        let access = kit.installer.settings_access();
        let view = access.view(&board).await.expect("view");
        access
            .write_values(&board, &view.target, values(stored))
            .await
            .expect("write values");
        installed
    }

    /// Rewrites the package as version 1.1.0 with `settings`.
    fn next_version(dir: &Path, settings: Value) {
        let mut manifest = with_settings(code_manifest_json("acme.board"), settings);
        manifest["version"] = json!("1.1.0");
        write_package(dir, &manifest, &[("dist/index.js", b"two".as_slice())]).expect("v2");
    }

    fn migrations(kit: &Kit) -> Vec<codeg_extension::runtime::MigrationRequest> {
        kit.calls()
            .into_iter()
            .filter_map(|call| match call {
                LifecycleCall::RunMigration { request, .. } => Some(request),
                _ => None,
            })
            .collect()
    }

    fn stored(kit: &Kit) -> Map<String, Value> {
        let record = kit.record("acme.board");
        stored_values(kit.layout(), &instance("acme.board"), record.settings).expect("values")
    }

    #[tokio::test]
    async fn settings_write_values_checks_the_generation() {
        let kit = Kit::new().await;
        let manifest = with_settings(
            minimal_manifest_json("acme.board"),
            json!({ "version": 1, "fields": [field("team", "string")] }),
        );
        kit.install_manifest("board", &manifest, &[]).await;
        let board = instance("acme.board");
        let access = kit.installer.settings_access();
        let view = access.view(&board).await.expect("view");
        // Another change of the record bumps its generation.
        kit.installer
            .set_auto_answer_permissions(&board, false)
            .await
            .expect("record change");
        let stale = access
            .write_values(&board, &view.target, values(json!({ "team": "b" })))
            .await;
        assert!(matches!(stale, Err(SettingsError::Stale { .. })));
        assert_eq!(kit.record("acme.board").settings, None, "nothing written");
    }

    #[tokio::test]
    async fn settings_dev_link_writes_check_the_link_generation() {
        let kit = Kit::new().await;
        let manifest = with_settings(
            code_manifest_json("acme.board"),
            json!({ "version": 1, "fields": [field("team", "string")] }),
        );
        let dir = kit.package("board", &manifest, &[("dist/index.js", b"x".as_slice())]);
        link(&kit, &dir).await;
        let dev = instance("dev:acme.board");
        let access = kit.installer.settings_access();
        let view = access.view(&dev).await.expect("view");
        link(&kit, &dir).await;
        let stale = access
            .write_values(&dev, &view.target, values(json!({ "team": "b" })))
            .await;
        assert!(matches!(stale, Err(SettingsError::Stale { .. })));
        let fresh = access.view(&dev).await.expect("view");
        access
            .write_values(&dev, &fresh.target, values(json!({ "team": "b" })))
            .await
            .expect("the current link generation writes");
    }

    /// The snapshot files of `instance`, by name.
    fn snapshot_files(kit: &Kit, instance: &InstanceId) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(kit.layout().settings_dir(instance))
            .expect("snapshots")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn settings_writes_keep_only_the_current_and_the_replaced_snapshot() {
        let kit = Kit::new().await;
        let manifest = with_settings(
            code_manifest_json("acme.board"),
            json!({ "version": 1, "fields": [field("team", "string")] }),
        );
        kit.install_manifest("board", &manifest, &[("dist/index.js", b"x".as_slice())])
            .await;
        let board = instance("acme.board");
        let access = kit.installer.settings_access();
        let mut replaced = None;
        for team in ["a", "b", "c", "d"] {
            let view = access.view(&board).await.expect("view");
            access
                .write_values(&board, &view.target, values(json!({ "team": team })))
                .await
                .expect("values");
            let current = kit.record("acme.board").settings.expect("bound").generation;
            let mut expected: Vec<String> = replaced
                .into_iter()
                .chain([current])
                .map(|generation: SettingsGeneration| format!("{}.json", generation.0))
                .collect();
            expected.sort();
            assert_eq!(snapshot_files(&kit, &board), expected);
            replaced = Some(current);
        }
        let view = access.view(&board).await.expect("view");
        assert_eq!(view.values.get("team"), Some(&json!("d")));

        // A link's snapshots too (startup recovery never prunes them).
        let dir = kit.package(
            "board-dev",
            &manifest,
            &[("dist/index.js", b"x".as_slice())],
        );
        link(&kit, &dir).await;
        let dev = instance("dev:acme.board");
        for team in ["a", "b", "c"] {
            let view = access.view(&dev).await.expect("view");
            access
                .write_values(&dev, &view.target, values(json!({ "team": team })))
                .await
                .expect("values");
        }
        assert_eq!(snapshot_files(&kit, &dev).len(), 2);
        let view = access.view(&dev).await.expect("view");
        assert_eq!(view.values.get("team"), Some(&json!("c")));
    }

    #[tokio::test]
    async fn settings_secret_values_never_reach_snapshots_or_views() {
        let kit = Kit::new().await;
        let manifest = with_settings(
            minimal_manifest_json("acme.board"),
            json!({ "version": 1, "fields": [secret_field("token", false), field("team", "string")] }),
        );
        kit.install_manifest("board", &manifest, &[]).await;
        let board = instance("acme.board");
        let access = kit.installer.settings_access();
        let view = access.view(&board).await.expect("view");
        access
            .write_secret(
                &board,
                &view.target,
                &key("token"),
                Some(SecretValue::new("s3cret-value")),
            )
            .await
            .expect("secret");
        let view = access.view(&board).await.expect("view");
        let view = access
            .write_values(&board, &view.target, values(json!({ "team": "b" })))
            .await
            .expect("values");
        assert!(view.set_secret_keys.contains("token"));
        assert!(!view.values.contains_key("token"));
        assert!(!serde_json::to_string(&view)
            .expect("json")
            .contains("s3cret-value"));
        let generation = kit
            .record("acme.board")
            .settings
            .expect("snapshot")
            .generation;
        let snapshot =
            std::fs::read_to_string(kit.layout().settings_snapshot_file(&board, generation))
                .expect("snapshot");
        assert!(!snapshot.contains("s3cret-value"));
        assert_eq!(kit.secrets.len(), 1);
    }

    #[tokio::test]
    async fn settings_unreadable_secret_store_is_not_none_set() {
        let kit = Kit::new().await;
        let manifest = with_settings(
            minimal_manifest_json("acme.board"),
            json!({ "version": 1, "fields": [secret_field("token", false)] }),
        );
        kit.install_manifest("board", &manifest, &[]).await;
        let board = instance("acme.board");
        let access = kit.installer.settings_access();
        let view = access.view(&board).await.expect("view");
        access
            .write_secret(
                &board,
                &view.target,
                &key("token"),
                Some(SecretValue::new("v")),
            )
            .await
            .expect("secret");
        kit.secrets
            .unreadable
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let view = access.view(&board).await;
        assert!(
            matches!(view, Err(SettingsError::Storage { .. })),
            "{view:?}"
        );
    }

    #[tokio::test]
    async fn settings_repair_write_clears_the_marker_and_activates() {
        let kit = Kit::new().await;
        let required =
            json!({ "key": "name", "type": "string", "required": true, "title": { "en": "Name" } });
        let manifest = with_settings(
            code_manifest_json("acme.board"),
            json!({ "version": 1, "fields": [required] }),
        );
        kit.install_manifest("board", &manifest, &[("dist/index.js", b"x".as_slice())])
            .await;
        assert_eq!(kit.starts("acme.board"), 0, "the settings do not fit yet");
        store::modify_record(&kit.ctx, &id("acme.board"), |record| {
            record.settings_repair = Some(SettingsRepair {
                issues: Vec::new(),
                since_ms: 1,
            });
            Ok(())
        })
        .await
        .expect("marker");
        let board = instance("acme.board");
        let access = kit.installer.settings_access();
        let view = access.view(&board).await.expect("view");
        access
            .write_values(&board, &view.target, values(json!({ "name": "x" })))
            .await
            .expect("repair");
        assert_eq!(kit.record("acme.board").settings_repair, None);
        assert_eq!(kit.starts("acme.board"), 1);
    }

    #[tokio::test]
    async fn settings_secret_write_keeps_the_activation_and_tells_the_process() {
        let kit = Kit::new().await;
        let manifest = with_settings(
            code_manifest_json("acme.board"),
            json!({ "version": 1, "fields": [secret_field("token", false), field("team", "string")] }),
        );
        kit.install_manifest("board", &manifest, &[("dist/index.js", b"x".as_slice())])
            .await;
        let board = instance("acme.board");
        let activation = transition::current_activation(&kit.ctx, &board).expect("active");
        let starts = kit.starts("acme.board");
        let revokes = kit.revokes("acme.board").len();
        kit.fake().set_runtime_state(
            board.clone(),
            codeg_extension::runtime::RuntimeState::Running { pid: None },
        );
        let runtime = kit.fake().runtime_for(&activation);
        let told = || -> Vec<Value> {
            runtime
                .notifications()
                .into_iter()
                .filter(|message| message.method == SETTINGS_CHANGED)
                .map(|message| message.params)
                .collect()
        };
        let access = kit.installer.settings_access();

        // A secret set while the process runs: the same activation, the
        // process is told, and a later start of it gets the value.
        let view = access.view(&board).await.expect("view");
        let view = access
            .write_secret(
                &board,
                &view.target,
                &key("token"),
                Some(SecretValue::new("s3cret-1")),
            )
            .await
            .expect("secret");
        assert_eq!(kit.starts("acme.board"), starts, "no new activation");
        assert_eq!(kit.revokes("acme.board").len(), revokes, "nothing drained");
        assert_eq!(
            transition::current_activation(&kit.ctx, &board),
            Some(activation.clone())
        );
        let sent = told();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["values"]["token"], json!("s3cret-1"));
        let launch = kit
            .fake()
            .launch_settings(&activation)
            .expect("the activation's launch settings");
        assert_eq!(launch.values.get("token"), Some(&json!("s3cret-1")));

        // Cleared (it is not required): told again, and gone from what a
        // later start gets.
        let view = access
            .write_secret(&board, &view.target, &key("token"), None)
            .await
            .expect("clear");
        let sent = told();
        assert_eq!(sent.len(), 2);
        assert!(sent[1]["values"].get("token").is_none());
        let launch = kit.fake().launch_settings(&activation).expect("launch");
        assert!(!launch.values.contains_key("token"));

        // Not running (reaped, say): nobody to tell, and no renewal either;
        // the next start reads the new values.
        kit.fake().set_runtime_state(
            board.clone(),
            codeg_extension::runtime::RuntimeState::NotRunning,
        );
        access
            .write_values(&board, &view.target, values(json!({ "team": "b" })))
            .await
            .expect("values");
        assert_eq!(told().len(), 2);
        let launch = kit.fake().launch_settings(&activation).expect("launch");
        assert_eq!(launch.values.get("team"), Some(&json!("b")));
        assert_eq!(kit.starts("acme.board"), starts);
        assert_eq!(kit.revokes("acme.board").len(), revokes);
        assert!(kit.calls().iter().any(|call| matches!(
            call,
            LifecycleCall::ReplaceSettings { activation: replaced, .. } if *replaced == activation
        )));
    }

    #[tokio::test]
    async fn settings_change_too_large_to_send_renews_the_activation() {
        let kit = Kit::new().await;
        let manifest = with_settings(
            code_manifest_json("acme.board"),
            json!({ "version": 1, "fields": [field("team", "string")] }),
        );
        kit.install_manifest("board", &manifest, &[("dist/index.js", b"x".as_slice())])
            .await;
        let board = instance("acme.board");
        let activation = transition::current_activation(&kit.ctx, &board).expect("active");
        let starts = kit.starts("acme.board");
        kit.fake().set_runtime_state(
            board.clone(),
            codeg_extension::runtime::RuntimeState::Running { pid: None },
        );
        // The process can never be sent this notification (as the transport
        // says of a message over its size limit): retrying would leave it on
        // the old values for good.
        kit.fake()
            .runtime_for(&activation)
            .fail_notifications(Some(ExtError::invalid_request("the message is too large")));
        let access = kit.installer.settings_access();
        let view = access.view(&board).await.expect("view");
        access
            .write_values(&board, &view.target, values(json!({ "team": "b" })))
            .await
            .expect("values");
        assert!(kit
            .revokes("acme.board")
            .iter()
            .any(|(_, reason)| *reason == RevokeReason::Reloaded));
        assert_eq!(kit.starts("acme.board"), starts + 1, "started again");
        assert_ne!(
            transition::current_activation(&kit.ctx, &board),
            Some(activation)
        );
    }

    #[tokio::test]
    async fn settings_migration_runs_when_version_grows_and_values_do_not_fit() {
        let kit = Kit::new().await;
        let (spec, dir) = installed_with(
            &kit,
            json!({ "version": 1, "fields": [field("limit", "integer")] }),
            json!({ "limit": 5 }),
        )
        .await;
        next_version(
            &dir,
            json!({ "version": 2, "migrate": true, "fields": [field("limit", "string")] }),
        );
        kit.fake()
            .set_migration_result(Ok(values(json!({ "limit": "5" }))));
        let done = kit.install(spec).await;
        assert!(!done.settings_need_repair);
        let requests = migrations(&kit);
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].from_version, 1);
        assert_eq!(requests[0].value, values(json!({ "limit": 5 })));
        assert!(requests[0].set_secret_keys.is_empty());
        let record = kit.record("acme.board");
        assert_eq!(
            record.settings.map(|binding| binding.schema_version),
            Some(2)
        );
        assert_eq!(stored(&kit), values(json!({ "limit": "5" })));
    }

    #[tokio::test]
    async fn settings_failed_migration_keeps_old_values_and_marks_repair() {
        let kit = Kit::new().await;
        let (spec, dir) = installed_with(
            &kit,
            json!({ "version": 1, "fields": [field("limit", "integer")] }),
            json!({ "limit": 5 }),
        )
        .await;
        let old = kit.record("acme.board").settings.expect("old snapshot");
        next_version(
            &dir,
            json!({ "version": 2, "migrate": true, "fields": [field("limit", "string")] }),
        );
        kit.fake()
            .set_migration_result(Err(LifecycleError::MigrationFailed {
                instance: instance("acme.board"),
                message: "boom".to_owned(),
            }));
        let done = kit.install(spec).await;
        assert!(done.settings_need_repair);
        let record = kit.record("acme.board");
        assert!(record.settings_repair.is_some());
        assert_eq!(record.settings, Some(old), "the old values stay named");
        assert_eq!(stored(&kit), values(json!({ "limit": 5 })));

        // Fixed in the form: the marker goes and the new revision runs.
        let board = instance("acme.board");
        let starts = kit.starts("acme.board");
        let access = kit.installer.settings_access();
        let view = access.view(&board).await.expect("view");
        access
            .write_values(&board, &view.target, values(json!({ "limit": "7" })))
            .await
            .expect("repair");
        let record = kit.record("acme.board");
        assert_eq!(record.settings_repair, None);
        assert_eq!(
            record.settings.map(|binding| binding.schema_version),
            Some(2)
        );
        assert_eq!(kit.starts("acme.board"), starts + 1);
    }

    #[tokio::test]
    async fn settings_invalid_migration_result_is_logged() {
        // E2E-A L3: a migration that returns values the new schema refuses
        // ends like a failed one (repair, old values kept) and says why in
        // the extension's log, naming the key, never the value.
        let kit = Kit::new().await;
        let (spec, dir) = installed_with(
            &kit,
            json!({ "version": 1, "fields": [field("limit", "integer")] }),
            json!({ "limit": 5 }),
        )
        .await;
        next_version(
            &dir,
            json!({ "version": 2, "migrate": true, "fields": [field("limit", "string")] }),
        );
        kit.fake()
            .set_migration_result(Ok(values(json!({ "limit": 6543 }))));
        let done = kit.install(spec).await;
        assert!(done.settings_need_repair);
        assert_eq!(stored(&kit), values(json!({ "limit": 5 })));
        let logged = kit.fake().host_logs();
        assert_eq!(logged.len(), 1, "{logged:?}");
        let (logged_instance, level, message) = &logged[0];
        assert_eq!(*logged_instance, instance("acme.board"));
        assert_eq!(*level, LogLevel::Warn);
        assert!(message.contains("limit"), "{message}");
        assert!(!message.contains("6543"), "{message}");
    }

    #[tokio::test]
    async fn settings_fitting_values_carry_over_without_migration() {
        let kit = Kit::new().await;
        let (spec, dir) = installed_with(
            &kit,
            json!({ "version": 1, "fields": [field("limit", "integer")] }),
            json!({ "limit": 5 }),
        )
        .await;
        next_version(
            &dir,
            json!({ "version": 2, "migrate": true, "fields": [field("limit", "integer"), field("team", "string")] }),
        );
        kit.install(spec).await;
        assert!(migrations(&kit).is_empty());
        assert_eq!(stored(&kit), values(json!({ "limit": 5 })));
        assert_eq!(
            kit.record("acme.board")
                .settings
                .map(|binding| binding.schema_version),
            Some(2)
        );
    }

    #[tokio::test]
    async fn settings_secrets_are_kept_by_key_across_updates() {
        let kit = Kit::new().await;
        let (spec, dir) = installed_with(
            &kit,
            json!({ "version": 1, "fields": [secret_field("token", false), field("team", "string")] }),
            json!({ "team": "a" }),
        )
        .await;
        let board = instance("acme.board");
        let access = kit.installer.settings_access();
        let view = access.view(&board).await.expect("view");
        access
            .write_secret(
                &board,
                &view.target,
                &key("token"),
                Some(SecretValue::new("v")),
            )
            .await
            .expect("secret");
        next_version(
            &dir,
            json!({ "version": 1, "fields": [field("team", "string")] }),
        );
        kit.install(spec).await;
        assert_eq!(kit.secrets.len(), 1, "an undeclared secret is kept");
        kit.installer
            .uninstall(&id("acme.board"))
            .await
            .expect("uninstall");
        assert!(kit.secrets.is_empty(), "and deleted at uninstall");
    }

    #[tokio::test]
    async fn settings_launch_settings_exclude_secrets_in_migrate_mode() {
        let kit = Kit::new().await;
        let mut team = field("team", "string");
        team["default"] = json!("a");
        installed_with(
            &kit,
            json!({ "version": 1, "fields": [secret_field("token", false), team] }),
            json!({}),
        )
        .await;
        let board = instance("acme.board");
        let access = kit.installer.settings_access();
        let view = access.view(&board).await.expect("view");
        access
            .write_secret(
                &board,
                &view.target,
                &key("token"),
                Some(SecretValue::new("s3cret")),
            )
            .await
            .expect("secret");
        let record = kit.record("acme.board");
        let manifest = store::read_manifest(&kit.revision_dir("acme.board")).expect("manifest");
        let schema = manifest.settings_schema();
        let migrate = launch_settings(&kit.ctx, &board, schema, record.settings, RunMode::Migrate)
            .await
            .expect("migrate mode");
        assert_eq!(migrate.values, values(json!({ "team": "a" })));
        assert!(migrate.set_secret_keys.contains("token"));
        let normal = launch_settings(&kit.ctx, &board, schema, record.settings, RunMode::Normal)
            .await
            .expect("normal mode");
        assert_eq!(
            normal.values,
            values(json!({ "team": "a", "token": "s3cret" }))
        );
    }
}
