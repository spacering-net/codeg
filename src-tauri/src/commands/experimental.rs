//! The settings page's "Experimental" group: switches for work that is still
//! settling. One so far, "Experimental: Extensions" (extensions plan §11.3),
//! on by default since the final end-to-end run passed (E2E-2). Turned off,
//! no extension process runs, no hook fires and every seam takes the path it
//! took before extensions existed.
//!
//! Stored in `app_metadata`, one key per switch (`"true"` / `"false"`).
//! Absent is on: only a user who turned it off has `"false"` stored. Each runtime reads it once at startup into an
//! [`ExtensionsSwitch`], the live and synchronous view the extension host
//! asks, and [`set_experimental_feature_core`] moves both together and tells
//! every client ([`EXPERIMENTAL_SETTINGS_CHANGED_EVENT`]).
//!
//! Both runtimes: the server's settings page carries the group too.

use std::sync::{Arc, LazyLock};

use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::app_error::AppCommandError;
use crate::db::service::app_metadata_service;
use crate::web::event_bridge::{emit_event, EventEmitter};

/// The `app_metadata` key of "Experimental: Extensions". Absent means on;
/// only the literal `"false"` turns it off.
pub const KEY_EXPERIMENTAL_EXTENSIONS: &str = "experimental.extensions";

/// Global side-channel announcing a change to the experimental switches, so
/// every window and every web client shows the switch as it now is. Payload:
/// [`ExperimentalSettings`].
pub const EXPERIMENTAL_SETTINGS_CHANGED_EVENT: &str = "experimental-settings://changed";

/// The experimental switches, as the settings page reads them.
///
/// Every field is `#[serde(default)]`: a switch a newer build adds reads as
/// off from an older client.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExperimentalSettings {
    /// "Experimental: Extensions".
    #[serde(default)]
    pub extensions: bool,
}

/// Which experimental switch a write moves. One switch per write, never the
/// whole group: two clients moving two different switches must not revert
/// each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExperimentalFeature {
    /// "Experimental: Extensions" (`"extensions"`).
    Extensions,
}

/// This process's live view of "Experimental: Extensions".
///
/// Built once per runtime from the stored setting ([`ExtensionsSwitch::load`])
/// before the extension host, which keeps a clone and answers
/// `ExtensionHost::is_enabled()` from it; cloning shares the one switch. Only
/// [`set_experimental_feature_core`] moves it at run time, together with the
/// stored setting.
#[derive(Clone)]
pub struct ExtensionsSwitch {
    tx: Arc<watch::Sender<bool>>,
}

impl ExtensionsSwitch {
    /// A switch at `on`. Persists nothing.
    pub fn new(on: bool) -> Self {
        let (tx, _) = watch::channel(on);
        Self { tx: Arc::new(tx) }
    }

    /// A switch at the stored setting (on unless `"false"` is stored, off
    /// when the setting cannot be read).
    /// Both startup points call this once, after the database opens and
    /// before the extension host is built.
    pub async fn load(conn: &DatabaseConnection) -> Self {
        Self::new(load_experimental_settings(conn).await.extensions)
    }

    /// Whether extensions are on right now.
    ///
    /// Synchronous and cheap: one uncontended read lock, held only to copy
    /// the value out, so it may be asked anywhere — under any lock, on the
    /// ACP dispatch loop, inside a `RevocationGate::commit` effect. Ask again
    /// each time rather than keeping the answer: the switch can move at any
    /// moment.
    pub fn is_on(&self) -> bool {
        *self.tx.borrow()
    }

    /// Runs `f` only while extensions are on, and keeps the switch from
    /// moving until it returns: `Some(f())` when on, `None` (without running
    /// `f`) when off. A [`set`](Self::set) that turns extensions off waits
    /// for `f`, so what `f` writes lands before anyone sees the switch off,
    /// never after it — for work that must not take effect once extensions
    /// are off (a late answer from an extension being written).
    ///
    /// `f` runs under the switch's read lock: keep it short and synchronous,
    /// and do not ask this switch again inside it (`is_on`, `set`,
    /// `when_on`, on this switch or a clone) — a second read can queue
    /// behind a waiting `set` and deadlock.
    pub fn when_on<R>(&self, f: impl FnOnce() -> R) -> Option<R> {
        let on = self.tx.borrow();
        if !*on {
            return None;
        }
        let result = f();
        drop(on);
        Some(result)
    }

    /// The switch's changes from now on: `changed().await` returns once per
    /// flip (a write that leaves it where it was wakes nobody), and
    /// `borrow_and_update()` reads the value it flipped to. The extension host
    /// starts and stops the extension system by following this.
    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.tx.subscribe()
    }

    /// Moves this process's switch, and only it: nothing is persisted. Returns
    /// whether the value changed. [`set_experimental_feature_core`] uses it
    /// after writing the setting; tests use it to turn extensions on.
    pub fn set(&self, on: bool) -> bool {
        self.tx.send_if_modified(|current| {
            if *current == on {
                false
            } else {
                *current = on;
                true
            }
        })
    }
}

