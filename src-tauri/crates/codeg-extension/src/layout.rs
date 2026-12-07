//! Where everything of the extension system lives on disk (plan §3.3, §5,
//! §8.2, §10.3; `plan/deltas.md` D25).
//!
//! The root is given, never computed here: the root crate picks
//! `<data dir>/extensions` (or `<data dir>/extensions-dev` for the
//! development desktop build, whose database is separate too) and passes it
//! in. Everything else is derived from it, so no other code joins path
//! strings:
//!
//! ```text
//! <parent>/<root name>.lock                   extensions.lock: the cross-process lock
//! <parent>/extension-secret-keys<suffix>.json  the secret key index and cleanup log
//! <root>/records.json                          the install records
//! <root>/installs/<ext_id>/<contentSha256>/    an installed revision (immutable)
//! <root>/data/<ext_id>/                        an installed extension's data directory
//! <root>/data/dev/<ext_id>/                    a development link's data directory
//! <root>/settings/<ext_id>/<generation>.json   settings snapshots
//! <root>/settings/dev/<ext_id>/<generation>.json
//! <root>/agents/<ext_id>/<agent_id>/<key>/     npx / uvx prefixes and binary caches of extension agents
//! <root>/.staging/<op>/                        a download or copy before it moves in
//! <root>/.trash/                               directories on their way out
//! ```
//!
//! For the release root `<data dir>/extensions` the lock is
//! `<data dir>/extensions.lock` and the index
//! `<data dir>/extension-secret-keys.json` (plan §8.2); for
//! `<data dir>/extensions-dev` they are `extensions-dev.lock` and
//! `extension-secret-keys-dev.json`: next to the root, outside the tree a
//! restore replaces. A development link's directories never collide
//! with an installed copy's (`dev` is not a valid extension id). The
//! `dev:<id>` instance string itself is never used as a path: `:` is not
//! allowed in Windows names.

use std::path::{Path, PathBuf};

use crate::ids::{ContentSha256, ExtensionId, InstanceId};
use crate::settings::{SecretStore, SettingsGeneration};

/// The records file's name.
pub const RECORDS_FILE_NAME: &str = "records.json";

/// The installed revisions' directory.
pub const INSTALLS_DIR_NAME: &str = "installs";

/// The data directories' directory.
pub const DATA_DIR_NAME: &str = "data";

/// The settings snapshots' directory.
pub const SETTINGS_DIR_NAME: &str = "settings";

/// The extension agents' directory.
pub const AGENTS_DIR_NAME: &str = "agents";

/// Where development links keep their data and settings, under `data/` and
/// `settings/`.
pub const DEV_DIR_NAME: &str = "dev";

/// The staging directory.
pub const STAGING_DIR_NAME: &str = ".staging";

/// The trash directory.
pub const TRASH_DIR_NAME: &str = ".trash";

/// Every path of one extensions root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionsLayout {
    root: PathBuf,
    lock_file: PathBuf,
    secret_key_index: PathBuf,
}

