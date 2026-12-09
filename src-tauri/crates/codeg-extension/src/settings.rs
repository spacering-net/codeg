//! Extension settings (plan §3.2 "设置的版本", §8.2 "扩展设置", "设置密钥").
//!
//! - [`SettingKey`]: the key rule shared by setting fields and the
//!   extension's `secrets/*` keys: 1 to 128 of `A-Z a-z 0-9 _ . -`, so the
//!   keyring account `<instance>:<key>` is unambiguous and has no NUL.
//! - Values against a [`SettingsSchema`]: [`check_setting_value`],
//!   [`validate_values`] (a form write), [`carry_over`] (keeping settings
//!   across an update or a source switch), [`validate_migration_result`]
//!   (what `settings/migrate` returned), [`with_defaults`].
//! - On disk: the non-secret values are a [`SettingsSnapshot`] file per
//!   settings generation; secret values live in the keyring (desktop) or an
//!   owner-only [`SecretsFile`] (server); every secret key ever written is in
//!   the [`SecretKeyIndex`] next to `extensions.lock`, with the uninstall
//!   cleanup log. File locations come from [`crate::layout`].
//! - `${setting:<key>}` in an MCP server's environment:
//!   [`setting_references`], [`expand_setting_references`].
//! - [`SettingsAccess`]: generation-checked reads and writes, implemented by
//!   the installer (stream I0), used by the gateway's `settings/get` (M3) and
//!   the settings form (U4).
//!
//! Secrets never enter a snapshot, a migration, a log line or an error.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

use crate::error::ExtError;
use crate::ids::{InstanceId, LinkGeneration, RecordGeneration};
use crate::manifest::validate::{json_values_equal, value_has_type};
use crate::manifest::{SettingField, SettingType, SettingsSchema};

// ---------------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------------

/// Longest setting or secret key, in bytes.
pub const MAX_SETTING_KEY_LEN: usize = 128;

/// Whether `key` is 1 to 128 of `A-Z a-z 0-9 _ . -`.
pub fn is_valid_setting_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_SETTING_KEY_LEN
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// Setting keys a manifest may not declare (CCR U4 follow-up): the settings
/// travel to Codeg's interface as JSON objects keyed by setting key, and these
/// names do not survive that trip. `__proto__` becomes the object's prototype
/// where a JavaScript object literal or a plain object reads it (Tauri's
/// postMessage fallback evaluates small answers as literals);
/// `constructor` and `prototype` are refused for the same reason everywhere a
/// key is a path into a JavaScript object (as in panel state pointers);
/// `__TAURI_TO_IPC_KEY__` makes Tauri's IPC serializer call the value as a
/// function. Compared exactly (JavaScript keys are case-sensitive).
pub const RESERVED_SETTING_KEYS: [&str; 4] = [
    "__proto__",
    "constructor",
    "prototype",
    "__TAURI_TO_IPC_KEY__",
];

/// Whether a manifest may not declare `key` as a setting field
/// ([`RESERVED_SETTING_KEYS`]).
pub fn is_reserved_setting_key(key: &str) -> bool {
    RESERVED_SETTING_KEYS.contains(&key)
}

/// A value that is not a valid setting or secret key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid key {value:?}: 1 to 128 letters, digits, `_`, `.` or `-`")]
pub struct InvalidSettingKey {
    /// The rejected text, cut to 128 characters.
    pub value: String,
}

/// A setting field's key, or a key of the extension's `secrets/*` store:
/// 1 to 128 of `A-Z a-z 0-9 _ . -`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SettingKey(String);

impl SettingKey {
    /// Validates `key`.
    pub fn new(key: impl AsRef<str>) -> Result<Self, InvalidSettingKey> {
        key.as_ref().parse()
    }

    /// The key.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SettingKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for SettingKey {
    type Err = InvalidSettingKey;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if is_valid_setting_key(s) {
            Ok(Self(s.to_owned()))
        } else {
            Err(InvalidSettingKey {
                value: s.chars().take(128).collect(),
            })
        }
    }
}

impl AsRef<str> for SettingKey {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::borrow::Borrow<str> for SettingKey {
    fn borrow(&self) -> &str {
        &self.0
    }
}

crate::manifest::string_wire!(
    SettingKey,
    ::schemars::json_schema!({
        "type": "string",
        "pattern": "^[A-Za-z0-9_.-]{1,128}$",
        "description": "A setting or secret key: 1 to 128 letters, digits, `_`, `.` or `-`."
    })
);

// ---------------------------------------------------------------------------
// Secrets: names and values
// ---------------------------------------------------------------------------

/// The keyring service of settings secrets (`secret: true` fields).
pub const SETTINGS_SECRETS_KEYRING_SERVICE: &str = "codeg-ext-settings";

/// The keyring service of the extension's own `secrets/*` store.
pub const SECRETS_KEYRING_SERVICE: &str = "codeg-ext";

/// Server mode: the settings secrets file, in the instance's data directory.
pub const SETTINGS_SECRETS_FILE_NAME: &str = "settings-secrets.json";

/// Server mode: the `secrets/*` file, in the instance's data directory.
pub const SECRETS_FILE_NAME: &str = "secrets.json";

/// Which of an instance's two secret stores.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub enum SecretStore {
    /// Values of `secret: true` setting fields (written by the settings form).
    Settings,
    /// The extension's own `secrets/get|set|delete` store.
    Secrets,
}

