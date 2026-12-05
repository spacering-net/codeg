use std::time::Duration;

use serde::{de, Deserialize, Deserializer};

use crate::app_error::{AppCommandError, AppErrorCode};

pub const SETTINGS_CHANGED: &str = "host-plugins://settings-changed";
pub const CATALOG_CHANGED: &str = "host-plugins://changed";
pub(super) const ACTIVITY_CHANGED: &str = "host-plugins://activity";
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
pub(super) const MAX_PLUGINS: usize = 32;
pub(super) const MAX_CONTRIBUTIONS: usize = 16;
pub(super) const MAX_TURNS: usize = 128;
pub(super) const MAX_INSTALL_PREVIEWS: usize = 16;
pub(super) const INSTALL_PREVIEW_LIFETIME: Duration = Duration::from_secs(300);

pub(super) fn valid_id(value: &str) -> bool {
    value.len() <= 80
        && value.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'.')
        })
}

pub(super) fn valid_label(value: &str) -> bool {
    !value.trim().is_empty() && value.chars().count() <= 100 && !value.chars().any(char::is_control)
}

pub(super) fn catalog_error(error: &str) -> AppCommandError {
    AppCommandError::new(AppErrorCode::IoError, "Host plugin catalog is unavailable")
        .with_detail(error.to_owned())
}

pub(super) fn invalid(message: impl Into<String>) -> AppCommandError {
    AppCommandError::new(AppErrorCode::InvalidInput, message)
}

pub(super) fn deserialize_id<'de, D: Deserializer<'de>>(input: D) -> Result<String, D::Error> {
    let id = String::deserialize(input)?;
    if valid_id(&id) {
        Ok(id)
    } else {
        Err(de::Error::custom("Invalid plugin or contribution ID"))
    }
}

pub(super) fn deserialize_non_empty<'de, D: Deserializer<'de>>(
    input: D,
) -> Result<String, D::Error> {
    non_empty(String::deserialize(input)?)
}

pub(super) fn deserialize_optional_non_empty<'de, D: Deserializer<'de>>(
    input: D,
) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(input)?
        .map(non_empty)
        .transpose()
}

fn non_empty<E: de::Error>(value: String) -> Result<String, E> {
    if value.trim().is_empty() {
        Err(E::custom("Expected a non-empty string"))
    } else {
        Ok(value)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, serde::Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PluginUiAction {
    OpenWorkspacePanel {
        #[serde(deserialize_with = "deserialize_id")]
        panel_id: String,
    },
    OpenScreen {
        #[serde(deserialize_with = "deserialize_id")]
        screen_id: String,
    },
}

pub(super) fn deserialize_schema<'de, D: Deserializer<'de>>(
    input: D,
) -> Result<serde_json::Value, D::Error> {
    let value = serde_json::Value::deserialize(input)?;
    if value.is_object() || value.is_boolean() {
        Ok(value)
    } else {
        Err(de::Error::custom(
            "Expected an object or boolean JSON Schema",
        ))
    }
}

/// Deserialize a present field, leaving missing fields for `serde(default)`.
/// An inner `Option` allows callers to distinguish explicit null from absence.
pub(super) fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    input: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(input).map(Some)
}

pub(super) fn serde_non_null<'de, D: Deserializer<'de>>(
    input: D,
) -> Result<Option<serde_json::Value>, D::Error> {
    use serde_json::Value;
    match Value::deserialize(input)? {
        Value::Null => Err(de::Error::custom("Expected a non-null JSON value")),
        value => Ok(Some(value)),
    }
}
