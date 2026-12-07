//! The installer's side of backup and restore (extensions plan §10.3
//! "备份与恢复", §11.4.1 "备份接口"; plan deltas D26, D35). Stream I0.
//!
//! [`ExtensionsBackupStore`] implements `codeg_extension::install::ExtensionsBackup`
//! for stream BK. It needs only the layout and the secret backend: BK builds
//! it in the startup path before the database opens. Everything is
//! synchronous.
//!
//! - `lock_blocking` wraps a [`super::store::StoreGuard`] in the contract's
//!   `ExtensionsLockGuard`; BK holds it from listing the snapshot to the last
//!   move of its journaled swap. Lock order with the other Harness locks:
//!   plugins → skills → extensions (D35).
//! - `snapshot_manifest` lists `records.json`, the revision directory each
//!   record names (current and `previous`), every installed extension's
//!   `data/<id>/` (secret files marked `private`) and `settings/<id>/`;
//!   never `.staging/`, `.trash/`, `data/dev/`, `settings/dev/`, `agents/`,
//!   nor the secret key index (it lives outside the root). An unreadable or
//!   newer-format `records.json` lists nothing (`Unreadable`). The index
//!   list is in the database (D41), not here.
//! - `replay_cleanup` takes the lock itself and runs
//!   `secrets_index::replay_all`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use codeg_extension::ids::InstanceId;
use codeg_extension::install::{
    BackupError, CleanupReplay, ExtensionsBackup, ExtensionsLockGuard, SnapshotEntry,
    SnapshotEntryKind, SnapshotManifest,
};
use codeg_extension::layout::{
    ExtensionsLayout, DATA_DIR_NAME, INSTALLS_DIR_NAME, RECORDS_FILE_NAME, SETTINGS_DIR_NAME,
};

use super::secrets_index::{self, SecretBackend};
use super::store;
use super::InstallError;

/// A backup error from an installer error.
fn backup_error(error: InstallError) -> BackupError {
    match error {
        InstallError::Busy { .. } => BackupError::Busy,
        InstallError::Io { path, error } => BackupError::Io {
            path,
            source: error,
        },
        InstallError::Ext(inner) => BackupError::Ext(inner),
        other => BackupError::Unreadable {
            message: other.to_string(),
        },
    }
}

/// The installer's backup interface, over one extensions root.
pub struct ExtensionsBackupStore {
    /// The extensions root and the files beside it.
    pub layout: ExtensionsLayout,
    /// Where secret values live (the cleanup replay deletes from it).
    pub secrets: Arc<dyn SecretBackend>,
}

impl ExtensionsBackupStore {
    /// The backup interface of `layout`.
    pub fn new(layout: ExtensionsLayout, secrets: Arc<dyn SecretBackend>) -> Self {
        Self { layout, secrets }
    }
}

impl ExtensionsBackup for ExtensionsBackupStore {
    fn extensions_root(&self) -> PathBuf {
        self.layout.root().to_path_buf()
    }

    fn lock_blocking(&self, wait: Duration) -> Result<ExtensionsLockGuard, BackupError> {
        store::lock_blocking(&self.layout, wait)
            .map(ExtensionsLockGuard::new)
            .map_err(backup_error)
    }

    fn snapshot_manifest(
        &self,
        guard: &ExtensionsLockGuard,
    ) -> Result<SnapshotManifest, BackupError> {
        let _ = guard;
        let records = store::load_records_blocking(&self.layout).map_err(|error| {
            BackupError::Unreadable {
                message: error.to_string(),
            }
        })?;
        if records.is_newer_format() {
            return Err(BackupError::Unreadable {
                message: "the records were written by a newer Codeg".to_owned(),
            });
        }
        let root = self.layout.root();
        let mut entries = Vec::new();
        if root.join(RECORDS_FILE_NAME).is_file() {
            entries.push(SnapshotEntry {
                path: RECORDS_FILE_NAME.to_owned(),
                kind: SnapshotEntryKind::File,
                private: false,
            });
        }
        let directory = |path: String, private: bool| SnapshotEntry {
            path,
            kind: SnapshotEntryKind::Directory,
            private,
        };
        for (id, record) in &records.extensions {
            let mut revisions = vec![record.content_sha256.clone()];
            if let Some(previous) = &record.previous {
                if previous.content_sha256 != record.content_sha256 {
                    revisions.push(previous.content_sha256.clone());
                }
            }
            for revision in revisions {
                if self.layout.revision_dir(id, &revision).is_dir() {
                    entries.push(directory(
                        format!("{INSTALLS_DIR_NAME}/{id}/{}", revision.as_str()),
                        false,
                    ));
                }
            }
            let instance = InstanceId::installed(id.clone());
            if self.layout.data_dir(&instance).is_dir() {
                // It may hold the secret files of server mode
                // (`settings-secrets.json`, `secrets.json`): restored
                // owner-only, the directory with them (D26).
                entries.push(directory(format!("{DATA_DIR_NAME}/{id}"), true));
            }
            if self.layout.settings_dir(&instance).is_dir() {
                entries.push(directory(format!("{SETTINGS_DIR_NAME}/{id}"), false));
            }
        }
        Ok(SnapshotManifest {
            root: root.to_path_buf(),
            entries,
        })
    }

