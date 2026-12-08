//! The page's settings, one JSON value in `app_metadata`.

use sea_orm::DatabaseConnection;

use crate::db::service::app_metadata_service;

use super::model::UsageLimitsSettings;

const KEY: &str = "usage_limits_settings";
/// The intervals the settings offer.
pub const INTERVALS: [u32; 4] = [5, 10, 15, 30];

pub async fn load(conn: &DatabaseConnection) -> UsageLimitsSettings {
    match app_metadata_service::get_value(conn, KEY).await {
        Ok(Some(raw)) => serde_json::from_str::<UsageLimitsSettings>(&raw)
            .map(normalize)
            .unwrap_or_default(),
        _ => UsageLimitsSettings::default(),
    }
}

pub async fn save(
    conn: &DatabaseConnection,
    settings: UsageLimitsSettings,
) -> Result<UsageLimitsSettings, crate::db::error::DbError> {
    let settings = normalize(settings);
    let raw = serde_json::to_string(&settings).unwrap_or_else(|_| "{}".to_string());
    app_metadata_service::upsert_value(conn, KEY, &raw).await?;
    Ok(settings)
}

/// An interval off the list falls to the nearest one; agents appear once.
pub fn normalize(mut settings: UsageLimitsSettings) -> UsageLimitsSettings {
    if !INTERVALS.contains(&settings.interval_mins) {
        settings.interval_mins = *INTERVALS
            .iter()
            .min_by_key(|choice| choice.abs_diff(settings.interval_mins))
            .unwrap_or(&10);
    }
    settings.disabled_agents.sort();
    settings.disabled_agents.dedup();
    settings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::agent::AgentType;

    #[test]
    fn intervals_snap_to_the_offered_ones() {
        let snap = |mins| {
            normalize(UsageLimitsSettings {
                interval_mins: mins,
                ..UsageLimitsSettings::default()
            })
            .interval_mins
        };
        assert_eq!(snap(10), 10);
        assert_eq!(snap(0), 5);
        assert_eq!(snap(14), 15);
        assert_eq!(snap(600), 30);
        let settings = normalize(UsageLimitsSettings {
            disabled_agents: vec![AgentType::Codex, AgentType::ClaudeCode, AgentType::Codex],
            ..UsageLimitsSettings::default()
        });
        assert_eq!(
            settings.disabled_agents,
            vec![AgentType::ClaudeCode, AgentType::Codex]
        );
    }

    #[test]
    fn a_partial_value_keeps_what_it_says() {
        let parsed: UsageLimitsSettings = serde_json::from_str(r#"{"enabled":false}"#).unwrap();
        assert!(!parsed.enabled);
        assert_eq!(parsed.interval_mins, 10);
        // Saved before the status bar summary existed: it shows.
        assert!(parsed.status_bar);
    }
}