impl SecretStore {
    /// The keyring service on the desktop.
    pub const fn keyring_service(self) -> &'static str {
        match self {
            SecretStore::Settings => SETTINGS_SECRETS_KEYRING_SERVICE,
            SecretStore::Secrets => SECRETS_KEYRING_SERVICE,
        }
    }

    /// The file name in the instance's data directory in server mode.
    pub const fn file_name(self) -> &'static str {
        match self {
            SecretStore::Settings => SETTINGS_SECRETS_FILE_NAME,
            SecretStore::Secrets => SECRETS_FILE_NAME,
        }
    }
}

/// The keyring account of `key` for `instance`: `<instance>:<key>`
/// (`acme.board:token`, `dev:acme.board:token`). The key rule keeps it
/// unambiguous: neither part of the key nor an extension id has a `:`.
pub fn secret_account(instance: &InstanceId, key: &SettingKey) -> String {
    format!("{instance}:{key}")
}

/// A secret value: never printed (`Debug` shows `<redacted>`, there is no
/// `Display`). Serializes as the plain string, for the one place that stores
/// it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct SecretValue(String);

impl SecretValue {
    /// Wraps a secret.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The secret, for the one call that needs it.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// The secret, consuming the wrapper.
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// The current format of the files in this module.
pub const SETTINGS_FILES_FORMAT: u32 = 1;

/// Server mode: one instance's secret values for one [`SecretStore`]
/// (`data/<ext_id>/settings-secrets.json` or `secrets.json`). Created
/// owner-only through [`crate::platform`]; read-modify-write under the
/// instance's own mutex.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretsFile {
    /// [`SETTINGS_FILES_FORMAT`].
    #[serde(default)]
    pub format: u32,
    /// Key to value.
    #[serde(default)]
    pub values: BTreeMap<String, SecretValue>,
}

impl fmt::Debug for SecretsFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretsFile")
            .field("format", &self.format)
            .field("keys", &self.values.keys().collect::<Vec<_>>())
            .finish()
    }
}

// ---------------------------------------------------------------------------
// Secret key index and cleanup log
// ---------------------------------------------------------------------------

/// What the index knows about one instance's secret keys.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SecretKeyIndexEntry {
    /// Keys ever written to the settings secrets store.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub settings: BTreeSet<String>,
    /// Keys ever written to the `secrets/*` store.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub secrets: BTreeSet<String>,
    /// The cleanup log: the instance was uninstalled and its keys are being
    /// deleted. A barrier: while set, the id cannot be installed, activated or
    /// linked, and no secret of it can be written.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending_cleanup: bool,
}

impl SecretKeyIndexEntry {
    /// The keys of one store.
    pub fn keys(&self, store: SecretStore) -> &BTreeSet<String> {
        match store {
            SecretStore::Settings => &self.settings,
            SecretStore::Secrets => &self.secrets,
        }
    }

    fn keys_mut(&mut self, store: SecretStore) -> &mut BTreeSet<String> {
        match store {
            SecretStore::Settings => &mut self.settings,
            SecretStore::Secrets => &mut self.secrets,
        }
    }
}