impl Default for ExtensionsSwitch {
    /// Off: what a runtime gets before it read the setting, and every test
    /// that does not turn extensions on.
    fn default() -> Self {
        Self::new(false)
    }
}

impl std::fmt::Debug for ExtensionsSwitch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionsSwitch")
            .field("on", &self.is_on())
            .finish()
    }
}

/// Read the stored switches. Extensions are on unless the literal `"false"`
/// is stored: a missing value (nobody touched the switch) or one this build
/// cannot read is the default, on. A failed read is off — a stored opt-out
/// must not be lost to a database error. Never errors hard.
pub async fn load_experimental_settings(conn: &DatabaseConnection) -> ExperimentalSettings {
    let extensions = match app_metadata_service::get_value(conn, KEY_EXPERIMENTAL_EXTENSIONS).await
    {
        Ok(stored) => stored.as_deref() != Some("false"),
        Err(err) => {
            tracing::warn!(
                "[Extensions] reading \"Experimental: Extensions\" failed, keeping extensions off: {err}"
            );
            false
        }
    };
    ExperimentalSettings { extensions }
}

/// Serializes every write of the group: the stored value, the live switch and
/// the broadcast move together, so two quick toggles cannot leave this
/// process's switch at a value the database does not hold.
static EXPERIMENTAL_WRITE_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));

/// The switches as stored (what the settings page shows). Shared by the Tauri
/// command and the HTTP handler.
pub async fn get_experimental_settings_core(conn: &DatabaseConnection) -> ExperimentalSettings {
    load_experimental_settings(conn).await
}

/// Move one switch: store it, move this process's live view of it, and tell
/// every client. Returns the whole group as it now stands. Shared by the
/// Tauri command and the HTTP handler.
///
/// Turning extensions on or off takes effect at once: the extension host
/// follows [`ExtensionsSwitch::subscribe`]. Another runtime sharing this data
/// directory keeps its own live view until it restarts.
pub async fn set_experimental_feature_core(
    conn: &DatabaseConnection,
    switch: &ExtensionsSwitch,
    emitter: &EventEmitter,
    feature: ExperimentalFeature,
    enabled: bool,
) -> Result<ExperimentalSettings, AppCommandError> {
    let _guard = EXPERIMENTAL_WRITE_LOCK.lock().await;
    let key = match feature {
        ExperimentalFeature::Extensions => KEY_EXPERIMENTAL_EXTENSIONS,
    };
    app_metadata_service::upsert_value(conn, key, if enabled { "true" } else { "false" })
        .await
        .map_err(AppCommandError::from)?;
    // The switch just written is the value written; the others as stored.
    let mut settings = load_experimental_settings(conn).await;
    match feature {
        ExperimentalFeature::Extensions => settings.extensions = enabled,
    }
    switch.set(settings.extensions);
    emit_event(emitter, EXPERIMENTAL_SETTINGS_CHANGED_EVENT, settings);
    Ok(settings)
}

