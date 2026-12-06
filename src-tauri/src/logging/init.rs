//! [`codeg_base::logging::init`], re-exported, plus phase 2 of the startup
//! sequence, which reads the app database.

pub use codeg_base::logging::init::*;

use crate::logging::{LogSettings, LOGGING_LEVEL_KEY};

/// Phase 2: override the default level from the persisted `logging.level` KV
/// value, unless an explicit `CODEG_LOG` / `RUST_LOG` is set (env wins). No-op
/// when no hub is installed (mcp) or the value is absent/unparseable.
pub async fn apply_persisted_level(conn: &sea_orm::DatabaseConnection) {
    if env_level_is_set() {
        return;
    }
    let Some(hub) = crate::logging::hub::log_hub() else {
        return;
    };
    if let Ok(Some(raw)) =
        crate::db::service::app_metadata_service::get_value(conn, LOGGING_LEVEL_KEY).await
    {
        if let Ok(settings) = serde_json::from_str::<LogSettings>(&raw) {
            hub.apply_settings(&settings);
        }
    }
}
