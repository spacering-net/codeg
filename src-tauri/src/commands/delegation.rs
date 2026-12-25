//! Delegation settings persistence + Tauri/HTTP command surface.
//!
//! These knobs survive across restarts:
//!   * `delegation.enabled` — feature kill switch (default false)
//!   * `delegation.depth_limit` — max chain depth a child is allowed to sit at
//!   * `delegation.agent_defaults` — per-agent spawn overrides (JSON blob):
//!     options, and the account a call for the agent alone runs on
//!   * `delegation.completed_cache_max_mb` — per-parent byte budget (in MB) for
//!     the broker's in-memory cache of completed result text (`0` = unlimited)
//!
//! On startup `apply_persisted_config` reads these keys from `app_metadata`
//! and pushes them into the live `DelegationBroker`. On UI save,
//! `set_delegation_settings_core` writes these keys and immediately
//! re-applies — the broker has no concept of "pending config", it just
//! owns the current `DelegationConfig`. The previously-persisted
//! `delegation.default_timeout_seconds` key is ignored on read (the broker
//! no longer applies a timeout; cancellation flows through MCP
//! `notifications/cancelled` instead).

use std::collections::BTreeMap;
use std::path::PathBuf;
#[cfg(any(test, feature = "tauri-runtime"))]
use std::sync::Arc;

use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::acp::delegation::broker::{DelegationBroker, DelegationConfig};
use crate::acp::delegation::types::DelegationAgentDefaults;
use crate::app_error::AppCommandError;
use crate::db::service::app_metadata_service;
use crate::models::AgentType;
use crate::web::event_bridge::{emit_event, EventEmitter, DELEGATION_SETTINGS_CHANGED_EVENT};

pub const KEY_DELEGATION_ENABLED: &str = "delegation.enabled";
pub const KEY_DELEGATION_DEPTH: &str = "delegation.depth_limit";
/// Single JSON-serialized key for the per-agent delegation overrides.
/// Stored as one blob (rather than one row per agent×option) because the
/// option set is dynamic and per-agent — flat keys can't enumerate it.
pub const KEY_DELEGATION_AGENT_DEFAULTS: &str = "delegation.agent_defaults";
/// Per-parent completed-result cache budget, in MB. `0` = unlimited.
pub const KEY_DELEGATION_COMPLETED_CACHE_MB: &str = "delegation.completed_cache_max_mb";

pub const DEPTH_MIN: u32 = 1;
pub const DEPTH_MAX: u32 = 8;

/// Product default for the completed-result cache budget, in MB. Used by
/// `DelegationSettings::default()` and as the serde fallback when a payload
/// omits the field (absent ≠ unlimited).
pub const DEFAULT_COMPLETED_CACHE_MB: u32 = 512;

fn default_completed_cache_max_mb() -> u32 {
    DEFAULT_COMPLETED_CACHE_MB
}

/// Newtype so the Tauri managed-state lookup can distinguish the delegation
/// UDS path from other `PathBuf`s in the state graph.
#[derive(Clone)]
pub struct DelegationSocketPath(pub PathBuf);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DelegationSettings {
    pub enabled: bool,
    pub depth_limit: u32,
    /// Per-agent default overrides applied by the delegation broker when
    /// codeg-mcp spawns a subagent. Empty map → no overrides anywhere,
    /// which is the pre-existing behavior. An entry's account
    /// (`agent_instance`) is saved as every account pick is: left out, the
    /// entry keeps the one it has (an editor that knows nothing of accounts
    /// never moves it off one); the bare kind resets it to the default one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_defaults: BTreeMap<AgentType, DelegationAgentDefaults>,
    /// Per-parent byte budget (in MB) for the broker's in-memory cache of
    /// completed sub-agent result text. `0` = unlimited. Converted to bytes in
    /// `into_broker_config`. Absent in a payload → the product default (not
    /// unlimited), so an older client can't silently disable the valve.
    #[serde(default = "default_completed_cache_max_mb")]
    pub completed_cache_max_mb: u32,
}

impl Default for DelegationSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            depth_limit: 1,
            agent_defaults: BTreeMap::new(),
            completed_cache_max_mb: DEFAULT_COMPLETED_CACHE_MB,
        }
    }
}

