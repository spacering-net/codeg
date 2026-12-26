//! Install and uninstall of the native CLIs, and what their install log says.

use std::sync::Arc;

use codeg_protocol::agent::{BinaryOrigin, BinarySource};

use super::*;
use crate::agents::manifest::{ManifestStore, PINNED_KEYS};
use crate::readiness::{ReadinessService, UsedCopy};
use crate::runtime_store::{Cli, InstallPhase};
use crate::web::event_bridge::WebEventBroadcaster;

fn copy(origin: BinaryOrigin, version: Option<&str>) -> UsedCopy {
    UsedCopy {
        program: PathBuf::from("/opt/fake/bin/codex"),
        version: version.map(str::to_owned),
        source: BinarySource { origin, path: None },
        extra_env: Vec::new(),
    }
}

/// A service that finds and installs nothing.
async fn inert(dir: &Path) -> (Arc<ReadinessService>, AppDatabase) {
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let manifest = ManifestStore::load(dir.join("agent-compat-manifest.json"), PINNED_KEYS);
    (ReadinessService::inert(&db, dir, &manifest), db)
}

#[test]
fn the_log_says_when_launches_keep_the_users_copy() {
    let note = own_copy_note("Codex CLI", Some(&copy(BinaryOrigin::Mine, Some("0.160.1"))))
        .expect("the user's copy goes first");
    assert!(note.contains("/opt/fake/bin/codex (v0.160.1)"), "{note}");
    let unknown = own_copy_note("Codex CLI", Some(&copy(BinaryOrigin::Mine, None))).unwrap();
    assert!(!unknown.contains("(v"), "{unknown}");
    assert_eq!(
        own_copy_note("Codex CLI", Some(&copy(BinaryOrigin::Codeg, Some("0.160.1")))),
        None
    );
    assert_eq!(own_copy_note("Codex CLI", None), None);
}

#[test]
fn a_download_is_logged_at_every_tenth() {
    let broadcaster = Arc::new(WebEventBroadcaster::new());
    let mut events = broadcaster.subscribe();
    let log = phase_logger("task-1", &EventEmitter::test_web_only(broadcaster));
    log(InstallPhase::Resolving);
    for done in 0..=100 {
        log(InstallPhase::Downloading {
            done,
            total: Some(100),
        });
    }
    log(InstallPhase::Verifying);
    let mut lines = Vec::new();
    while let Ok(event) = events.try_recv() {
        assert_eq!(event.channel, AGENT_INSTALL_EVENT);
        assert_eq!(event.payload["task_id"], "task-1");
        assert_eq!(event.payload["kind"], "log");
        lines.push(event.payload["payload"].as_str().unwrap().to_owned());
    }
    assert_eq!(lines.len(), 13, "{lines:?}");
    assert_eq!(lines[1], "Downloading... 0%");
    assert_eq!(lines[11], "Downloading... 100%");
    // A size the server does not name says no percentage.
    assert_eq!(
        phase_line(InstallPhase::Downloading {
            done: 5,
            total: None
        }),
        "Downloading..."
    );
    assert_eq!(
        phase_line(InstallPhase::Retrying {
            done: 5,
            total: None
        }),
        "Connection lost, trying again..."
    );
}

/// The settings page waits on the install command: an install the user
/// stopped is told apart from one that failed.
#[test]
fn a_cancelled_install_is_told_apart() {
    let cancelled = AcpError::protocol(crate::readiness::ReadinessError::Cancelled.to_string());
    assert!(was_cancelled(&cancelled));
    // What `isInstallCancelled` in `src/lib/agent-install-error.ts` reads.
    assert!(cancelled.to_string().ends_with("the install was cancelled"));
    assert!(!was_cancelled(&AcpError::protocol("download failed".to_owned())));
}

#[tokio::test]
async fn a_version_that_is_not_one_is_refused_before_the_install() {
    let dir = tempfile::tempdir().unwrap();
    let (service, db) = inert(dir.path()).await;
    let install = |version: Option<&'static str>| {
        let (service, db) = (&service, &db);
        async move {
            install_native_cli(service, Cli::Codex, version, "t", db, &EventEmitter::Noop)
                .await
                .unwrap_err()
                .to_string()
        }
    };
    assert!(install(Some("latest"))
        .await
        .contains("invalid custom version: latest"));
    // A blank one is the tested version: the install itself is reached.
    assert!(!install(Some(" ")).await.contains("invalid custom version"));
}

/// Before readiness runs, the recorded version shows and nothing is claimed
/// to be missing.
#[tokio::test]
async fn before_readiness_the_recorded_version_shows() {
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let codex = AgentType::Codex;
    agent_setting_service::ensure_defaults(
        &db.conn,
        &[agent_setting_service::AgentDefaultInput {
            agent_type: codex,
            registry_id: registry::registry_id_for(codex).to_string(),
            default_sort_order: 0,
        }],
    )
    .await
    .unwrap();
    agent_setting_service::set_installed_version(&db.conn, codex, Some("0.160.1".to_string()))
        .await
        .unwrap();
    let status = acp_get_agent_status_core(codex, &db).await.unwrap();
    assert_eq!(status.installed_version.as_deref(), Some("0.160.1"));
    assert!(!status.is_acp_adapter);
    let meta = registry::get_agent_meta(codex);
    assert_eq!(
        recommended_version(&meta).as_deref(),
        meta.registry_version()
    );
    assert!(meta.supports_custom_version());
}