/// `extension-secret-keys.json`: every secret key written, per instance, and
/// the uninstall cleanup log (plan §8.2).
///
/// The keyring cannot list entries, so a key goes into the index **before**
/// its secret is written, and leaves it only after the secret is confirmed
/// deleted. The file sits outside the extensions root (see
/// [`crate::layout::ExtensionsLayout::secret_key_index_file`]), so restoring a
/// backup never replaces it. Every read-modify-write happens under the
/// cross-process `extensions.lock`, and is written atomically and durably
/// before the secret operation it announces.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SecretKeyIndex {
    /// [`SETTINGS_FILES_FORMAT`]. A newer format must not be rewritten.
    #[serde(default)]
    pub format: u32,
    /// Instance to its keys.
    #[serde(default)]
    pub instances: BTreeMap<InstanceId, SecretKeyIndexEntry>,
    /// Fields a newer Codeg wrote, kept as they are.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl SecretKeyIndex {
    /// An empty index in the current format.
    pub fn empty() -> Self {
        Self {
            format: SETTINGS_FILES_FORMAT,
            instances: BTreeMap::new(),
            extra: Map::new(),
        }
    }

    /// Notes that `key` of `instance` is about to be written. Returns whether
    /// it was new (then the index must be saved before the secret is
    /// written).
    pub fn record(&mut self, instance: &InstanceId, store: SecretStore, key: &SettingKey) -> bool {
        self.instances
            .entry(instance.clone())
            .or_default()
            .keys_mut(store)
            .insert(key.as_str().to_owned())
    }

    /// Whether `instance` is waiting for its cleanup.
    pub fn is_pending_cleanup(&self, instance: &InstanceId) -> bool {
        self.instances
            .get(instance)
            .is_some_and(|entry| entry.pending_cleanup)
    }

    /// Marks `instance` for cleanup (the uninstall's cleanup log entry).
    pub fn mark_pending_cleanup(&mut self, instance: &InstanceId) {
        self.instances
            .entry(instance.clone())
            .or_default()
            .pending_cleanup = true;
    }

    /// Drops one key after its secret is confirmed gone.
    pub fn forget_key(&mut self, instance: &InstanceId, store: SecretStore, key: &str) {
        if let Some(entry) = self.instances.get_mut(instance) {
            entry.keys_mut(store).remove(key);
        }
    }

    /// Drops the instance's entry once every key is confirmed gone; returns
    /// whether keys were still listed (then nothing is dropped).
    pub fn finish_cleanup(&mut self, instance: &InstanceId) -> bool {
        let still_listed = self
            .instances
            .get(instance)
            .is_some_and(|entry| !entry.settings.is_empty() || !entry.secrets.is_empty());
        if !still_listed {
            self.instances.remove(instance);
        }
        still_listed
    }

    /// The instances waiting for their cleanup, to replay at startup.
    pub fn pending_cleanups(&self) -> Vec<InstanceId> {
        self.instances
            .iter()
            .filter(|(_, entry)| entry.pending_cleanup)
            .map(|(instance, _)| instance.clone())
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Snapshots
// ---------------------------------------------------------------------------

/// Which settings snapshot an install record uses. Every write of the
/// non-secret values makes a new snapshot file with the next generation; the
/// record names the one in force, so a revision and its settings switch in one
/// atomic record write (plan §10.3 step 7).
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(transparent)]
pub struct SettingsGeneration(pub u64);

impl SettingsGeneration {
    /// The number.
    pub const fn get(self) -> u64 {
        self.0
    }

    /// The generation after this one.
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

impl fmt::Display for SettingsGeneration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// One snapshot of an instance's non-secret setting values
/// (`settings/<ext_id>/<generation>.json`, see [`crate::layout`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SettingsSnapshot {
    /// [`SETTINGS_FILES_FORMAT`].
    pub format: u32,
    /// The `settings.version` of the schema the values were checked
    /// against.
    pub schema_version: u32,
    /// Key to value; never a secret field, never a default that was not
    /// written.
    #[serde(default)]
    pub values: Map<String, Value>,
}

impl SettingsSnapshot {
    /// A snapshot in the current format.
    pub fn new(schema_version: u32, values: Map<String, Value>) -> Self {
        Self {
            format: SETTINGS_FILES_FORMAT,
            schema_version,
            values,
        }
    }
}

// ---------------------------------------------------------------------------
// Values against a schema
// ---------------------------------------------------------------------------

/// What is wrong with a setting value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SettingsProblem {
    /// The settings are not a JSON object.
    #[error("settings must be an object")]
    NotAnObject,
    /// No field has this key.
    #[error("no setting has this key")]
    UnknownKey,
    /// A secret field among the plain values (secrets are written one at a
    /// time, and never come back from a migration).
    #[error("a secret field cannot be set here")]
    SecretInValues,
    /// The value has another type than the field.
    #[error("expected a {}", .expected.as_str())]
    WrongType {
        /// The field's type.
        expected: SettingType,
    },
    /// The value is not one of the field's `enum`.
    #[error("not one of the allowed values")]
    NotAllowed,
    /// The number is below `min`.
    #[error("below the minimum {min}")]
    BelowMin {
        /// The minimum.
        min: Number,
    },
    /// The number is above `max`.
    #[error("above the maximum {max}")]
    AboveMax {
        /// The maximum.
        max: Number,
    },
    /// A required field has no value.
    #[error("required")]
    Required,
    /// A required secret field is not set.
    #[error("required secret is not set")]
    SecretRequired,
}

/// A setting value problem and the key it concerns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SettingsIssue {
    /// The key, or `None` for the settings as a whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// What is wrong.
    pub problem: SettingsProblem,
}

