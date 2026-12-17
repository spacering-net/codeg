//! `<data>/relay.json`: the hash of a self-hosted relay's access key and the
//! public origin it was issued for (so `key rotate` can print the new link).
//! The key itself is never stored.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use codeg_relay_proto::{b64u_decode_array, b64u_encode, AccessKey};
use serde::{Deserialize, Serialize};

use crate::config::public_origin;
use crate::{unix_now, RelayError};

pub(crate) const FILE_NAME: &str = "relay.json";
const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct KeyFile {
    pub version: u32,
    /// b64u SHA-256 of the whole `crk_…` key.
    pub key_hash: String,
    /// Normalized public origin the key's link points at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_origin: Option<String>,
    #[serde(default)]
    pub created_at: i64,
}

impl KeyFile {
    fn new(key: &AccessKey, origin: &str) -> KeyFile {
        KeyFile {
            version: VERSION,
            key_hash: b64u_encode(key.hash()),
            public_origin: Some(origin.to_owned()),
            created_at: unix_now(),
        }
    }

    pub fn hash(&self) -> Result<[u8; 32], RelayError> {
        b64u_decode_array::<32>(&self.key_hash)
            .map_err(|_| RelayError::KeyFile("keyHash is not a b64u SHA-256".into()))
    }
}

pub(crate) fn path(dir: &Path) -> PathBuf {
    dir.join(FILE_NAME)
}

fn io_error(path: &Path, source: std::io::Error) -> RelayError {
    RelayError::Io {
        path: path.to_owned(),
        source,
    }
}

/// Reads `relay.json`; `None` when it does not exist.
pub(crate) fn load(dir: &Path) -> Result<Option<KeyFile>, RelayError> {
    let file = path(dir);
    let bytes = match std::fs::read(&file) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_error(&file, e)),
    };
    parse(&bytes).map(Some)
}

pub(crate) fn parse(bytes: &[u8]) -> Result<KeyFile, RelayError> {
    let parsed: KeyFile =
        serde_json::from_slice(bytes).map_err(|e| RelayError::KeyFile(e.to_string()))?;
    if parsed.version != VERSION {
        return Err(RelayError::KeyFile(format!(
            "unsupported version {}",
            parsed.version
        )));
    }
    parsed.hash()?;
    Ok(parsed)
}

/// Writes `relay.json` atomically, readable by the owner only on Unix.
pub(crate) fn store(dir: &Path, contents: &KeyFile) -> Result<(), RelayError> {
    let mut json =
        serde_json::to_vec_pretty(contents).map_err(|e| RelayError::KeyFile(e.to_string()))?;
    json.push(b'\n');
    write_private(dir, FILE_NAME, &json)
}

/// Writes `<dir>/<name>` atomically (a temporary file renamed over it),
/// readable by the owner only on Unix. Also used for the cached JWKS and
/// region catalog.
pub(crate) fn write_private(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), RelayError> {
    std::fs::create_dir_all(dir).map_err(|e| io_error(dir, e))?;
    let file = dir.join(name);
    let tmp = dir.join(format!("{name}.tmp"));
    // A leftover from an interrupted write may carry other permissions;
    // `mode` below only applies to newly created files.
    let _ = std::fs::remove_file(&tmp);

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut handle = options.open(&tmp).map_err(|e| io_error(&tmp, e))?;
    handle.write_all(bytes).map_err(|e| io_error(&tmp, e))?;
    handle.sync_all().map_err(|e| io_error(&tmp, e))?;
    drop(handle);
    std::fs::rename(&tmp, &file).map_err(|e| io_error(&file, e))?;
    Ok(())
}

/// Reads `<dir>/<name>`; `None` when it does not exist or cannot be read
/// (logged by the caller's context: these are caches, never fatal).
pub(crate) fn read_cached(dir: &Path, name: &str) -> Option<Vec<u8>> {
    let file = dir.join(name);
    match std::fs::read(&file) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            tracing::warn!(
                target: "codeg_relay::keyfile",
                path = %file.display(),
                %error,
                "cannot read a cached file; ignoring it"
            );
            None
        }
    }
}

/// Narrows the permissions of an existing `relay.json` to the owner (an
/// operator may have copied it around).
#[cfg(unix)]
fn tighten_permissions(file: &Path) -> Result<(), RelayError> {
    use std::os::unix::fs::PermissionsExt as _;
    let meta = std::fs::metadata(file).map_err(|e| io_error(file, e))?;
    if meta.permissions().mode() & 0o077 != 0 {
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| io_error(file, e))?;
    }
    Ok(())
}

