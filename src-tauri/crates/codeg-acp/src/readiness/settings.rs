//! The binary settings of the native CLIs per instance: which copy a launch
//! may use (B6's source setting) and the explicit program ("Choose an
//! installed binary…"). Kept in one device-local `app_metadata` row: the
//! paths are this computer's, so it never syncs or restores elsewhere.
//!
//! An added instance without settings of its own reads its kind's default
//! instance's: the CLI binary is usually the same for every account.

use std::collections::BTreeMap;

use codeg_protocol::agent::AgentInstanceId;
use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};

use crate::db::error::DbError;
use crate::db::service::app_metadata_service;
use crate::runtime_store::SourceSetting;

/// The `app_metadata` key. Device-local: not a portable config-sync key, not
/// restored from a backup.
pub const BINARY_SETTINGS_KEY: &str = "agent_binary_settings";

/// Serializes this process's read-modify-writes of the row.
static WRITE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// One instance's binary settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinarySettings {
    #[serde(default)]
    pub source: SourceSetting,
    /// The program a launch runs, used as it is (B6 detection step 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explicit_path: Option<String>,
}

impl BinarySettings {
    /// Whether detection picks the copy: nothing was chosen.
    pub fn is_automatic(&self) -> bool {
        self.source == SourceSetting::Auto && self.explicit_path.is_none()
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    instances: BTreeMap<String, BinarySettings>,
}

async fn read(conn: &DatabaseConnection) -> Stored {
    match app_metadata_service::get_value(conn, BINARY_SETTINGS_KEY).await {
        Ok(Some(raw)) => serde_json::from_str(&raw).unwrap_or_else(|error| {
            tracing::warn!(target: "codeg_lib::readiness::settings",
                %error,
                "agent binary settings are unreadable; using the defaults"
            );
            Stored::default()
        }),
        Ok(None) => Stored::default(),
        Err(error) => {
            tracing::warn!(target: "codeg_lib::readiness::settings",
                %error,
                "agent binary settings could not be read; using the defaults"
            );
            Stored::default()
        }
    }
}

/// `instance`'s settings: its own, else its kind's default instance's, else
/// the defaults (auto, no explicit program).
pub async fn load(conn: &DatabaseConnection, instance: &AgentInstanceId) -> BinarySettings {
    let stored = read(conn).await;
    stored
        .instances
        .get(&instance.to_string())
        .or_else(|| {
            stored
                .instances
                .get(&AgentInstanceId::default_for(instance.kind()).to_string())
        })
        .cloned()
        .unwrap_or_default()
}

/// Change `instance`'s own settings (starting from what it reads now) and
/// store them.
pub async fn update(
    conn: &DatabaseConnection,
    instance: &AgentInstanceId,
    change: impl FnOnce(&mut BinarySettings),
) -> Result<BinarySettings, DbError> {
    let _serial = WRITE_LOCK.lock().await;
    let mut settings = load(conn, instance).await;
    change(&mut settings);
    let mut stored = read(conn).await;
    stored
        .instances
        .insert(instance.to_string(), settings.clone());
    let raw = serde_json::to_string(&stored)
        .map_err(|e| DbError::Validation(format!("agent binary settings: {e}")))?;
    app_metadata_service::upsert_value(conn, BINARY_SETTINGS_KEY, &raw).await?;
    Ok(settings)
}