impl SettingsIssue {
    /// An issue with `key`.
    pub fn at(key: impl Into<String>, problem: SettingsProblem) -> Self {
        Self {
            key: Some(key.into()),
            problem,
        }
    }
}

impl fmt::Display for SettingsIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.key {
            Some(key) => write!(f, "{key}: {}", self.problem),
            None => write!(f, "{}", self.problem),
        }
    }
}

/// Checks one value against its field: type, `enum`, `min`/`max`. Does not
/// look at `secret` or `required`.
pub fn check_setting_value(field: &SettingField, value: &Value) -> Result<(), SettingsProblem> {
    if !value_has_type(field.value_type, value) {
        return Err(SettingsProblem::WrongType {
            expected: field.value_type,
        });
    }
    if let Some(allowed) = &field.allowed {
        if !allowed
            .iter()
            .any(|candidate| json_values_equal(candidate, value))
        {
            return Err(SettingsProblem::NotAllowed);
        }
    }
    if let Some(number) = value.as_f64() {
        if let Some(min) = &field.min {
            if min.as_f64().is_some_and(|min| number < min) {
                return Err(SettingsProblem::BelowMin { min: min.clone() });
            }
        }
        if let Some(max) = &field.max {
            if max.as_f64().is_some_and(|max| number > max) {
                return Err(SettingsProblem::AboveMax { max: max.clone() });
            }
        }
    }
    Ok(())
}

fn is_blank(value: &Value) -> bool {
    matches!(value, Value::String(text) if text.is_empty())
}

/// Checks stored non-secret `values` against `schema`, strictly: unknown keys
/// and secret keys are errors, every value must fit its field, every required
/// field must have a value (a default counts; an empty string does not) and
/// every required secret must be in `set_secret_keys`. Used for a form write
/// and for the eligibility check before activation.
pub fn validate_values(
    schema: &SettingsSchema,
    values: &Map<String, Value>,
    set_secret_keys: &BTreeSet<String>,
) -> Result<(), Vec<SettingsIssue>> {
    let mut issues = Vec::new();
    for (key, value) in values {
        match schema.field(key) {
            None => issues.push(SettingsIssue::at(key, SettingsProblem::UnknownKey)),
            Some(field) if field.secret => {
                issues.push(SettingsIssue::at(key, SettingsProblem::SecretInValues))
            }
            Some(field) => {
                if let Err(problem) = check_setting_value(field, value) {
                    issues.push(SettingsIssue::at(key, problem));
                }
            }
        }
    }
    issues.extend(required_issues(schema, values, set_secret_keys));
    if issues.is_empty() {
        Ok(())
    } else {
        Err(issues)
    }
}

/// [`validate_values`] for a settings form write: the same checks except
/// that a required secret may still be unset (secrets are written one at a
/// time, separately; the eligibility check before activation still wants
/// them).
pub fn validate_form_values(
    schema: &SettingsSchema,
    values: &Map<String, Value>,
    set_secret_keys: &BTreeSet<String>,
) -> Result<(), Vec<SettingsIssue>> {
    match validate_values(schema, values, set_secret_keys) {
        Ok(()) => Ok(()),
        Err(issues) => {
            let remaining: Vec<SettingsIssue> = issues
                .into_iter()
                .filter(|issue| issue.problem != SettingsProblem::SecretRequired)
                .collect();
            if remaining.is_empty() {
                Ok(())
            } else {
                Err(remaining)
            }
        }
    }
}

fn required_issues(
    schema: &SettingsSchema,
    values: &Map<String, Value>,
    set_secret_keys: &BTreeSet<String>,
) -> Vec<SettingsIssue> {
    let mut issues = Vec::new();
    for field in schema.fields.iter().filter(|field| field.required) {
        let key = field.key.as_str();
        if field.secret {
            if !set_secret_keys.contains(key) {
                issues.push(SettingsIssue::at(key, SettingsProblem::SecretRequired));
            }
        } else {
            let has_value = match values.get(key) {
                Some(value) => !is_blank(value),
                None => field.default.as_ref().is_some_and(|value| !is_blank(value)),
            };
            if !has_value {
                issues.push(SettingsIssue::at(key, SettingsProblem::Required));
            }
        }
    }
    issues
}

/// The values kept across an update or a source switch (plan §3.2): keys the
/// new `schema` no longer declares, and secret fields, are dropped; what is
/// left must pass [`validate_values`]. `Err` means the stored settings do not
/// fit the new revision (migrate, or mark "settings need repair"); the old
/// values stay untouched either way.
pub fn carry_over(
    schema: &SettingsSchema,
    values: &Map<String, Value>,
    set_secret_keys: &BTreeSet<String>,
) -> Result<Map<String, Value>, Vec<SettingsIssue>> {
    let kept: Map<String, Value> = values
        .iter()
        .filter(|(key, _)| schema.field(key).is_some_and(|field| !field.secret))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    validate_values(schema, &kept, set_secret_keys).map(|()| kept)
}

