//! A double of [`SettingsAccess`] for streams that read or write settings
//! without the installer: the gateway's `settings/get` (M3), the settings
//! form (U4), the MCP launcher's `${setting:…}` (P1).
//!
//! [`FakeSettingsAccess`] keeps instances in memory and behaves like the real
//! thing: generation checks ([`SettingsError::Stale`]), the cleanup barrier
//! ([`SettingsError::PendingCleanup`]), schema checks on writes
//! ([`crate::settings::validate_form_values`]), defaults and secrets on
//! resolve. It records every call and can be told to fail the next one.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use serde_json::{Map, Value};

use crate::ids::InstanceId;
use crate::manifest::SettingsSchema;
use crate::settings::{
    validate_form_values, validate_values, with_defaults, SecretInclusion, SecretValue, SettingKey,
    SettingsAccess, SettingsError, SettingsIssue, SettingsProblem, SettingsTarget, SettingsView,
};

/// One instance as the fake keeps it.
#[derive(Debug, Clone)]
pub struct FakeSettingsInstance {
    /// The current record or link generation.
    pub target: SettingsTarget,
    /// The current schema.
    pub schema: Option<SettingsSchema>,
    /// Stored non-secret values.
    pub values: Map<String, Value>,
    /// Secret values by key.
    pub secrets: BTreeMap<String, SecretValue>,
    /// Waiting for its uninstall cleanup.
    pub pending_cleanup: bool,
}

/// A call the fake received.
#[derive(Debug, Clone, PartialEq)]
pub enum SettingsCall {
    /// [`SettingsAccess::view`].
    View(InstanceId),
    /// [`SettingsAccess::write_values`].
    WriteValues {
        /// Whose.
        instance: InstanceId,
        /// The generation the writer expected.
        expected: SettingsTarget,
        /// The values written.
        values: Map<String, Value>,
    },
    /// [`SettingsAccess::write_secret`] (the value is not recorded).
    WriteSecret {
        /// Whose.
        instance: InstanceId,
        /// The generation the writer expected.
        expected: SettingsTarget,
        /// Which key.
        key: SettingKey,
        /// Whether it was a clear (`None`).
        cleared: bool,
    },
    /// [`SettingsAccess::resolve`].
    Resolve {
        /// Whose.
        instance: InstanceId,
        /// With or without secrets.
        secrets: SecretInclusion,
    },
}

#[derive(Default)]
struct State {
    instances: BTreeMap<InstanceId, FakeSettingsInstance>,
    calls: Vec<SettingsCall>,
    fail_next: Option<SettingsError>,
}

/// An in-memory [`SettingsAccess`].
#[derive(Default)]
pub struct FakeSettingsAccess {
    state: Mutex<State>,
}

impl FakeSettingsAccess {
    /// No instances.
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Adds (or replaces) an instance with no stored values or secrets.
    pub fn add_instance(
        &self,
        instance: InstanceId,
        target: SettingsTarget,
        schema: Option<SettingsSchema>,
    ) {
        self.state().instances.insert(
            instance,
            FakeSettingsInstance {
                target,
                schema,
                values: Map::new(),
                secrets: BTreeMap::new(),
                pending_cleanup: false,
            },
        );
    }

    /// Sets the stored values directly (no checks).
    pub fn set_values(&self, instance: &InstanceId, values: Map<String, Value>) {
        if let Some(entry) = self.state().instances.get_mut(instance) {
            entry.values = values;
        }
    }

    /// Sets a secret directly (no checks).
    pub fn set_secret(&self, instance: &InstanceId, key: &str, value: &str) {
        if let Some(entry) = self.state().instances.get_mut(instance) {
            entry
                .secrets
                .insert(key.to_owned(), SecretValue::new(value));
        }
    }

    /// Moves the instance to another generation, as a concurrent update or
    /// relink would: writes expecting the old one become stale.
    pub fn move_target(&self, instance: &InstanceId, target: SettingsTarget) {
        if let Some(entry) = self.state().instances.get_mut(instance) {
            entry.target = target;
        }
    }

    /// Replaces the schema, as an update to a new revision would.
    pub fn set_schema(&self, instance: &InstanceId, schema: Option<SettingsSchema>) {
        if let Some(entry) = self.state().instances.get_mut(instance) {
            entry.schema = schema;
        }
    }

    /// Sets or clears the cleanup barrier.
    pub fn set_pending_cleanup(&self, instance: &InstanceId, pending: bool) {
        if let Some(entry) = self.state().instances.get_mut(instance) {
            entry.pending_cleanup = pending;
        }
    }

    /// Makes the next call fail with `error`.
    pub fn fail_next(&self, error: SettingsError) {
        self.state().fail_next = Some(error);
    }

