use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::common::{deserialize_schema, invalid};
use super::schema::Schema;
use crate::app_error::AppCommandError;

pub(super) const MAX_SETTINGS_BYTES: usize = 16 * 1024;
pub(super) const MIGRATION_METHOD: &str = "settings.migrate";

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Definition {
    #[serde(default = "initial_version")]
    pub version: u32,
    #[serde(deserialize_with = "deserialize_schema")]
    pub schema: Value,
    pub defaults: Value,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub migrate: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    migrations: Vec<Migration>,
}

fn initial_version() -> u32 {
    1
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Migration {
    from_version: u32,
    pub to_version: u32,
    #[serde(default = "migration_method")]
    pub method: String,
}

fn migration_method() -> String {
    MIGRATION_METHOD.into()
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct PluginSettings {
    pub value: Value,
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub(super) struct StoredSettings {
    pub version: u32,
    #[serde(flatten)]
    pub snapshot: PluginSettings,
}

impl StoredSettings {
    pub fn defaults(definition: &Definition) -> Self {
        Self {
            version: definition.version,
            snapshot: PluginSettings {
                value: definition.defaults.clone(),
                revision: 0,
            },
        }
    }

    pub fn next(&self, version: u32, value: Value) -> Result<Self, AppCommandError> {
        let revision = self
            .snapshot
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("Plugin settings revision is exhausted"))?;
        Ok(Self {
            version,
            snapshot: PluginSettings { value, revision },
        })
    }
}

impl Definition {
    pub fn has_migrations(&self) -> bool {
        self.migrate || !self.migrations.is_empty()
    }

    pub fn is_migration_method(&self, method: &str) -> bool {
        method == MIGRATION_METHOD
            || self
                .migrations
                .iter()
                .any(|migration| migration.method == method)
    }

    pub fn validate(&self) -> Result<(), AppCommandError> {
        if self.version == 0 || self.schema.get("type").and_then(Value::as_str) != Some("object") {
            return Err(invalid(
                "Plugin settings need a positive version and an object schema",
            ));
        }
        let mut versions = std::collections::BTreeSet::new();
        if self.migrations.len() > super::common::MAX_CONTRIBUTIONS
            || self.migrations.iter().any(|migration| {
                migration.from_version == 0
                    || migration.from_version >= migration.to_version
                    || migration.to_version > self.version
                    || !super::common::valid_id(&migration.method)
                    || !versions.insert(migration.from_version)
            })
        {
            return Err(invalid("Invalid plugin settings migrations"));
        }
        self.check_value(&self.defaults)
    }

    pub fn migration(&self, from: u32) -> Result<Migration, AppCommandError> {
        if let Some(migration) = self
            .migrations
            .iter()
            .find(|migration| migration.from_version == from)
        {
            return Ok(migration.clone());
        }
        if self.migrate {
            return Ok(Migration {
                from_version: from,
                to_version: self.version,
                method: migration_method(),
            });
        }
        Err(invalid(
            "No plugin settings migration for the installed version",
        ))
    }

    pub fn check_value(&self, value: &Value) -> Result<(), AppCommandError> {
        check_size(value)?;
        let schema = Schema::compile(&self.schema)
            .map_err(|_| invalid("Invalid plugin settings JSON Schema"))?;
        if !schema.matches(value) {
            return Err(invalid("Plugin settings do not match their JSON Schema"));
        }
        Ok(())
    }
}

pub(super) fn check_size(value: &Value) -> Result<(), AppCommandError> {
    if !value.is_object()
        || serde_json::to_vec(value).map_or(true, |bytes| bytes.len() > MAX_SETTINGS_BYTES)
    {
        return Err(invalid(
            "Plugin settings must be a JSON object up to 16 KiB",
        ));
    }
    Ok(())
}