/// Checks what `settings/migrate` returned: an object, without any secret
/// field (one makes the whole result void), passing [`validate_values`].
pub fn validate_migration_result(
    schema: &SettingsSchema,
    result: &Value,
    set_secret_keys: &BTreeSet<String>,
) -> Result<Map<String, Value>, Vec<SettingsIssue>> {
    let Some(object) = result.as_object() else {
        return Err(vec![SettingsIssue {
            key: None,
            problem: SettingsProblem::NotAnObject,
        }]);
    };
    let secrets: Vec<SettingsIssue> = object
        .keys()
        .filter(|key| schema.field(key).is_some_and(|field| field.secret))
        .map(|key| SettingsIssue::at(key.as_str(), SettingsProblem::SecretInValues))
        .collect();
    if !secrets.is_empty() {
        return Err(secrets);
    }
    validate_values(schema, object, set_secret_keys).map(|()| object.clone())
}

/// The declared defaults of the non-secret fields.
pub fn default_values(schema: &SettingsSchema) -> Map<String, Value> {
    schema
        .fields
        .iter()
        .filter(|field| !field.secret)
        .filter_map(|field| {
            field
                .default
                .as_ref()
                .map(|value| (field.key.as_str().to_owned(), value.clone()))
        })
        .collect()
}

/// Stored `values` over the declared defaults: what the extension sees
/// (without secrets).
pub fn with_defaults(schema: &SettingsSchema, values: &Map<String, Value>) -> Map<String, Value> {
    let mut out = default_values(schema);
    for (key, value) in values {
        out.insert(key.clone(), value.clone());
    }
    out
}

/// The keys of required secret fields not in `set_secret_keys`.
pub fn missing_required_secrets(
    schema: &SettingsSchema,
    set_secret_keys: &BTreeSet<String>,
) -> Vec<String> {
    schema
        .fields
        .iter()
        .filter(|field| field.secret && field.required)
        .filter(|field| !set_secret_keys.contains(field.key.as_str()))
        .map(|field| field.key.as_str().to_owned())
        .collect()
}

// ---------------------------------------------------------------------------
// `${setting:<key>}`
// ---------------------------------------------------------------------------

/// How a setting reference starts.
pub const SETTING_REFERENCE_PREFIX: &str = "${setting:";

/// A `${` that does not start a well-formed `${setting:<key>}`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("malformed setting reference at byte {at}: {reason}")]
pub struct SettingReferenceError {
    /// Byte offset of the `${`.
    pub at: usize,
    /// What is wrong.
    pub reason: &'static str,
}

fn scan_references(value: &str) -> Result<Vec<(usize, usize, &str)>, SettingReferenceError> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(offset) = value[from..].find("${") {
        let at = from + offset;
        let rest = &value[at..];
        let Some(after_prefix) = rest.strip_prefix(SETTING_REFERENCE_PREFIX) else {
            return Err(SettingReferenceError {
                at,
                reason: "only `${setting:<key>}` is recognized",
            });
        };
        let Some(close) = after_prefix.find('}') else {
            return Err(SettingReferenceError {
                at,
                reason: "missing `}`",
            });
        };
        let key = &after_prefix[..close];
        if !is_valid_setting_key(key) {
            return Err(SettingReferenceError {
                at,
                reason: "the key is not a valid setting key",
            });
        }
        let end = at + SETTING_REFERENCE_PREFIX.len() + close + 1;
        found.push((at, end, key));
        from = end;
    }
    Ok(found)
}

/// The setting keys `value` refers to with `${setting:<key>}`, in order.
/// Any other `${` is an error; a `$` not followed by `{` is plain text.
pub fn setting_references(value: &str) -> Result<Vec<&str>, SettingReferenceError> {
    scan_references(value).map(|found| found.into_iter().map(|(_, _, key)| key).collect())
}

/// `value` with each `${setting:<key>}` replaced by `lookup(key)`; a setting
/// without a value becomes the empty string. Strings stay strings; other JSON
/// values are written as JSON (`true`, `3`).
pub fn expand_setting_references(
    value: &str,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<String, SettingReferenceError> {
    let found = scan_references(value)?;
    let mut out = String::with_capacity(value.len());
    let mut copied = 0;
    for (start, end, key) in found {
        out.push_str(&value[copied..start]);
        out.push_str(&lookup(key).unwrap_or_default());
        copied = end;
    }
    out.push_str(&value[copied..]);
    Ok(out)
}

/// The text a setting value contributes to an environment variable: strings
/// as they are, other JSON as JSON.
pub fn setting_value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Access
// ---------------------------------------------------------------------------

/// The generation a settings write expects, so a write for a record or link
/// that has since changed is refused (plan §8.2 "表单写入").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SettingsTarget {
    /// An installed extension at this install record generation.
    Installed {
        /// The record generation the form was read at.
        record: RecordGeneration,
    },
    /// A local development link at this link generation.
    Dev {
        /// The link generation the form was read at.
        link: LinkGeneration,
    },
}