    /// The stored values of `instance`.
    pub fn values(&self, instance: &InstanceId) -> Option<Map<String, Value>> {
        self.state()
            .instances
            .get(instance)
            .map(|entry| entry.values.clone())
    }

    /// A stored secret of `instance`.
    pub fn secret(&self, instance: &InstanceId, key: &str) -> Option<String> {
        self.state()
            .instances
            .get(instance)
            .and_then(|entry| entry.secrets.get(key))
            .map(|value| value.expose().to_owned())
    }

    /// Every call so far.
    pub fn calls(&self) -> Vec<SettingsCall> {
        self.state().calls.clone()
    }
}

fn empty_schema() -> SettingsSchema {
    SettingsSchema {
        version: 1,
        migrate: false,
        fields: Vec::new(),
    }
}

fn view_of(instance: &InstanceId, entry: &FakeSettingsInstance) -> SettingsView {
    let set_secret_keys: BTreeSet<String> = entry.secrets.keys().cloned().collect();
    let issues: Vec<SettingsIssue> = match &entry.schema {
        Some(schema) => validate_values(schema, &entry.values, &set_secret_keys)
            .err()
            .unwrap_or_default(),
        None => Vec::new(),
    };
    SettingsView {
        instance: instance.clone(),
        target: entry.target,
        schema: entry.schema.clone(),
        values: entry.values.clone(),
        set_secret_keys,
        issues,
        revision: None,
    }
}

impl State {
    fn writable(
        &mut self,
        instance: &InstanceId,
        expected: &SettingsTarget,
    ) -> Result<&mut FakeSettingsInstance, SettingsError> {
        let entry = self
            .instances
            .get_mut(instance)
            .ok_or_else(|| SettingsError::NotFound {
                instance: instance.clone(),
            })?;
        if entry.pending_cleanup {
            return Err(SettingsError::PendingCleanup {
                instance: instance.clone(),
            });
        }
        if entry.target != *expected {
            return Err(SettingsError::Stale {
                expected: *expected,
                current: entry.target,
            });
        }
        Ok(entry)
    }
}

#[async_trait]
impl SettingsAccess for FakeSettingsAccess {
    async fn view(&self, instance: &InstanceId) -> Result<SettingsView, SettingsError> {
        let mut state = self.state();
        state.calls.push(SettingsCall::View(instance.clone()));
        if let Some(error) = state.fail_next.take() {
            return Err(error);
        }
        let entry = state
            .instances
            .get(instance)
            .ok_or_else(|| SettingsError::NotFound {
                instance: instance.clone(),
            })?;
        Ok(view_of(instance, entry))
    }

    async fn write_values(
        &self,
        instance: &InstanceId,
        expected: &SettingsTarget,
        values: Map<String, Value>,
    ) -> Result<SettingsView, SettingsError> {
        let mut state = self.state();
        state.calls.push(SettingsCall::WriteValues {
            instance: instance.clone(),
            expected: *expected,
            values: values.clone(),
        });
        if let Some(error) = state.fail_next.take() {
            return Err(error);
        }
        let entry = state.writable(instance, expected)?;
        let schema = entry.schema.clone().unwrap_or_else(empty_schema);
        let set_secret_keys: BTreeSet<String> = entry.secrets.keys().cloned().collect();
        validate_form_values(&schema, &values, &set_secret_keys)
            .map_err(|issues| SettingsError::Invalid { issues })?;
        entry.values = values;
        Ok(view_of(instance, entry))
    }

    async fn write_secret(
        &self,
        instance: &InstanceId,
        expected: &SettingsTarget,
        key: &SettingKey,
        value: Option<SecretValue>,
    ) -> Result<SettingsView, SettingsError> {
        let mut state = self.state();
        state.calls.push(SettingsCall::WriteSecret {
            instance: instance.clone(),
            expected: *expected,
            key: key.clone(),
            cleared: value.is_none(),
        });
        if let Some(error) = state.fail_next.take() {
            return Err(error);
        }
        let entry = state.writable(instance, expected)?;
        let is_secret = entry
            .schema
            .as_ref()
            .and_then(|schema| schema.field(key.as_str()))
            .is_some_and(|field| field.secret);
        if !is_secret {
            return Err(SettingsError::NotASecret {
                key: key.as_str().to_owned(),
            });
        }
        match value {
            Some(value) => {
                entry.secrets.insert(key.as_str().to_owned(), value);
            }
            None => {
                entry.secrets.remove(key.as_str());
            }
        }
        Ok(view_of(instance, entry))
    }

