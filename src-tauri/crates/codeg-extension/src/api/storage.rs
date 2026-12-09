//! `storage/*`, `settings/get` and `secrets/*`: what every extension has,
//! without a capability.
//!
//! - **Storage** is a key-value store of JSON values, kept in Codeg's
//!   database per extension instance (stream M3). A value is at most 256 KB
//!   of JSON text, all values together at most 5 MB.
//! - **Settings** are the values the user entered in the extension's settings
//!   form (its manifest's `contributes.settings`). Secret settings are
//!   included, except while the process migrates settings.
//! - **Secrets** are the extension's own credentials store, separate from
//!   its settings: the system keyring on the desktop (service `codeg-ext`,
//!   account `<instance>:<key>`), a per-extension owner-only file on a server.
//!
//! The namespace is always the calling instance's, taken from the
//! authenticated connection, never from the params.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::settings::SettingKey;

/// Longest storage key, in bytes.
pub const MAX_STORAGE_KEY_BYTES: usize = 256;

/// Largest storage value, in bytes of its JSON text.
pub const MAX_STORAGE_VALUE_BYTES: usize = 256 * 1024;

/// Most bytes of JSON text one instance may keep in storage, all values
/// together.
pub const MAX_STORAGE_TOTAL_BYTES: usize = 5 * 1024 * 1024;

/// Largest secret value, in bytes of UTF-8 (a limit of the Windows credential
/// store, which holds 2560 bytes).
pub const MAX_SECRET_VALUE_BYTES: usize = 2048;

/// Whether `key` is a valid storage key: 1 to 256 bytes, no control
/// characters.
pub fn is_valid_storage_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_STORAGE_KEY_BYTES && !key.chars().any(char::is_control)
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

/// Params of `storage/get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StorageGetParams {
    /// The key: 1 to 256 bytes, no control characters.
    #[schemars(length(min = 1, max = 256))]
    pub key: String,
}

/// Result of `storage/get`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StorageGetResult {
    /// Whether the key has a value.
    pub found: bool,
    /// The value, when found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

/// Params of `storage/set`. Fails with `invalid_params` when the value is
/// larger than 256 KB, and with `rate_limited` when it would take the
/// extension's storage past 5 MB.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StorageSetParams {
    /// The key: 1 to 256 bytes, no control characters.
    #[schemars(length(min = 1, max = 256))]
    pub key: String,
    /// Any JSON value, at most 256 KB as JSON text.
    pub value: Value,
}

/// Params of `storage/delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StorageDeleteParams {
    /// The key.
    #[schemars(length(min = 1, max = 256))]
    pub key: String,
}

/// Params of `storage/keys`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StorageKeysParams {
    /// Only keys starting with this prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
}

/// Result of `storage/keys`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StorageKeysResult {
    /// The keys, sorted.
    pub keys: Vec<String>,
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// Params of `settings/get`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SettingsGetParams {
    /// Only these keys; omitted = every setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<Vec<SettingKey>>,
}

/// The extension's settings: the result of `settings/get`, and the params of
/// the `settings/changed` notification.
// `Debug` prints the keys only: the values may hold secret settings.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SettingsValues {
    /// Values by setting key. A setting without a value and without a default
    /// is absent.
    pub values: Map<String, Value>,
}

impl std::fmt::Debug for SettingsValues {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettingsValues")
            .field("keys", &self.values.keys().collect::<Vec<_>>())
            .finish()
    }
}

// ---------------------------------------------------------------------------
// Secrets
// ---------------------------------------------------------------------------

/// Params of `secrets/get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SecretGetParams {
    /// The key: 1 to 128 characters of `A-Z a-z 0-9 _ . -`.
    pub key: SettingKey,
}

/// Result of `secrets/get`.
// `Debug` never prints the value.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SecretGetResult {
    /// The secret, when one is stored under the key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

/// Params of `secrets/set`.
// `Debug` never prints the value.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SecretSetParams {
    /// The key: 1 to 128 characters of `A-Z a-z 0-9 _ . -`.
    pub key: SettingKey,
    /// The secret, at most 2048 bytes of UTF-8.
    pub value: String,
}

/// Params of `secrets/delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SecretDeleteParams {
    /// The key.
    pub key: SettingKey,
}

impl std::fmt::Debug for SecretGetResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretGetResult")
            .field("found", &self.value.is_some())
            .finish()
    }
}

impl std::fmt::Debug for SecretSetParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretSetParams")
            .field("key", &self.key)
            .field("value", &"<redacted>")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn storage_key_rules() {
        assert!(is_valid_storage_key("board/columns"));
        assert!(is_valid_storage_key("看板"));
        assert!(!is_valid_storage_key(""));
        assert!(!is_valid_storage_key("a\nb"));
        assert!(!is_valid_storage_key(
            &"k".repeat(MAX_STORAGE_KEY_BYTES + 1)
        ));
        assert!(is_valid_storage_key(&"k".repeat(MAX_STORAGE_KEY_BYTES)));
    }

    #[test]
    fn storage_secret_keys_use_the_setting_key_rule() {
        for ok in ["token", "jira.api-token", "A_1"] {
            let params: SecretGetParams = serde_json::from_value(json!({ "key": ok })).expect(ok);
            assert_eq!(params.key.as_str(), ok);
        }
        let too_long = "x".repeat(129);
        for bad in ["", "a:b", "a b", "ключ", "a/b", too_long.as_str()] {
            assert!(
                serde_json::from_value::<SecretGetParams>(json!({ "key": bad })).is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn storage_get_result_distinguishes_missing_from_null() {
        let missing = StorageGetResult {
            found: false,
            value: None,
        };
        assert_eq!(
            serde_json::to_value(&missing).expect("serialize"),
            json!({ "found": false })
        );
        let null = StorageGetResult {
            found: true,
            value: Some(Value::Null),
        };
        assert_eq!(
            serde_json::to_value(&null).expect("serialize"),
            json!({ "found": true, "value": null })
        );
    }

    #[test]
    fn storage_secret_values_never_reach_debug_output() {
        let params = SecretSetParams {
            key: SettingKey::new("token").expect("valid key"),
            value: "hunter2".to_owned(),
        };
        let shown = format!("{params:?}");
        assert!(shown.contains("token"));
        assert!(!shown.contains("hunter2"));
        // Nor through the parsed call the gateway may log.
        let call = crate::api::HostCall::SecretsSet(params);
        assert!(!format!("{call:?}").contains("hunter2"));

        let value = SecretGetResult {
            value: Some("hunter2".to_owned()),
        };
        assert!(!format!("{value:?}").contains("hunter2"));

        let mut values = Map::new();
        values.insert("token".to_owned(), json!("hunter2"));
        let settings = SettingsValues { values };
        let shown = format!("{settings:?}");
        assert!(shown.contains("token"));
        assert!(!shown.contains("hunter2"));
    }
}