impl DelegationSettings {
    fn clamped(self) -> Self {
        Self {
            enabled: self.enabled,
            depth_limit: self.depth_limit.clamp(DEPTH_MIN, DEPTH_MAX),
            agent_defaults: self
                .agent_defaults
                .into_iter()
                .map(|(kind, mut entry)| {
                    // Kept only for an added account of the entry's agent.
                    entry.agent_instance =
                        Some(entry.instance_of(kind)).filter(|id| !id.is_default());
                    (kind, entry)
                })
                .filter(|(_, v)| !v.is_empty())
                .collect(),
            // No upper clamp: the cache budget is a user memory choice, not a
            // safety rail. `0` stays `0` (unlimited).
            completed_cache_max_mb: self.completed_cache_max_mb,
        }
    }

    /// Settle the accounts of a save over the `saved` settings: an entry that
    /// leaves its account out keeps the one saved for that agent, and an
    /// account of another agent is refused.
    fn settle_accounts(&mut self, saved: &DelegationSettings) -> Result<(), AppCommandError> {
        for (kind, entry) in &mut self.agent_defaults {
            match &entry.agent_instance {
                Some(id) if id.kind() != *kind => {
                    return Err(AppCommandError::invalid_input(format!(
                        "the account {id} is not one of {}",
                        kind.as_wire()
                    )));
                }
                Some(_) => {}
                None => {
                    entry.agent_instance = saved
                        .agent_defaults
                        .get(kind)
                        .and_then(|saved| saved.agent_instance.clone());
                }
            }
        }
        Ok(())
    }

    fn into_broker_config(self) -> DelegationConfig {
        DelegationConfig {
            enabled: self.enabled,
            depth_limit: self.depth_limit,
            agent_defaults: self.agent_defaults,
            // MB → bytes. `saturating_mul` guards a pathologically large MB
            // value from wrapping on 32-bit `usize` targets.
            completed_cache_cap_bytes: (self.completed_cache_max_mb as usize)
                .saturating_mul(1024 * 1024),
        }
    }
}

/// Read all persisted keys from `app_metadata`, falling back to defaults
/// for any missing or malformed value. Never errors hard — corrupt
/// persistence is treated as "no preference yet."
pub async fn load_delegation_settings(conn: &DatabaseConnection) -> DelegationSettings {
    let mut settings = DelegationSettings::default();
    if let Ok(Some(raw)) = app_metadata_service::get_value(conn, KEY_DELEGATION_ENABLED).await {
        if let Ok(v) = raw.parse::<bool>() {
            settings.enabled = v;
        }
    }
    if let Ok(Some(raw)) = app_metadata_service::get_value(conn, KEY_DELEGATION_DEPTH).await {
        if let Ok(v) = raw.parse::<u32>() {
            settings.depth_limit = v;
        }
    }
    if let Ok(Some(raw)) =
        app_metadata_service::get_value(conn, KEY_DELEGATION_COMPLETED_CACHE_MB).await
    {
        if let Ok(v) = raw.parse::<u32>() {
            settings.completed_cache_max_mb = v;
        }
    }
    if let Ok(Some(raw)) =
        app_metadata_service::get_value(conn, KEY_DELEGATION_AGENT_DEFAULTS).await
    {
        // Corrupt JSON → keep defaults (empty map). Matches the "never errors
        // hard" contract on the other two keys above.
        if let Ok(parsed) =
            serde_json::from_str::<BTreeMap<AgentType, DelegationAgentDefaults>>(&raw)
        {
            settings.agent_defaults = parsed;
        }
    }
    settings.clamped()
}

/// A stored [`KEY_DELEGATION_AGENT_DEFAULTS`] value as a config snapshot
/// carries it: without its accounts, which exist on one computer only. A value
/// that does not read is passed through.
pub(crate) fn agent_defaults_without_accounts(raw: &str) -> String {
    let Ok(mut entries) = serde_json::from_str::<Map<String, Value>>(raw) else {
        return raw.to_owned();
    };
    for entry in entries.values_mut() {
        if let Some(entry) = entry.as_object_mut() {
            entry.remove("agent_instance");
        }
    }
    entries.retain(|_, entry| entry.as_object().is_none_or(|entry| !entry.is_empty()));
    Value::Object(entries).to_string()
}