/// Whether resolved values include secrets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum SecretInclusion {
    /// With secret values (`settings/get` in normal mode, `${setting:…}`).
    Include,
    /// Without them (migrate mode, anything that may be shown or logged).
    Exclude,
}

/// What the settings form shows for one instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SettingsView {
    /// Whose settings.
    pub instance: InstanceId,
    /// The generation this view was read at; pass it back when writing.
    pub target: SettingsTarget,
    /// The current revision's (or link's) schema; `None` when it declares no
    /// settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<SettingsSchema>,
    /// The stored non-secret values, without defaults.
    #[serde(default)]
    pub values: Map<String, Value>,
    /// The secret fields that have a value (values are never shown).
    #[serde(default)]
    pub set_secret_keys: BTreeSet<String>,
    /// What does not fit the schema; not empty means "settings need repair".
    #[serde(default)]
    pub issues: Vec<SettingsIssue>,
    /// An opaque value that changes whenever a settings write succeeds,
    /// secret writes included (which change none of the fields above):
    /// compare it for equality only. `None` from a host that does not keep
    /// one. Added in phase two (CCR B2-2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

impl SettingsView {
    /// Whether the settings must be fixed before the extension can run.
    pub fn needs_repair(&self) -> bool {
        !self.issues.is_empty()
    }
}

/// Why a settings read or write failed.
#[derive(Debug, Clone, thiserror::Error)]
pub enum SettingsError {
    /// No installed extension or development link with this instance id.
    #[error("{instance} is not installed or linked")]
    NotFound {
        /// The instance asked for.
        instance: InstanceId,
    },
    /// The record or link changed since the form was read; read it again.
    #[error("the settings changed since they were read")]
    Stale {
        /// What the writer expected.
        expected: SettingsTarget,
        /// What is current.
        current: SettingsTarget,
    },
    /// The values do not fit the schema.
    #[error("invalid settings: {}", join_issues(.issues))]
    Invalid {
        /// Every problem.
        issues: Vec<SettingsIssue>,
    },
    /// The key is not a secret field of the schema.
    #[error("{key:?} is not a secret setting")]
    NotASecret {
        /// The key.
        key: String,
    },
    /// The id is waiting for its uninstall cleanup; nothing can be written.
    #[error("{instance} is being cleaned up after an uninstall")]
    PendingCleanup {
        /// The instance.
        instance: InstanceId,
    },
    /// The store (snapshot files, keyring, secrets file) failed.
    #[error("settings storage failed: {message}")]
    Storage {
        /// What failed (never a secret value).
        message: String,
    },
    /// An extension-boundary error (skeletons return `not_implemented`).
    #[error(transparent)]
    Ext(Box<ExtError>),
}

impl From<ExtError> for SettingsError {
    fn from(error: ExtError) -> Self {
        SettingsError::Ext(Box::new(error))
    }
}

impl From<SettingsError> for ExtError {
    fn from(error: SettingsError) -> Self {
        let message = error.to_string();
        match error {
            SettingsError::Ext(inner) => *inner,
            SettingsError::NotFound { .. } => ExtError::not_found(message),
            SettingsError::Stale { .. } => ExtError::conflict(message),
            SettingsError::Invalid { .. } | SettingsError::NotASecret { .. } => {
                ExtError::invalid_params(message)
            }
            SettingsError::PendingCleanup { .. } => ExtError::invalid_state(message),
            SettingsError::Storage { .. } => ExtError::internal(message),
        }
    }
}