impl ExtensionsLayout {
    /// The layout of `root`, with the lock file and the secret key index
    /// beside it, named after it: `<root name>.lock`, and
    /// `extension-secret-keys<suffix>.json` where `<suffix>` is what follows
    /// `extensions` in the root's name (`extensions` → no suffix,
    /// `extensions-dev` → `-dev`); a root named otherwise gets
    /// `<root name>.secret-keys.json`. `root` should be absolute; a root
    /// without a parent keeps the two files inside itself.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let name = root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("extensions")
            .to_owned();
        let index_name = match name.strip_prefix("extensions") {
            Some(suffix) => format!("extension-secret-keys{suffix}.json"),
            None => format!("{name}.secret-keys.json"),
        };
        let parent = root.parent().map(Path::to_path_buf);
        let (lock_file, secret_key_index) = match parent {
            Some(parent) if !parent.as_os_str().is_empty() => (
                parent.join(format!("{name}.lock")),
                parent.join(&index_name),
            ),
            _ => (root.join(format!("{name}.lock")), root.join(&index_name)),
        };
        Self {
            root,
            lock_file,
            secret_key_index,
        }
    }

    /// The layout of `root` with the lock file and index where the caller
    /// says.
    pub fn with_paths(
        root: impl Into<PathBuf>,
        lock_file: impl Into<PathBuf>,
        secret_key_index: impl Into<PathBuf>,
    ) -> Self {
        Self {
            root: root.into(),
            lock_file: lock_file.into(),
            secret_key_index: secret_key_index.into(),
        }
    }

    /// The extensions root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `extensions.lock`: held for every change of the records, the
    /// installed revisions and the secret key index.
    pub fn lock_file(&self) -> &Path {
        &self.lock_file
    }

    /// The secret key index and uninstall cleanup log
    /// ([`crate::settings::SecretKeyIndex`]); outside the root, so a restore
    /// does not replace it.
    pub fn secret_key_index_file(&self) -> &Path {
        &self.secret_key_index
    }

    /// `records.json` ([`crate::install::InstallRecords`]).
    pub fn records_file(&self) -> PathBuf {
        self.root.join(RECORDS_FILE_NAME)
    }

    /// `installs/`.
    pub fn installs_dir(&self) -> PathBuf {
        self.root.join(INSTALLS_DIR_NAME)
    }

    /// `installs/<id>/`: every revision of one extension.
    pub fn install_dir(&self, id: &ExtensionId) -> PathBuf {
        self.installs_dir().join(id.as_str())
    }

    /// `installs/<id>/<contentSha256>/`: one revision, the package root.
    pub fn revision_dir(&self, id: &ExtensionId, content: &ContentSha256) -> PathBuf {
        self.install_dir(id).join(content.as_str())
    }

    /// The instance's data directory (`CODEG_EXTENSION_DATA_DIR`):
    /// `data/<id>/` or `data/dev/<id>/`. Deleted on uninstall (installed) or
    /// kept across links (development).
    pub fn data_dir(&self, instance: &InstanceId) -> PathBuf {
        let data = self.root.join(DATA_DIR_NAME);
        match instance {
            InstanceId::Installed(id) => data.join(id.as_str()),
            InstanceId::Dev(id) => data.join(DEV_DIR_NAME).join(id.as_str()),
        }
    }

    /// Server mode: the file of one of the instance's secret stores, in its
    /// data directory (owner-only, see [`crate::platform`]).
    pub fn secrets_file(&self, instance: &InstanceId, store: SecretStore) -> PathBuf {
        self.data_dir(instance).join(store.file_name())
    }

    /// The instance's settings snapshots: `settings/<id>/` or
    /// `settings/dev/<id>/`.
    pub fn settings_dir(&self, instance: &InstanceId) -> PathBuf {
        let settings = self.root.join(SETTINGS_DIR_NAME);
        match instance {
            InstanceId::Installed(id) => settings.join(id.as_str()),
            InstanceId::Dev(id) => settings.join(DEV_DIR_NAME).join(id.as_str()),
        }
    }

    /// One settings snapshot: `<settings dir>/<generation>.json`.
    pub fn settings_snapshot_file(
        &self,
        instance: &InstanceId,
        generation: SettingsGeneration,
    ) -> PathBuf {
        self.settings_dir(instance)
            .join(format!("{}.json", generation.get()))
    }

    /// `agents/<id>/<agent_id>/`: everything prepared for one extension
    /// agent.
    pub fn agent_dir(&self, id: &ExtensionId, agent_id: &str) -> PathBuf {
        self.root
            .join(AGENTS_DIR_NAME)
            .join(id.as_str())
            .join(agent_id)
    }

    /// `agents/<id>/<agent_id>/<key>/`: one prepared npx or uvx prefix, or a
    /// binary cache keyed by its SHA-256 (keys from [`npx_prefix_key`],
    /// [`uvx_prefix_key`], or the archive's lowercase SHA-256).
    pub fn agent_prefix_dir(&self, id: &ExtensionId, agent_id: &str, key: &str) -> PathBuf {
        self.agent_dir(id, agent_id).join(key)
    }

    /// `.staging/`.
    pub fn staging_root(&self) -> PathBuf {
        self.root.join(STAGING_DIR_NAME)
    }

    /// `.staging/<op>/`: one operation's staging directory (`op` from
    /// [`new_op_id`]).
    pub fn staging_dir(&self, op: &str) -> PathBuf {
        self.staging_root().join(op)
    }

    /// `.trash/`.
    pub fn trash_dir(&self) -> PathBuf {
        self.root.join(TRASH_DIR_NAME)
    }
}