/// A snapshot's [`KEY_DELEGATION_AGENT_DEFAULTS`] value as this computer
/// stores it: the snapshot's options on the accounts picked here (`local`, the
/// value it replaces).
pub(crate) fn agent_defaults_on_local_accounts(incoming: &str, local: Option<&str>) -> String {
    let incoming = agent_defaults_without_accounts(incoming);
    let Ok(mut entries) = serde_json::from_str::<Map<String, Value>>(&incoming) else {
        return incoming;
    };
    let local = local
        .and_then(|raw| serde_json::from_str::<Map<String, Value>>(raw).ok())
        .unwrap_or_default();
    for (kind, entry) in local {
        let Some(account) = entry.get("agent_instance").filter(|id| id.is_string()) else {
            continue;
        };
        if let Some(entry) = entries
            .entry(kind)
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
        {
            entry.insert("agent_instance".to_owned(), account.clone());
        }
    }
    Value::Object(entries).to_string()
}

/// Pull settings from the DB and push the resulting `DelegationConfig` onto
/// the broker. Idempotent — safe to call on startup, after settings save, or
/// after any external write to `app_metadata`.
pub async fn apply_persisted_config(conn: &DatabaseConnection, broker: &DelegationBroker) {
    let settings = load_delegation_settings(conn).await;
    broker.set_config(settings.into_broker_config()).await;
}

/// Serializes every write to this record within the process. Both writers below
/// finish by pushing the record onto the broker, and `load_delegation_settings`
/// reads the four keys in four separate queries — so interleaved writers can
/// leave the database correct while the broker (which is what actually gates a
/// delegation) settles on a value neither of them intended.
static DELEGATION_WRITE_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Move only the on/off switch, leaving the depth limit, the cache ceiling and
/// the per-agent defaults at whatever the database holds.
///
/// [`set_delegation_settings_core`] republishes all four keys, which is right
/// for the settings form and wrong for a caller that only means to flip
/// `enabled` — the status-bar popover reads the record, flips one bool and
/// would write the other three back, reverting any concurrent edit to them.
pub async fn set_delegation_enabled_core(
    conn: &DatabaseConnection,
    broker: &DelegationBroker,
    emitter: &EventEmitter,
    enabled: bool,
) -> Result<DelegationSettings, AppCommandError> {
    let _guard = DELEGATION_WRITE_LOCK.lock().await;
    app_metadata_service::upsert_value(conn, KEY_DELEGATION_ENABLED, &enabled.to_string())
        .await
        .map_err(AppCommandError::from)?;
    let settings = load_delegation_settings(conn).await;
    broker.set_config(settings.clone().into_broker_config()).await;
    emit_event(emitter, DELEGATION_SETTINGS_CHANGED_EVENT, &settings);
    Ok(settings)
}

/// Persist + apply. Used by both the Tauri command and the HTTP handler so
/// the clamp / re-apply chain is in exactly one place.
pub async fn set_delegation_settings_core(
    conn: &DatabaseConnection,
    broker: &DelegationBroker,
    emitter: &EventEmitter,
    mut desired: DelegationSettings,
) -> Result<DelegationSettings, AppCommandError> {
    let _guard = DELEGATION_WRITE_LOCK.lock().await;
    desired.settle_accounts(&load_delegation_settings(conn).await)?;
    let clamped = desired.clamped();
    app_metadata_service::upsert_value(conn, KEY_DELEGATION_ENABLED, &clamped.enabled.to_string())
        .await
        .map_err(AppCommandError::from)?;
    app_metadata_service::upsert_value(
        conn,
        KEY_DELEGATION_DEPTH,
        &clamped.depth_limit.to_string(),
    )
    .await
    .map_err(AppCommandError::from)?;
    app_metadata_service::upsert_value(
        conn,
        KEY_DELEGATION_COMPLETED_CACHE_MB,
        &clamped.completed_cache_max_mb.to_string(),
    )
    .await
    .map_err(AppCommandError::from)?;
    // Whole-blob replace semantics: save mirrors what the UI sent, an agent
    // it left out losing its account too. Empty map serializes to "{}" —
    // still write it so a user can clear all overrides back to the agent
    // defaults.
    let agent_defaults_json = serde_json::to_string(&clamped.agent_defaults).map_err(|e| {
        AppCommandError::configuration_invalid(format!("serialize agent_defaults: {e}"))
    })?;
    app_metadata_service::upsert_value(conn, KEY_DELEGATION_AGENT_DEFAULTS, &agent_defaults_json)
        .await
        .map_err(AppCommandError::from)?;
    broker
        .set_config(clamped.clone().into_broker_config())
        .await;
    emit_event(emitter, DELEGATION_SETTINGS_CHANGED_EVENT, &clamped);
    Ok(clamped)
}