// -------- Tauri commands -----------------------------------------------------

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn get_experimental_settings(
    db: tauri::State<'_, crate::db::AppDatabase>,
) -> Result<ExperimentalSettings, AppCommandError> {
    Ok(get_experimental_settings_core(&db.conn).await)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn set_experimental_feature(
    app: tauri::AppHandle,
    db: tauri::State<'_, crate::db::AppDatabase>,
    switch: tauri::State<'_, ExtensionsSwitch>,
    feature: ExperimentalFeature,
    enabled: bool,
) -> Result<ExperimentalSettings, AppCommandError> {
    set_experimental_feature_core(
        &db.conn,
        &switch,
        &EventEmitter::from_app(&app),
        feature,
        enabled,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::web::event_bridge::WebEventBroadcaster;

    /// The in-process defaults stay off: a runtime has not read the setting
    /// yet, and a test runs extensions only when it turns them on.
    #[test]
    fn experimental_switch_is_off_until_the_setting_is_read() {
        assert!(!ExperimentalSettings::default().extensions);
        assert!(!ExtensionsSwitch::default().is_on());
    }

    /// Nobody touched the switch (a new install, or an upgrade from a build
    /// without extensions): extensions are on.
    #[tokio::test]
    async fn experimental_extensions_read_on_from_a_fresh_database() {
        let db = fresh_in_memory_db().await;
        assert!(load_experimental_settings(&db.conn).await.extensions);
        assert!(ExtensionsSwitch::load(&db.conn).await.is_on());
    }

    /// Only the literal `"false"` turns it off: a value some other build
    /// wrote that this one cannot read is the default, on.
    #[tokio::test]
    async fn experimental_extensions_stay_on_unless_false_is_stored() {
        let db = fresh_in_memory_db().await;
        app_metadata_service::upsert_value(&db.conn, KEY_EXPERIMENTAL_EXTENSIONS, "yes")
            .await
            .expect("stored");
        assert!(load_experimental_settings(&db.conn).await.extensions);
        app_metadata_service::upsert_value(&db.conn, KEY_EXPERIMENTAL_EXTENSIONS, "false")
            .await
            .expect("stored");
        assert!(!load_experimental_settings(&db.conn).await.extensions);
        assert!(!ExtensionsSwitch::load(&db.conn).await.is_on());
    }

    #[tokio::test]
    async fn experimental_set_stores_moves_the_live_switch_and_broadcasts_once() {
        let db = fresh_in_memory_db().await;
        app_metadata_service::upsert_value(&db.conn, KEY_EXPERIMENTAL_EXTENSIONS, "false")
            .await
            .expect("stored");
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut events = broadcaster.subscribe();
        let emitter = EventEmitter::test_web_only(broadcaster);
        let switch = ExtensionsSwitch::default();
        let mut changes = switch.subscribe();

        let settings = set_experimental_feature_core(
            &db.conn,
            &switch,
            &emitter,
            ExperimentalFeature::Extensions,
            true,
        )
        .await
        .expect("saved");
        assert!(settings.extensions);
        assert!(switch.is_on());
        assert!(changes.has_changed().expect("the switch is alive"));
        assert!(*changes.borrow_and_update());
        assert!(get_experimental_settings_core(&db.conn).await.extensions);
        // The next start reads it back.
        assert!(ExtensionsSwitch::load(&db.conn).await.is_on());

        let event = events.try_recv().expect("a write broadcasts");
        assert_eq!(event.channel, EXPERIMENTAL_SETTINGS_CHANGED_EVENT);
        assert_eq!(event.payload["extensions"], true);
        assert!(
            events.try_recv().is_err(),
            "exactly one broadcast per write"
        );

        let settings = set_experimental_feature_core(
            &db.conn,
            &switch,
            &emitter,
            ExperimentalFeature::Extensions,
            false,
        )
        .await
        .expect("saved");
        assert!(!settings.extensions);
        assert!(!switch.is_on());
        assert!(!get_experimental_settings_core(&db.conn).await.extensions);
        let event = events.try_recv().expect("a write broadcasts");
        assert_eq!(event.payload["extensions"], false);
    }

    /// A clone is the same switch, and a write that leaves the value where it
    /// was wakes nobody (the host would otherwise restart for nothing).
    #[test]
    fn experimental_switch_wakes_its_watchers_only_on_a_flip() {
        let switch = ExtensionsSwitch::default();
        let mut changes = switch.subscribe();
        assert!(!switch.set(false));
        assert!(!changes.has_changed().expect("the switch is alive"));
        let clone = switch.clone();
        assert!(clone.set(true));
        assert!(switch.is_on());
        assert!(changes.has_changed().expect("the switch is alive"));
        assert!(*changes.borrow_and_update());
        assert!(!switch.set(true));
        assert!(!changes.has_changed().expect("the switch is alive"));
    }

    /// Work run "while on" runs only while on, and a switch-off waits for it
    /// rather than slipping in while it runs.
    #[test]
    fn experimental_switch_runs_work_only_while_on_and_a_flip_waits_for_it() {
        let switch = ExtensionsSwitch::new(false);
        let mut ran = false;
        assert_eq!(switch.when_on(|| ran = true), None);
        assert!(!ran, "not run while off");

        assert!(switch.set(true));
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (flipped_tx, flipped_rx) = std::sync::mpsc::channel();
        let flipper = switch.clone();
        let mut flip = None;
        let written = switch.when_on(|| {
            flip = Some(std::thread::spawn(move || {
                let _ = started_tx.send(());
                flipper.set(false);
                let _ = flipped_tx.send(());
            }));
            started_rx.recv().expect("the switch-off is under way");
            // The switch-off waits for this work to end.
            assert!(
                flipped_rx
                    .recv_timeout(std::time::Duration::from_millis(100))
                    .is_err(),
                "the switch went off while the work ran"
            );
            "written"
        });
        assert_eq!(written, Some("written"));
        flip.expect("started").join().expect("the switch-off ends");
        flipped_rx.recv().expect("it went off after the work");
        assert!(!switch.is_on());
        assert_eq!(switch.when_on(|| ()), None);
    }

    /// The wire names the settings page and `api.ts` use.
    #[test]
    fn experimental_settings_wire_names_are_camel_case() {
        assert_eq!(
            serde_json::to_value(ExperimentalSettings { extensions: true }).unwrap(),
            serde_json::json!({ "extensions": true })
        );
        assert_eq!(
            serde_json::from_value::<ExperimentalSettings>(serde_json::json!({})).unwrap(),
            ExperimentalSettings::default()
        );
        assert_eq!(
            serde_json::from_value::<ExperimentalFeature>(serde_json::json!("extensions")).unwrap(),
            ExperimentalFeature::Extensions
        );
    }
}