/// A fresh operation id for a staging or trash directory name: a UUID v4
/// in its simple form (32 hex digits).
pub fn new_op_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// The key of an npx prefix (plan §3.3): the SHA-256 of the canonical JSON
/// `{"cmd":…,"package":…,"version":…}` (`cmd` is `null` when not given),
/// so a different package, version or entry never shares a prefix.
pub fn npx_prefix_key(package: &str, version: &str, cmd: Option<&str>) -> String {
    prefix_key(package, version, cmd)
}

/// The key of a uvx prefix: the same construction as [`npx_prefix_key`]
/// over the Python package, its version and the console script.
pub fn uvx_prefix_key(package: &str, version: &str, cmd: Option<&str>) -> String {
    prefix_key(package, version, cmd)
}

fn prefix_key(package: &str, version: &str, cmd: Option<&str>) -> String {
    let value = serde_json::json!({
        "package": package,
        "version": version,
        "cmd": cmd,
    });
    crate::tree_hash::sha256_hex(crate::grants::canonical_json(&value).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ext(id: &str) -> ExtensionId {
        id.parse().expect("id")
    }

    #[test]
    fn layout_paths_under_the_root() {
        let layout = ExtensionsLayout::new("/data/extensions");
        assert_eq!(layout.root(), Path::new("/data/extensions"));
        assert_eq!(layout.lock_file(), Path::new("/data/extensions.lock"));
        assert_eq!(
            layout.secret_key_index_file(),
            Path::new("/data/extension-secret-keys.json")
        );
        assert_eq!(
            layout.records_file(),
            Path::new("/data/extensions/records.json")
        );
        let content = ContentSha256::new("a".repeat(64)).expect("hex");
        assert_eq!(
            layout.revision_dir(&ext("acme.board"), &content),
            Path::new("/data/extensions/installs/acme.board").join("a".repeat(64))
        );
        let installed = InstanceId::installed(ext("acme.board"));
        let dev = InstanceId::dev(ext("acme.board"));
        assert_eq!(
            layout.data_dir(&installed),
            Path::new("/data/extensions/data/acme.board")
        );
        assert_eq!(
            layout.data_dir(&dev),
            Path::new("/data/extensions/data/dev/acme.board")
        );
        assert_eq!(
            layout.secrets_file(&installed, SecretStore::Settings),
            Path::new("/data/extensions/data/acme.board/settings-secrets.json")
        );
        assert_eq!(
            layout.settings_snapshot_file(&dev, SettingsGeneration(7)),
            Path::new("/data/extensions/settings/dev/acme.board/7.json")
        );
        assert_eq!(
            layout.agent_prefix_dir(&ext("acme.board"), "helper", "k"),
            Path::new("/data/extensions/agents/acme.board/helper/k")
        );
        assert_eq!(
            layout.staging_dir("op1"),
            Path::new("/data/extensions/.staging/op1")
        );
        assert_eq!(layout.trash_dir(), Path::new("/data/extensions/.trash"));

        let dev_build = ExtensionsLayout::new("/data/extensions-dev");
        assert_eq!(
            dev_build.lock_file(),
            Path::new("/data/extensions-dev.lock")
        );
        assert_eq!(
            dev_build.secret_key_index_file(),
            Path::new("/data/extension-secret-keys-dev.json")
        );
        let other = ExtensionsLayout::new("/srv/ext-root");
        assert_eq!(
            other.secret_key_index_file(),
            Path::new("/srv/ext-root.secret-keys.json")
        );
    }

    #[test]
    fn layout_prefix_keys_are_canonical_hashes() {
        let key = npx_prefix_key("@acme/helper", "1.2.3", Some("helper"));
        let expected = crate::tree_hash::sha256_hex(
            br#"{"cmd":"helper","package":"@acme/helper","version":"1.2.3"}"#,
        );
        assert_eq!(key, expected);
        assert_ne!(key, npx_prefix_key("@acme/helper", "1.2.4", Some("helper")));
        let without_cmd = uvx_prefix_key("tool", "1.0", None);
        assert_eq!(
            without_cmd,
            crate::tree_hash::sha256_hex(br#"{"cmd":null,"package":"tool","version":"1.0"}"#)
        );
        assert_eq!(new_op_id().len(), 32);
    }
}
