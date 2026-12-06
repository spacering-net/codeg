use std::{collections::BTreeSet, time::Duration};

use serde::{de, Deserialize, Deserializer};

use crate::app_error::{AppCommandError, AppErrorCode};

use super::{
    manifest::ServerModule,
    text::{LocalizedText, Translations},
};

pub const SETTINGS_CHANGED: &str = "host-plugins://settings-changed";
pub const CATALOG_CHANGED: &str = "host-plugins://changed";
pub(super) const ACTIVITY_CHANGED: &str = "host-plugins://activity";
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
pub(super) const MAX_PLUGINS: usize = 32;
pub(super) const MAX_CONTRIBUTIONS: usize = 16;
pub(super) const MAX_INSERT_BYTES: usize = 16 * 1024;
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

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, serde::Serialize, schemars::JsonSchema)]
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
    CallMethod {
        method: String,
    },
    OpenClientSurface {
        #[serde(deserialize_with = "deserialize_id")]
        surface_id: String,
    },
    InsertText {
        text: String,
        #[serde(default, skip_serializing_if = "Translations::is_empty")]
        text_translations: Translations,
    },
}

pub(super) struct UiActionTargets<'a> {
    pub workspace_panels: BTreeSet<&'a str>,
    pub screens: BTreeSet<&'a str>,
    pub client_surfaces: BTreeSet<&'a str>,
    pub server: Option<&'a ServerModule>,
}

impl PluginUiAction {
    pub(super) fn validate(&self, targets: &UiActionTargets<'_>) -> Result<(), &'static str> {
        match self {
            Self::OpenWorkspacePanel { panel_id }
                if !targets.workspace_panels.contains(panel_id.as_str()) =>
            {
                Err("panelId must name a workspace panel in this plugin")
            }
            Self::OpenScreen { screen_id } if !targets.screens.contains(screen_id.as_str()) => {
                Err("screenId must name a screen in this plugin")
            }
            Self::OpenClientSurface { surface_id }
                if !targets.client_surfaces.contains(surface_id.as_str()) =>
            {
                Err("surfaceId must name a client surface in this plugin")
            }
            Self::CallMethod { method }
                if !targets.server.is_some_and(|server| server.has_method(method)) =>
            {
                Err("method must be declared in this plugin's server.methods")
            }
            Self::InsertText { text, text_translations }
                if !LocalizedText::new(text, text_translations).is_valid(valid_insert_text) =>
            {
                Err("insertText requires nonempty NUL-free text of up to 16 KiB after line ending normalization")
            }
            _ => Ok(()),
        }
    }
}

fn valid_insert_text(text: &str) -> bool {
    // A CRLF pair loses one byte. A bare CR becomes a one-byte LF.
    let normalized_len = text.len() - text.matches("\r\n").count();
    normalized_len > 0 && normalized_len <= MAX_INSERT_BYTES && !text.contains('\0')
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