/// Loads the stored key hash, creating a new key on first start. Returns
/// the hash and, when a key was just created, the key (whose link the
/// caller prints exactly once).
pub(crate) fn load_or_create(
    dir: &Path,
    origin: &str,
) -> Result<([u8; 32], Option<AccessKey>), RelayError> {
    match load(dir)? {
        Some(mut existing) => {
            #[cfg(unix)]
            tighten_permissions(&path(dir))?;
            let hash = existing.hash()?;
            if existing.public_origin.as_deref() != Some(origin) {
                // Keep the stored origin current so `key rotate` prints a
                // link for the address the relay is actually served at.
                existing.public_origin = Some(origin.to_owned());
                store(dir, &existing)?;
            }
            Ok((hash, None))
        }
        None => {
            let key = AccessKey::generate();
            store(dir, &KeyFile::new(&key, origin))?;
            Ok((key.hash(), Some(key)))
        }
    }
}

/// `codeg-relay key rotate`: replaces the access key in `<data_dir>/relay.json`
/// and returns the new link. A running relay notices the change within
/// [`crate::Tuning::key_file_poll`] and disconnects Hosts that used the old
/// key. `public_url` overrides the origin stored in the file.
pub fn rotate_access_key(data_dir: &Path, public_url: Option<&str>) -> Result<String, RelayError> {
    let existing = load(data_dir)?;
    let origin = match public_url {
        Some(url) => public_origin(url)?,
        None => existing
            .as_ref()
            .and_then(|file| file.public_origin.clone())
            .ok_or(RelayError::NoPublicUrl)?,
    };
    let key = AccessKey::generate();
    store(data_dir, &KeyFile::new(&key, &origin))?;
    Ok(key.relay_link(&origin))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_then_load_keeps_the_hash() {
        let dir = tempfile::tempdir().unwrap();
        let (hash, created) = load_or_create(dir.path(), "https://relay.example.com").unwrap();
        let key = created.expect("first start creates a key");
        assert!(key.matches_hash(&hash));
        let (again, created) = load_or_create(dir.path(), "https://relay.example.com").unwrap();
        assert!(created.is_none());
        assert_eq!(again, hash);
        let stored = load(dir.path()).unwrap().unwrap();
        assert_eq!(
            stored.public_origin.as_deref(),
            Some("https://relay.example.com")
        );
        let text = std::fs::read_to_string(path(dir.path())).unwrap();
        assert!(!text.contains("crk_"));
    }

    #[cfg(unix)]
    #[test]
    fn file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        load_or_create(dir.path(), "https://relay.example.com").unwrap();
        let mode = std::fs::metadata(path(dir.path()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn cached_files_are_owner_only_and_replaced_whole() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_cached(dir.path(), "jwks.json"), None);
        write_private(dir.path(), "jwks.json", b"first").unwrap();
        write_private(dir.path(), "jwks.json", b"second").unwrap();
        assert_eq!(
            read_cached(dir.path(), "jwks.json").as_deref(),
            Some(&b"second"[..])
        );
        let mode = std::fs::metadata(dir.path().join("jwks.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(!dir.path().join("jwks.json.tmp").exists());
    }

    #[test]
    fn rotate_uses_the_stored_origin() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            rotate_access_key(dir.path(), None),
            Err(RelayError::NoPublicUrl)
        ));
        let (old_hash, _) = load_or_create(dir.path(), "https://relay.example.com").unwrap();
        let link = rotate_access_key(dir.path(), None).unwrap();
        let (origin, key) = AccessKey::parse_relay_link(&link).unwrap();
        assert_eq!(origin, "https://relay.example.com");
        let stored = load(dir.path()).unwrap().unwrap();
        assert!(key.matches_hash(&stored.hash().unwrap()));
        assert_ne!(stored.hash().unwrap(), old_hash);

        let link = rotate_access_key(dir.path(), Some("https://other.example.com")).unwrap();
        assert!(link.starts_with("https://other.example.com/#key=crk_"));
    }

    #[test]
    fn origin_change_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        load_or_create(dir.path(), "https://a.example.com").unwrap();
        load_or_create(dir.path(), "https://b.example.com").unwrap();
        let stored = load(dir.path()).unwrap().unwrap();
        assert_eq!(
            stored.public_origin.as_deref(),
            Some("https://b.example.com")
        );
    }
}