    fn replay_cleanup(&self) -> Result<CleanupReplay, BackupError> {
        let guard =
            store::lock_blocking(&self.layout, store::STARTUP_LOCK_WAIT).map_err(backup_error)?;
        secrets_index::replay_all(&self.layout, &guard, self.secrets.as_ref()).map_err(backup_error)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use codeg_extension::install::StopIntent;
    use codeg_extension::settings::{SecretStore, SecretValue, SettingKey};
    use codeg_extension::testing::install::{minimal_manifest_json, write_package};
    use serde_json::json;

    use super::super::secrets_index::{MemorySecrets, SecretBackendError};
    use super::super::transition::test_kit::{id, instance, Kit};
    use super::*;

    fn paths(manifest: &SnapshotManifest) -> Vec<String> {
        manifest
            .entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect()
    }

    /// A store that cannot delete the secrets of one instance.
    struct Picky {
        inner: MemorySecrets,
        stuck: InstanceId,
    }

    impl SecretBackend for Picky {
        fn get(
            &self,
            instance: &InstanceId,
            store: SecretStore,
            key: &SettingKey,
        ) -> Result<Option<SecretValue>, SecretBackendError> {
            self.inner.get(instance, store, key)
        }

        fn set(
            &self,
            instance: &InstanceId,
            store: SecretStore,
            key: &SettingKey,
            value: &SecretValue,
        ) -> Result<(), SecretBackendError> {
            self.inner.set(instance, store, key, value)
        }

        fn delete(
            &self,
            instance: &InstanceId,
            store: SecretStore,
            key: &SettingKey,
        ) -> Result<(), SecretBackendError> {
            if *instance == self.stuck {
                return Err(SecretBackendError::Unavailable {
                    message: "locked".to_owned(),
                });
            }
            self.inner.delete(instance, store, key)
        }
    }

    #[tokio::test]
    async fn backup_snapshot_lists_records_revisions_data_and_settings_only() {
        let kit = Kit::new().await;
        let (spec, dir) = kit
            .install_manifest("alpha", &minimal_manifest_json("acme.alpha"), &[])
            .await;
        let mut next = minimal_manifest_json("acme.alpha");
        next["version"] = json!("1.1.0");
        write_package(&dir, &next, &[]).expect("v2");
        kit.install(spec).await;
        kit.install_manifest("beta", &minimal_manifest_json("acme.beta"), &[])
            .await;
        let alpha = kit.record("acme.alpha");
        let beta = kit.record("acme.beta");
        let layout = kit.layout().clone();
        for raw in ["acme.alpha", "acme.beta", "dev:acme.alpha"] {
            let data = layout.data_dir(&instance(raw));
            fs::create_dir_all(&data).expect("data");
            fs::write(data.join("f"), b"x").expect("file");
        }
        fs::create_dir_all(layout.settings_dir(&instance("acme.alpha"))).expect("settings");
        fs::create_dir_all(layout.staging_dir("op")).expect("staging");
        fs::create_dir_all(layout.trash_dir().join("x")).expect("trash");

        let backup = kit.installer.backup();
        let guard = backup.lock_blocking(Duration::from_secs(5)).expect("lock");
        let manifest = backup.snapshot_manifest(&guard).expect("manifest");
        drop(guard);
        let previous = alpha.previous.expect("previous").content_sha256;
        let mut expected = vec![
            "records.json".to_owned(),
            format!("installs/acme.alpha/{}", alpha.content_sha256.as_str()),
            format!("installs/acme.alpha/{}", previous.as_str()),
            "data/acme.alpha".to_owned(),
            "settings/acme.alpha".to_owned(),
            format!("installs/acme.beta/{}", beta.content_sha256.as_str()),
            "data/acme.beta".to_owned(),
        ];
        let mut listed = paths(&manifest);
        expected.sort();
        listed.sort();
        assert_eq!(listed, expected);
        assert!(manifest
            .entries
            .iter()
            .filter(|entry| entry.path.starts_with("data/"))
            .all(|entry| entry.private));
        assert_eq!(manifest.root, layout.root());
        assert_eq!(backup.extensions_root(), layout.root());
    }

    #[test]
    fn backup_snapshot_refuses_unreadable_records() {
        for contents in [&b"{ broken"[..], &br#"{"format":9,"extensions":{}}"#[..]] {
            let dir = tempfile::tempdir().expect("tempdir");
            let layout = ExtensionsLayout::new(dir.path().join("extensions"));
            fs::create_dir_all(layout.root()).expect("root");
            fs::write(layout.records_file(), contents).expect("records");
            let backup = ExtensionsBackupStore::new(layout, Arc::new(MemorySecrets::default()));
            let guard = backup.lock_blocking(Duration::from_secs(5)).expect("lock");
            assert!(matches!(
                backup.snapshot_manifest(&guard),
                Err(BackupError::Unreadable { .. })
            ));
        }
    }

    #[tokio::test]
    async fn backup_lock_blocking_waits_and_times_out() {
        let dir = tempfile::tempdir().expect("tempdir");
        let layout = ExtensionsLayout::new(dir.path().join("extensions"));
        let backup = ExtensionsBackupStore::new(layout.clone(), Arc::new(MemorySecrets::default()));
        let held = store::lock(&layout, Duration::from_secs(1))
            .await
            .expect("the installer holds it");
        assert!(matches!(
            backup.lock_blocking(Duration::from_millis(50)),
            Err(BackupError::Busy)
        ));
        drop(held);
        let guard = backup
            .lock_blocking(Duration::from_secs(1))
            .expect("free again");
        drop(guard);
        store::lock(&layout, Duration::from_secs(1))
            .await
            .expect("released by the drop");
    }

    #[test]
    fn backup_replay_cleanup_takes_the_lock_and_reports_failures() {
        let dir = tempfile::tempdir().expect("tempdir");
        let layout = ExtensionsLayout::new(dir.path().join("extensions"));
        let done = instance("acme.done");
        let stuck = instance("acme.stuck");
        let picky = Arc::new(Picky {
            inner: MemorySecrets::default(),
            stuck: stuck.clone(),
        });
        let token = SettingKey::new("token").expect("key");
        {
            let guard = store::lock_blocking(&layout, Duration::from_secs(5)).expect("lock");
            for owner in [&done, &stuck] {
                secrets_index::record_key(&layout, &guard, owner, SecretStore::Settings, &token)
                    .expect("key");
                picky
                    .set(owner, SecretStore::Settings, &token, &SecretValue::new("v"))
                    .expect("value");
                secrets_index::begin_cleanup(&layout, &guard, owner).expect("pending");
            }
        }
        let backup = ExtensionsBackupStore::new(layout.clone(), picky.clone());
        let replay = backup.replay_cleanup().expect("replay");
        assert_eq!(replay.cleaned, [done]);
        assert_eq!(replay.failed.len(), 1);
        assert_eq!(replay.failed[0].instance, stuck);
        assert!(replay.blocks(&id("acme.stuck")));
        assert!(!replay.blocks(&id("acme.done")));
        // It took the lock itself and released it.
        store::lock_blocking(&layout, Duration::from_secs(1)).expect("released");
    }

    #[tokio::test]
    async fn backup_restore_then_replay_then_activate_order() {
        let kit = Kit::new().await;
        kit.install_manifest("board", &minimal_manifest_json("acme.board"), &[])
            .await;
        kit.install_manifest("other", &minimal_manifest_json("acme.other"), &[])
            .await;
        // What a restored root brings back: a record whose uninstall had
        // been decided.
        let mut records = kit.records();
        records
            .extensions
            .get_mut(&id("acme.board"))
            .expect("record")
            .stop_intent = Some(StopIntent::Uninstall { requested_at_ms: 1 });
        kit.put_records(&records);
        let board_starts = kit.starts("acme.board");
        let other_starts = kit.starts("acme.other");

        let replay = kit.installer.backup().replay_cleanup().expect("replay");
        assert!(replay.is_clean());
        let report = kit.installer.startup().await.expect("startup");
        assert_eq!(report.replayed_stops, [id("acme.board")]);
        assert!(kit.records().get(&id("acme.board")).is_none());
        assert_eq!(kit.starts("acme.board"), board_starts, "never activated");
        assert_eq!(kit.starts("acme.other"), other_starts + 1);
        kit.installer.shutdown().await;
    }
}