    async fn resolve(
        &self,
        instance: &InstanceId,
        secrets: SecretInclusion,
    ) -> Result<Map<String, Value>, SettingsError> {
        let mut state = self.state();
        state.calls.push(SettingsCall::Resolve {
            instance: instance.clone(),
            secrets,
        });
        if let Some(error) = state.fail_next.take() {
            return Err(error);
        }
        let entry = state
            .instances
            .get(instance)
            .ok_or_else(|| SettingsError::NotFound {
                instance: instance.clone(),
            })?;
        let mut resolved = match &entry.schema {
            Some(schema) => with_defaults(schema, &entry.values),
            None => entry.values.clone(),
        };
        if secrets == SecretInclusion::Include {
            for (key, value) in &entry.secrets {
                resolved.insert(key.clone(), Value::String(value.expose().to_owned()));
            }
        }
        Ok(resolved)
    }
}

/// Whether `issues` contains `problem` for `key`.
pub fn has_issue(issues: &[SettingsIssue], key: &str, problem: &SettingsProblem) -> bool {
    issues
        .iter()
        .any(|issue| issue.key.as_deref() == Some(key) && &issue.problem == problem)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::RecordGeneration;
    use serde_json::json;

    fn instance() -> InstanceId {
        "acme.board".parse().expect("instance")
    }

    fn target(generation: u64) -> SettingsTarget {
        SettingsTarget::Installed {
            record: RecordGeneration::new(generation),
        }
    }

    fn schema() -> SettingsSchema {
        serde_json::from_value(json!({
            "version": 1,
            "fields": [
                { "key": "token", "type": "string", "secret": true, "required": true, "title": { "en": "Token" } },
                { "key": "team", "type": "string", "default": "a", "title": { "en": "Team" } }
            ]
        }))
        .expect("schema")
    }

    #[tokio::test]
    async fn fake_settings_write_read_and_generation_checks() {
        let fake = FakeSettingsAccess::new();
        fake.add_instance(instance(), target(1), Some(schema()));
        let view = fake.view(&instance()).await.expect("view");
        assert!(view.needs_repair(), "the required secret is missing");

        let values: Map<String, Value> =
            json!({ "team": "b" }).as_object().cloned().expect("object");
        let written = fake
            .write_values(&instance(), &target(1), values)
            .await
            .expect("write");
        assert_eq!(written.values.get("team"), Some(&json!("b")));

        let key = SettingKey::new("token").expect("key");
        fake.write_secret(
            &instance(),
            &target(1),
            &key,
            Some(SecretValue::new("s3cret")),
        )
        .await
        .expect("secret");
        assert_eq!(fake.secret(&instance(), "token").as_deref(), Some("s3cret"));
        assert!(!fake.view(&instance()).await.expect("view").needs_repair());

        let with_secret = fake
            .resolve(&instance(), SecretInclusion::Include)
            .await
            .expect("resolve");
        assert_eq!(with_secret.get("token"), Some(&json!("s3cret")));
        let without = fake
            .resolve(&instance(), SecretInclusion::Exclude)
            .await
            .expect("resolve");
        assert_eq!(without.get("token"), None);
        assert_eq!(without.get("team"), Some(&json!("b")));

        fake.move_target(&instance(), target(2));
        let stale = fake
            .write_values(&instance(), &target(1), Map::new())
            .await
            .expect_err("stale");
        assert!(matches!(stale, SettingsError::Stale { .. }));

        let not_secret = SettingKey::new("team").expect("key");
        assert!(matches!(
            fake.write_secret(&instance(), &target(2), &not_secret, None)
                .await
                .expect_err("not a secret"),
            SettingsError::NotASecret { .. }
        ));

        fake.set_pending_cleanup(&instance(), true);
        assert!(matches!(
            fake.write_values(&instance(), &target(2), Map::new())
                .await
                .expect_err("cleanup"),
            SettingsError::PendingCleanup { .. }
        ));
        assert!(fake.calls().len() >= 8);
    }

    #[tokio::test]
    async fn fake_settings_rejects_invalid_values_and_can_fail_on_demand() {
        let fake = FakeSettingsAccess::new();
        fake.add_instance(instance(), target(1), Some(schema()));
        let bad: Map<String, Value> = json!({ "team": 3, "other": true })
            .as_object()
            .cloned()
            .expect("object");
        let error = fake
            .write_values(&instance(), &target(1), bad)
            .await
            .expect_err("invalid");
        let SettingsError::Invalid { issues } = error else {
            panic!("expected invalid");
        };
        assert!(has_issue(&issues, "other", &SettingsProblem::UnknownKey));
        fake.fail_next(SettingsError::Storage {
            message: "disk full".to_owned(),
        });
        assert!(matches!(
            fake.view(&instance()).await.expect_err("injected"),
            SettingsError::Storage { .. }
        ));
        assert!(fake.view(&instance()).await.is_ok());
    }
}