fn join_issues(issues: &[SettingsIssue]) -> String {
    issues
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

/// Settings reads and generation-checked writes for an instance (installed
/// or development link). Implemented once, by the installer (stream I0);
/// the gateway (M3), the settings form (U4) and the MCP launcher (P1) use it.
///
/// Writes run under the instance's lifecycle lock and check, in that lock,
/// that the instance still exists, its record or link generation still equals
/// `expected`, and it is not waiting for its uninstall cleanup. Writes are
/// allowed while the instance "needs settings repair": that is how repair
/// happens. A successful write tells the running process (`settings/changed`).
#[async_trait]
pub trait SettingsAccess: Send + Sync {
    /// The form's view of `instance`'s settings.
    async fn view(&self, instance: &InstanceId) -> Result<SettingsView, SettingsError>;

    /// Replaces the stored non-secret values with `values` (checked with
    /// [`validate_values`]); writes a new snapshot and points the record (or
    /// link) at it. Returns the new view.
    async fn write_values(
        &self,
        instance: &InstanceId,
        expected: &SettingsTarget,
        values: Map<String, Value>,
    ) -> Result<SettingsView, SettingsError>;

    /// Sets (`Some`) or clears (`None`) one secret field. A new key is
    /// recorded in the [`SecretKeyIndex`], durably, before the secret is
    /// written. Returns the new view.
    async fn write_secret(
        &self,
        instance: &InstanceId,
        expected: &SettingsTarget,
        key: &SettingKey,
        value: Option<SecretValue>,
    ) -> Result<SettingsView, SettingsError>;

    /// What the extension sees: stored values over defaults, plus the secret
    /// values when `secrets` is [`SecretInclusion::Include`].
    async fn resolve(
        &self,
        instance: &InstanceId,
        secrets: SecretInclusion,
    ) -> Result<Map<String, Value>, SettingsError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> SettingsSchema {
        serde_json::from_value(json!({
            "version": 2,
            "fields": [
                { "key": "token", "type": "string", "secret": true, "required": true, "title": { "en": "Token" } },
                { "key": "team", "type": "string", "enum": ["a", "b"], "default": "a", "title": { "en": "Team" } },
                { "key": "limit", "type": "integer", "min": 1, "max": 10, "title": { "en": "Limit" } },
                { "key": "name", "type": "string", "required": true, "title": { "en": "Name" } }
            ]
        }))
        .expect("schema")
    }

    fn values(value: Value) -> Map<String, Value> {
        value.as_object().cloned().expect("object")
    }

    fn set(keys: &[&str]) -> BTreeSet<String> {
        keys.iter().map(|key| (*key).to_owned()).collect()
    }

    #[test]
    fn settings_key_rule() {
        assert!(is_valid_setting_key("api.token_2-x"));
        assert!(!is_valid_setting_key(""));
        assert!(!is_valid_setting_key("a:b"));
        assert!(!is_valid_setting_key("a b"));
        assert!(!is_valid_setting_key(&"k".repeat(129)));
        assert!(is_valid_setting_key(&"k".repeat(128)));
        assert!(serde_json::from_value::<SettingKey>(json!("a/b")).is_err());
        let instance: InstanceId = "dev:acme.board".parse().expect("instance");
        let key = SettingKey::new("token").expect("key");
        assert_eq!(secret_account(&instance, &key), "dev:acme.board:token");
        assert_eq!(
            SecretStore::Settings.keyring_service(),
            "codeg-ext-settings"
        );
        assert_eq!(SecretStore::Secrets.file_name(), "secrets.json");
    }

    #[test]
    fn settings_validate_values_reports_each_problem() {
        let schema = schema();
        let good = values(json!({ "team": "b", "limit": 3, "name": "x" }));
        assert_eq!(validate_values(&schema, &good, &set(&["token"])), Ok(()));

        let bad = values(json!({ "team": "c", "limit": 11, "token": "x", "extra": 1 }));
        let issues = validate_values(&schema, &bad, &BTreeSet::new()).expect_err("invalid");
        let problems: Vec<(Option<&str>, &SettingsProblem)> = issues
            .iter()
            .map(|issue| (issue.key.as_deref(), &issue.problem))
            .collect();
        assert!(problems.contains(&(Some("team"), &SettingsProblem::NotAllowed)));
        assert!(problems.contains(&(
            Some("limit"),
            &SettingsProblem::AboveMax {
                max: Number::from(10)
            }
        )));
        assert!(problems.contains(&(Some("token"), &SettingsProblem::SecretInValues)));
        assert!(problems.contains(&(Some("extra"), &SettingsProblem::UnknownKey)));
        assert!(problems.contains(&(Some("name"), &SettingsProblem::Required)));
        assert!(problems.contains(&(Some("token"), &SettingsProblem::SecretRequired)));

        let blank = values(json!({ "name": "" }));
        let issues = validate_values(&schema, &blank, &set(&["token"])).expect_err("blank");
        assert_eq!(
            issues,
            vec![SettingsIssue::at("name", SettingsProblem::Required)]
        );
        let wrong = values(json!({ "name": "n", "limit": "3" }));
        let issues = validate_values(&schema, &wrong, &set(&["token"])).expect_err("type");
        assert_eq!(
            issues,
            vec![SettingsIssue::at(
                "limit",
                SettingsProblem::WrongType {
                    expected: SettingType::Integer
                }
            )]
        );
    }

    #[test]
    fn settings_carry_over_drops_unknown_and_secret_keys() {
        let schema = schema();
        let old = values(json!({ "name": "n", "removed": true, "token": "leaked" }));
        let kept = carry_over(&schema, &old, &set(&["token"])).expect("fits");
        assert_eq!(kept, values(json!({ "name": "n" })));
        let missing = values(json!({ "removed": true }));
        assert!(carry_over(&schema, &missing, &set(&["token"])).is_err());
    }

    #[test]
    fn settings_migration_result_rules() {
        let schema = schema();
        assert!(validate_migration_result(&schema, &json!([1]), &set(&["token"])).is_err());
        let with_secret = json!({ "name": "n", "token": "x" });
        let issues =
            validate_migration_result(&schema, &with_secret, &set(&["token"])).expect_err("secret");
        assert_eq!(
            issues,
            vec![SettingsIssue::at("token", SettingsProblem::SecretInValues)]
        );
        let ok = validate_migration_result(&schema, &json!({ "name": "n" }), &set(&["token"]))
            .expect("valid");
        assert_eq!(ok, values(json!({ "name": "n" })));
    }

    #[test]
    fn settings_defaults_and_missing_secrets() {
        let schema = schema();
        assert_eq!(default_values(&schema), values(json!({ "team": "a" })));
        let merged = with_defaults(&schema, &values(json!({ "name": "n" })));
        assert_eq!(merged, values(json!({ "team": "a", "name": "n" })));
        assert_eq!(
            missing_required_secrets(&schema, &BTreeSet::new()),
            ["token"]
        );
        assert!(missing_required_secrets(&schema, &set(&["token"])).is_empty());
    }

    #[test]
    fn settings_references_parse_and_expand() {
        assert_eq!(
            setting_references("Bearer ${setting:token} for ${setting:team}"),
            Ok(vec!["token", "team"])
        );
        assert_eq!(setting_references("cost $5"), Ok(Vec::new()));
        assert!(setting_references("${env:HOME}").is_err());
        assert!(setting_references("${setting:token").is_err());
        assert!(setting_references("${setting:bad key}").is_err());
        let expanded =
            expand_setting_references("Bearer ${setting:token}/${setting:none}", |key| {
                (key == "token").then(|| "s3cret".to_owned())
            })
            .expect("expand");
        assert_eq!(expanded, "Bearer s3cret/");
        assert_eq!(setting_value_text(&json!(true)), "true");
        assert_eq!(setting_value_text(&json!("x")), "x");
    }

    #[test]
    fn settings_secret_key_index_records_and_cleans_up() {
        let instance: InstanceId = "acme.board".parse().expect("instance");
        let key = SettingKey::new("token").expect("key");
        let mut index = SecretKeyIndex::empty();
        assert!(index.record(&instance, SecretStore::Settings, &key));
        assert!(!index.record(&instance, SecretStore::Settings, &key));
        assert!(!index.is_pending_cleanup(&instance));
        index.mark_pending_cleanup(&instance);
        assert_eq!(index.pending_cleanups(), vec![instance.clone()]);
        assert!(index.finish_cleanup(&instance));
        index.forget_key(&instance, SecretStore::Settings, "token");
        assert!(!index.finish_cleanup(&instance));
        assert!(index.instances.is_empty());

        let wire = serde_json::to_value(&{
            let mut index = SecretKeyIndex::empty();
            index.record(&instance, SecretStore::Secrets, &key);
            index
        })
        .expect("serialize");
        assert_eq!(
            wire,
            json!({ "format": 1, "instances": { "acme.board": { "secrets": ["token"] } } })
        );
    }

    #[test]
    fn settings_secret_value_is_redacted() {
        let secret = SecretValue::new("s3cret");
        assert_eq!(format!("{secret:?}"), "<redacted>");
        assert_eq!(secret.expose(), "s3cret");
        let file = SecretsFile {
            format: 1,
            values: [("token".to_owned(), secret)].into_iter().collect(),
        };
        assert!(!format!("{file:?}").contains("s3cret"));
        assert_eq!(
            serde_json::to_value(&file).expect("serialize"),
            json!({ "format": 1, "values": { "token": "s3cret" } })
        );
    }

    #[test]
    fn settings_error_maps_to_ext_error_codes() {
        let instance: InstanceId = "acme.board".parse().expect("instance");
        let stale = SettingsError::Stale {
            expected: SettingsTarget::Installed {
                record: RecordGeneration::new(1),
            },
            current: SettingsTarget::Installed {
                record: RecordGeneration::new(2),
            },
        };
        assert!(ExtError::from(stale).is(crate::error::ExtErrorCode::Conflict));
        assert!(ExtError::from(SettingsError::NotFound { instance })
            .is(crate::error::ExtErrorCode::NotFound));
        let skeleton: SettingsError = ExtError::not_implemented("I0").into();
        assert_eq!(
            ExtError::from(skeleton).not_implemented_stream(),
            Some("I0")
        );
    }
}