// -------- Tauri commands -----------------------------------------------------

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn get_delegation_settings(
    #[cfg(feature = "tauri-runtime")] db: tauri::State<'_, crate::db::AppDatabase>,
) -> Result<DelegationSettings, AppCommandError> {
    #[cfg(feature = "tauri-runtime")]
    {
        Ok(load_delegation_settings(&db.conn).await)
    }
    #[cfg(not(feature = "tauri-runtime"))]
    {
        // Server mode reaches this via the web handler, not this command.
        Err(AppCommandError::configuration_invalid("tauri-only command"))
    }
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn set_delegation_settings(
    #[cfg(feature = "tauri-runtime")] app: tauri::AppHandle,
    #[cfg(feature = "tauri-runtime")] db: tauri::State<'_, crate::db::AppDatabase>,
    #[cfg(feature = "tauri-runtime")] broker: tauri::State<'_, Arc<DelegationBroker>>,
    settings: DelegationSettings,
) -> Result<DelegationSettings, AppCommandError> {
    #[cfg(feature = "tauri-runtime")]
    {
        // `app.emit` fans out to every window, so the status-bar popover's
        // switch converges with this save.
        let emitter = EventEmitter::from_app(&app);
        set_delegation_settings_core(&db.conn, broker.inner(), &emitter, settings).await
    }
    #[cfg(not(feature = "tauri-runtime"))]
    {
        let _ = settings;
        Err(AppCommandError::configuration_invalid("tauri-only command"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::delegation::broker::{ConversationDepthLookup, DelegationBroker};
    use crate::acp::delegation::spawner::{mock::MockSpawner, ConnectionSpawner};
    use crate::acp::delegation::types::{AgentDelegationDefaults, DelegationError};
    use async_trait::async_trait;

    struct EmptyLookup;
    #[async_trait]
    impl ConversationDepthLookup for EmptyLookup {
        async fn parent_of(&self, _id: i32) -> Result<Option<i32>, DelegationError> {
            Ok(None)
        }
    }

    fn make_broker() -> DelegationBroker {
        DelegationBroker::new(
            Arc::new(MockSpawner::new()) as Arc<dyn ConnectionSpawner>,
            Arc::new(EmptyLookup) as Arc<dyn ConversationDepthLookup>,
        )
    }

    #[test]
    fn settings_clamp_to_safe_range() {
        let s = DelegationSettings {
            enabled: true,
            depth_limit: 99,
            ..DelegationSettings::default()
        }
        .clamped();
        assert_eq!(s.depth_limit, DEPTH_MAX);
    }

    #[tokio::test]
    async fn load_returns_defaults_when_unset() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let settings = load_delegation_settings(&db.conn).await;
        assert!(!settings.enabled);
        assert_eq!(settings.depth_limit, 1);
    }

    #[tokio::test]
    async fn set_then_load_round_trip_and_broker_applied() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let broker = make_broker();
        let desired = DelegationSettings {
            enabled: false,
            depth_limit: 3,
            ..DelegationSettings::default()
        };
        let saved = set_delegation_settings_core(&db.conn, &broker, &EventEmitter::Noop, desired)
            .await
            .unwrap();
        assert!(!saved.enabled);
        assert_eq!(saved.depth_limit, 3);

        let loaded = load_delegation_settings(&db.conn).await;
        assert_eq!(loaded.enabled, saved.enabled);
        assert_eq!(loaded.depth_limit, saved.depth_limit);

        let cfg = broker.config_snapshot().await;
        assert!(!cfg.enabled);
        assert_eq!(cfg.depth_limit, 3);
    }

    #[tokio::test]
    async fn agent_defaults_round_trip_through_db_and_broker() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let broker = make_broker();

        let mut claude_cfg = BTreeMap::new();
        claude_cfg.insert("model".into(), "claude-sonnet-4-5".into());
        let mut agent_defaults: BTreeMap<AgentType, DelegationAgentDefaults> = BTreeMap::new();
        agent_defaults.insert(
            AgentType::ClaudeCode,
            AgentDelegationDefaults {
                mode_id: Some("auto".into()),
                config_values: claude_cfg.clone(),
            }
            .into(),
        );

        let desired = DelegationSettings {
            enabled: true,
            depth_limit: 4,
            agent_defaults: agent_defaults.clone(),
            ..DelegationSettings::default()
        };
        let saved = set_delegation_settings_core(&db.conn, &broker, &EventEmitter::Noop, desired)
            .await
            .unwrap();
        assert_eq!(saved.agent_defaults, agent_defaults);

        // Re-read from DB — the JSON blob should round-trip identically.
        let loaded = load_delegation_settings(&db.conn).await;
        assert_eq!(loaded.agent_defaults, agent_defaults);

        // Broker should have the same map applied.
        let cfg = broker.config_snapshot().await;
        let entry = cfg.agent_defaults.get(&AgentType::ClaudeCode).unwrap();
        assert_eq!(entry.options.mode_id.as_deref(), Some("auto"));
        assert_eq!(entry.options.config_values, claude_cfg);
    }

    fn account(raw: &str) -> codeg_protocol::agent::AgentInstanceId {
        raw.parse().expect("a valid instance id")
    }

    /// Settings whose only defaults are codex's: this mode, on this account.
    fn codex_on(mode: Option<&str>, agent_instance: Option<&str>) -> DelegationSettings {
        DelegationSettings {
            agent_defaults: BTreeMap::from([(
                AgentType::Codex,
                DelegationAgentDefaults {
                    agent_instance: agent_instance.map(account),
                    options: AgentDelegationDefaults {
                        mode_id: mode.map(str::to_owned),
                        config_values: BTreeMap::new(),
                    },
                },
            )]),
            ..DelegationSettings::default()
        }
    }

    /// An account is saved as every other pick is: kept while left out, reset
    /// by the bare kind, gone with its entry; another agent's is refused.
    #[tokio::test]
    async fn an_agents_default_account_is_kept_until_reset() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let broker = make_broker();
        let emitter = EventEmitter::Noop;
        let save = |settings: DelegationSettings| {
            set_delegation_settings_core(&db.conn, &broker, &emitter, settings)
        };
        let codex = AgentType::Codex;

        // An account alone is a default worth keeping.
        let saved = save(codex_on(None, Some("codex@work"))).await.unwrap();
        assert_eq!(saved.agent_defaults[&codex].agent_instance, Some(account("codex@work")));
        let applied = broker.config_snapshot().await;
        assert_eq!(applied.agent_defaults, saved.agent_defaults);

        // An option edit that leaves the account out.
        let saved = save(codex_on(Some("auto"), None)).await.unwrap();
        assert_eq!(saved.agent_defaults[&codex].agent_instance, Some(account("codex@work")));
        assert_eq!(saved.agent_defaults[&codex].options.mode_id.as_deref(), Some("auto"));

        // Another agent's account: refused, nothing written.
        assert!(save(codex_on(Some("auto"), Some("claude_code@work"))).await.is_err());
        let loaded = load_delegation_settings(&db.conn).await;
        assert_eq!(loaded.agent_defaults, saved.agent_defaults);

        // The bare kind: back on the default account, options kept.
        let saved = save(codex_on(Some("auto"), Some("codex"))).await.unwrap();
        assert_eq!(saved.agent_defaults[&codex].agent_instance, None);
        assert_eq!(saved.agent_defaults[&codex].options.mode_id.as_deref(), Some("auto"));

        // An entry left out goes whole, its account included.
        save(codex_on(None, Some("codex@work"))).await.unwrap();
        save(DelegationSettings::default()).await.unwrap();
        assert!(load_delegation_settings(&db.conn).await.agent_defaults.is_empty());
    }

    /// A snapshot carries no account, and one applied here leaves the accounts
    /// picked here.
    #[test]
    fn a_config_snapshot_carries_no_account() {
        let stored = r#"{"codex":{"agent_instance":"codex@work","mode_id":"auto"},"pi":{"agent_instance":"pi@two"}}"#;
        assert_eq!(agent_defaults_without_accounts(stored), r#"{"codex":{"mode_id":"auto"}}"#);
        assert_eq!(agent_defaults_without_accounts("not json"), "not json");

        let applied = agent_defaults_on_local_accounts(
            r#"{"codex":{"mode_id":"plan"},"grok":{"agent_instance":"grok@theirs","mode_id":"yolo"}}"#,
            Some(stored),
        );
        let applied: BTreeMap<AgentType, DelegationAgentDefaults> =
            serde_json::from_str(&applied).unwrap();
        let codex = &applied[&AgentType::Codex];
        assert_eq!(codex.agent_instance, Some(account("codex@work")));
        assert_eq!(codex.options.mode_id.as_deref(), Some("plan"));
        assert_eq!(applied[&AgentType::Pi].agent_instance, Some(account("pi@two")));
        assert_eq!(applied[&AgentType::Grok].agent_instance, None);
        assert_eq!(
            agent_defaults_on_local_accounts(r#"{"codex":{"mode_id":"plan"}}"#, None),
            r#"{"codex":{"mode_id":"plan"}}"#
        );
    }

    #[tokio::test]
    async fn clamped_drops_empty_agent_defaults_entries() {
        // Empty entries (no mode, no config_values) should be filtered out so
        // the persisted JSON stays compact.
        let mut agent_defaults: BTreeMap<AgentType, DelegationAgentDefaults> = BTreeMap::new();
        agent_defaults.insert(AgentType::ClaudeCode, DelegationAgentDefaults::default());
        agent_defaults.insert(
            AgentType::Codex,
            AgentDelegationDefaults {
                mode_id: Some("auto".into()),
                config_values: BTreeMap::new(),
            }
            .into(),
        );
        let s = DelegationSettings {
            enabled: true,
            depth_limit: 2,
            agent_defaults,
            ..DelegationSettings::default()
        }
        .clamped();
        assert!(!s.agent_defaults.contains_key(&AgentType::ClaudeCode));
        assert!(s.agent_defaults.contains_key(&AgentType::Codex));
    }

    #[tokio::test]
    async fn set_clamps_out_of_range_values() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let broker = make_broker();
        let saved = set_delegation_settings_core(
            &db.conn,
            &broker,
            &EventEmitter::Noop,
            DelegationSettings {
                enabled: true,
                depth_limit: 999,
                ..DelegationSettings::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(saved.depth_limit, DEPTH_MAX);
    }

    #[tokio::test]
    async fn completed_cache_mb_round_trips_and_converts_to_bytes() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let broker = make_broker();
        let desired = DelegationSettings {
            enabled: true,
            depth_limit: 1,
            completed_cache_max_mb: 8,
            ..DelegationSettings::default()
        };
        let saved = set_delegation_settings_core(&db.conn, &broker, &EventEmitter::Noop, desired)
            .await
            .unwrap();
        assert_eq!(saved.completed_cache_max_mb, 8);

        // Persisted + reloaded identically.
        let loaded = load_delegation_settings(&db.conn).await;
        assert_eq!(loaded.completed_cache_max_mb, 8);

        // Broker received the MB → bytes conversion.
        let cfg = broker.config_snapshot().await;
        assert_eq!(cfg.completed_cache_cap_bytes, 8 * 1024 * 1024);
    }

    #[test]
    fn completed_cache_mb_zero_means_unlimited_and_is_not_clamped() {
        let s = DelegationSettings {
            completed_cache_max_mb: 0,
            ..DelegationSettings::default()
        }
        .clamped();
        assert_eq!(s.completed_cache_max_mb, 0);
        assert_eq!(s.into_broker_config().completed_cache_cap_bytes, 0);
    }

    #[tokio::test]
    async fn load_returns_default_completed_cache_when_unset() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let settings = load_delegation_settings(&db.conn).await;
        assert_eq!(settings.completed_cache_max_mb, DEFAULT_COMPLETED_CACHE_MB);
    }
}
