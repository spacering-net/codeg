#[cfg(feature = "tauri-runtime")]
const SERVICE_NAME: &str = "codeg";

fn token_key(account_id: &str) -> String {
    format!("github-token:{}", account_id)
}

fn channel_token_key(channel_id: i32) -> String {
    format!("chat-channel:{}", channel_id)
}

/// Namespace for secrets that are not tokens of an account or a channel. The
/// prefix keeps them from ever colliding with a `github-token:<id>` whose id
/// happens to look like a secret name.
fn secret_key(name: &str) -> String {
    format!("secret:{}", name)
}

// ── Tauri mode: OS keyring ──

#[cfg(feature = "tauri-runtime")]
pub fn set_token(account_id: &str, token: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(SERVICE_NAME, &token_key(account_id))
        .map_err(|e| format!("keyring init error: {e}"))?;
    entry
        .set_password(token)
        .map_err(|e| format!("keyring set error: {e}"))
}

#[cfg(feature = "tauri-runtime")]
pub fn get_token(account_id: &str) -> Option<String> {
    let entry = keyring::Entry::new(SERVICE_NAME, &token_key(account_id)).ok()?;
    entry.get_password().ok()
}

#[cfg(feature = "tauri-runtime")]
pub fn delete_token(account_id: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(SERVICE_NAME, &token_key(account_id))
        .map_err(|e| format!("keyring init error: {e}"))?;
    match entry.delete_credential() {
        Ok(()) => Ok(()),
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("keyring delete error: {e}")),
    }
}

// ── Server mode: file-based token store ──

#[cfg(not(feature = "tauri-runtime"))]
fn tokens_file_path() -> std::path::PathBuf {
    tokens_file_path_for(std::env::var("CODEG_DATA_DIR").ok().as_deref())
}

/// Resolve the on-disk `tokens.json` path given an explicit
/// `CODEG_DATA_DIR` value (or `None` to fall back to the platform
/// default). Always returns an absolute path so subprocess credential
/// helpers — which inherit our env but run in git's CWD, not ours —
/// don't end up looking for `tokens.json` in the user's repo. Factored
/// out so tests can exercise path resolution without poking at process
/// env state.
#[cfg(not(feature = "tauri-runtime"))]
fn tokens_file_path_for(env_value: Option<&str>) -> std::path::PathBuf {
    let dir = env_value.map(std::path::PathBuf::from).unwrap_or_else(|| {
        dirs::data_dir()
            .map(|d| d.join("codeg"))
            .unwrap_or_else(|| std::path::PathBuf::from(".codeg-data"))
    });
    crate::git_credential::absolutize(&dir).join("tokens.json")
}

#[cfg(not(feature = "tauri-runtime"))]
fn read_tokens() -> std::collections::HashMap<String, String> {
    read_tokens_at(&tokens_file_path())
}

/// Read the token map, first tightening a pre-existing file to `0600`.
/// Stores written before the permission hardening landed sit at the umask
/// default (usually 0644) inside a bind-mounted `/data` volume; tightening on
/// every read is idempotent and cheap, and doing it BEFORE the read means no
/// code path ever handles token bytes from a world-readable file it could have
/// fixed. Best-effort: if chmod fails the read will usually fail too, and a
/// read-only mount is not made worse by proceeding.
#[cfg(not(feature = "tauri-runtime"))]
fn read_tokens_at(path: &std::path::Path) -> std::collections::HashMap<String, String> {
    read_tokens_at_checked(path).unwrap_or_default()
}

/// The same read, but an unreadable or corrupt store is an error rather than an
/// empty map. Callers that WRITE secrets back need the distinction: "there is no
/// entry" and "the file would not open" lead to opposite decisions on the way
/// out — write nothing, versus refuse to write at all — and collapsing them
/// turns a transient read failure into a permanent deletion.
#[cfg(not(feature = "tauri-runtime"))]
fn read_tokens_at_checked(
    path: &std::path::Path,
) -> Result<std::collections::HashMap<String, String>, String> {
    #[cfg(unix)]
    if path.exists() {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) =
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        {
            // Keep reading (a read-only mount is not made worse), but make the
            // failed hardening observable instead of silently world-readable.
            tracing::warn!(target: "codeg_lib::keyring_store", 
                "[tokens] could not tighten {} to 0600: {err}",
                path.display()
            );
        }
    }
    match std::fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw)
            .map_err(|e| format!("token store is not readable JSON: {e}")),
        // A store that was never written is legitimately empty.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Ok(std::collections::HashMap::new())
        }
        Err(err) => Err(format!("token store read error: {err}")),
    }
}

/// Read-modify-write of the whole store. The read is the checked one: a store
/// that exists but will not open or parse fails the write instead of being
/// rewritten from an empty map, which would silently drop every other entry.
#[cfg(not(feature = "tauri-runtime"))]
fn update_tokens(
    edit: impl FnOnce(&mut std::collections::HashMap<String, String>),
) -> Result<(), String> {
    let path = tokens_file_path();
    let mut tokens = read_tokens_at_checked(&path)?;
    edit(&mut tokens);
    write_tokens_at(&path, &tokens)
}

/// Persist the token map without ever exposing a wide-permission file, even
/// transiently. A plain `fs::write` + chmod leaves a window (and a permanent
/// 0644 file if the process dies between the two), so on Unix the content goes
/// into a same-directory temp file created with mode `0600`, is fsynced, and
/// then atomically renamed over the store. The explicit `set_permissions`
/// after creation pins the bits exactly even under an exotic umask (umask can
/// only clear bits at open time; chmod is not masked).
#[cfg(not(feature = "tauri-runtime"))]
fn write_tokens_at(
    path: &std::path::Path,
    tokens: &std::collections::HashMap<String, String>,
) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "token store path has no parent directory".to_string())?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("failed to create token store directory: {e}"))?;
    let json = serde_json::to_string_pretty(tokens)
        .map_err(|e| format!("failed to serialize tokens: {e}"))?;

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        use std::sync::atomic::{AtomicU64, Ordering};
        static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
        let tmp = parent.join(format!(
            ".tokens.json.tmp-{}-{}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("failed to create token store temp file: {e}"))?;
        let write_result = file
            .write_all(json.as_bytes())
            .and_then(|()| file.set_permissions(std::fs::Permissions::from_mode(0o600)))
            .and_then(|()| file.sync_all())
            .map_err(|e| format!("failed to write token store: {e}"))
            .and_then(|()| {
                std::fs::rename(&tmp, path)
                    .map_err(|e| format!("failed to persist token store: {e}"))
            });
        if write_result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        write_result
    }

    #[cfg(not(unix))]
    {
        // Non-Unix server builds are outside the supported surface; keep the
        // plain write rather than pretending NTFS ACL hardening exists here.
        std::fs::write(path, json).map_err(|e| format!("failed to write token store: {e}"))
    }
}

#[cfg(not(feature = "tauri-runtime"))]
pub fn set_token(account_id: &str, token: &str) -> Result<(), String> {
    update_tokens(|tokens| {
        tokens.insert(token_key(account_id), token.to_string());
    })
}

#[cfg(not(feature = "tauri-runtime"))]
pub fn get_token(account_id: &str) -> Option<String> {
    read_tokens().get(&token_key(account_id)).cloned()
}

#[cfg(not(feature = "tauri-runtime"))]
pub fn delete_token(account_id: &str) -> Result<(), String> {
    update_tokens(|tokens| {
        tokens.remove(&token_key(account_id));
    })
}

// ── Chat channel token helpers ──
// Reuse the same storage mechanism (keyring or file) with a different key prefix.

#[cfg(feature = "tauri-runtime")]
pub fn set_channel_token(channel_id: i32, token: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(SERVICE_NAME, &channel_token_key(channel_id))
        .map_err(|e| format!("keyring init error: {e}"))?;
    entry
        .set_password(token)
        .map_err(|e| format!("keyring set error: {e}"))
}

#[cfg(feature = "tauri-runtime")]
pub fn get_channel_token(channel_id: i32) -> Option<String> {
    let entry = keyring::Entry::new(SERVICE_NAME, &channel_token_key(channel_id)).ok()?;
    entry.get_password().ok()
}

#[cfg(feature = "tauri-runtime")]
pub fn delete_channel_token(channel_id: i32) -> Result<(), String> {
    let entry = keyring::Entry::new(SERVICE_NAME, &channel_token_key(channel_id))
        .map_err(|e| format!("keyring init error: {e}"))?;
    match entry.delete_credential() {
        Ok(()) => Ok(()),
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("keyring delete error: {e}")),
    }
}

#[cfg(not(feature = "tauri-runtime"))]
pub fn set_channel_token(channel_id: i32, token: &str) -> Result<(), String> {
    update_tokens(|tokens| {
        tokens.insert(channel_token_key(channel_id), token.to_string());
    })
}

#[cfg(not(feature = "tauri-runtime"))]
pub fn get_channel_token(channel_id: i32) -> Option<String> {
    read_tokens().get(&channel_token_key(channel_id)).cloned()
}

#[cfg(not(feature = "tauri-runtime"))]
pub fn delete_channel_token(channel_id: i32) -> Result<(), String> {
    update_tokens(|tokens| {
        tokens.remove(&channel_token_key(channel_id));
    })
}

// ── Named secrets ──
// Same storage as the tokens above (OS keyring on desktop, the 0600
// `tokens.json` on a server), for credentials that belong to a feature rather
// than to an account: the config-sync WebDAV password and snapshot passphrase.

#[cfg(feature = "tauri-runtime")]
pub fn set_secret(name: &str, value: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(SERVICE_NAME, &secret_key(name))
        .map_err(|e| format!("keyring init error: {e}"))?;
    entry
        .set_password(value)
        .map_err(|e| format!("keyring set error: {e}"))
}

/// `Ok(None)` is "nothing stored under that name"; `Err` is "the store would not
/// open". Unlike [`get_token`], which collapses both into `None`, a secret's
/// reader has to keep them apart: an empty value means "delete this entry" when
/// it travels back through [`set_secret`]/[`delete_secret`], so a denied
/// keychain prompt read as "absent" would erase the secret at the next save.
#[cfg(feature = "tauri-runtime")]
pub fn get_secret(name: &str) -> Result<Option<String>, String> {
    let entry = keyring::Entry::new(SERVICE_NAME, &secret_key(name))
        .map_err(|e| format!("keyring init error: {e}"))?;
    match entry.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("keyring get error: {e}")),
    }
}

#[cfg(feature = "tauri-runtime")]
pub fn delete_secret(name: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(SERVICE_NAME, &secret_key(name))
        .map_err(|e| format!("keyring init error: {e}"))?;
    match entry.delete_credential() {
        Ok(()) => Ok(()),
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("keyring delete error: {e}")),
    }
}

#[cfg(not(feature = "tauri-runtime"))]
pub fn set_secret(name: &str, value: &str) -> Result<(), String> {
    set_secret_at(&tokens_file_path(), name, value)
}

/// [`set_secret`] against the store at `path`. A store that cannot be read
/// (I/O error, corrupt JSON) is left alone and the write refused: writing
/// back a map without its other entries would delete every other token.
#[cfg(not(feature = "tauri-runtime"))]
fn set_secret_at(path: &std::path::Path, name: &str, value: &str) -> Result<(), String> {
    let mut tokens = read_tokens_at_checked(path)?;
    tokens.insert(secret_key(name), value.to_string());
    write_tokens_at(path, &tokens)
}

#[cfg(not(feature = "tauri-runtime"))]
pub fn get_secret(name: &str) -> Result<Option<String>, String> {
    Ok(read_tokens_at_checked(&tokens_file_path())?
        .get(&secret_key(name))
        .cloned())
}

#[cfg(not(feature = "tauri-runtime"))]
pub fn delete_secret(name: &str) -> Result<(), String> {
    delete_secret_at(&tokens_file_path(), name)
}

/// [`delete_secret`] against the store at `path`; an unreadable store is
/// refused as in [`set_secret_at`].
#[cfg(not(feature = "tauri-runtime"))]
fn delete_secret_at(path: &std::path::Path, name: &str) -> Result<(), String> {
    let mut tokens = read_tokens_at_checked(path)?;
    tokens.remove(&secret_key(name));
    write_tokens_at(path, &tokens)
}

// ── Secrets under a service of their own ──
// Extensions keep their settings secrets under the keyring service
// `codeg-ext-settings` and their own `secrets/*` under `codeg-ext`, account
// `<instance>:<key>` (extensions plan §8.2, plan deltas D27). Desktop only:
// a server keeps them in owner-only files of the extension's data directory,
// never in `tokens.json`, so there these answer that the keyring is not
// used. Blocking (the keychain may prompt): call them off the async threads.

/// What the server builds answer: they have no OS keyring.
#[cfg(not(feature = "tauri-runtime"))]
const NO_KEYRING: &str = "the OS keyring is not used by codeg-server";

/// Writes `value` under `account` of the keyring `service`.
#[cfg(feature = "tauri-runtime")]
pub fn set_secret_in(service: &str, account: &str, value: &str) -> Result<(), String> {
    let entry =
        keyring::Entry::new(service, account).map_err(|e| format!("keyring init error: {e}"))?;
    // The byte interface: on Windows the text one stores UTF-16, which
    // halves the room under the credential store's 2,560-byte limit.
    entry
        .set_secret(value.as_bytes())
        .map_err(|e| format!("keyring set error: {e}"))
}

/// The value under `account` of `service`: `Ok(None)` when there is none,
/// `Err` when the keyring would not answer (never read as "none", see
/// [`get_secret`]).
#[cfg(feature = "tauri-runtime")]
pub fn get_secret_in(service: &str, account: &str) -> Result<Option<String>, String> {
    let entry =
        keyring::Entry::new(service, account).map_err(|e| format!("keyring init error: {e}"))?;
    match entry.get_secret() {
        Ok(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| "keyring get error: the stored value is not UTF-8".to_string()),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("keyring get error: {e}")),
    }
}

/// Deletes `account` of `service`; an absent entry is a success.
#[cfg(feature = "tauri-runtime")]
pub fn delete_secret_in(service: &str, account: &str) -> Result<(), String> {
    let entry =
        keyring::Entry::new(service, account).map_err(|e| format!("keyring init error: {e}"))?;
    match entry.delete_credential() {
        Ok(()) => Ok(()),
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!("keyring delete error: {e}")),
    }
}

#[cfg(not(feature = "tauri-runtime"))]
pub fn set_secret_in(service: &str, account: &str, value: &str) -> Result<(), String> {
    let _ = (service, account, value);
    Err(NO_KEYRING.to_string())
}

#[cfg(not(feature = "tauri-runtime"))]
pub fn get_secret_in(service: &str, account: &str) -> Result<Option<String>, String> {
    let _ = (service, account);
    Err(NO_KEYRING.to_string())
}

#[cfg(not(feature = "tauri-runtime"))]
pub fn delete_secret_in(service: &str, account: &str) -> Result<(), String> {
    let _ = (service, account);
    Err(NO_KEYRING.to_string())
}

#[cfg(all(test, not(feature = "tauri-runtime")))]
mod tests {
    use super::*;

    #[test]
    fn test_tokens_file_path_absolutizes_relative_env() {
        // Regression: a relative `CODEG_DATA_DIR=data` previously made
        // `tokens.json` resolve against the helper subprocess's CWD (i.e.
        // git's repo dir), even after we'd absolutized the path used for
        // the database. The token store must always land on an absolute
        // path so DB lookup and token lookup point at the same root.
        let cwd = std::env::current_dir().expect("cwd");
        let resolved = tokens_file_path_for(Some("data"));
        assert!(
            resolved.is_absolute(),
            "tokens path must be absolute, got: {}",
            resolved.display()
        );
        assert_eq!(resolved, cwd.join("data").join("tokens.json"));
    }

    #[test]
    fn test_tokens_file_path_absolute_env_unchanged() {
        let data_dir = std::env::current_dir().expect("cwd").join("codeg-data");
        let data_dir_str = data_dir.to_string_lossy().to_string();
        let resolved = tokens_file_path_for(Some(&data_dir_str));
        assert_eq!(resolved, data_dir.join("tokens.json"));
    }

    #[test]
    fn test_tokens_file_path_default_when_unset() {
        // No env var → derived from `dirs::data_dir()` (always absolute on
        // every platform we ship to). Just verify we end at `tokens.json`
        // and that the result is absolute, not the literal default.
        let resolved = tokens_file_path_for(None);
        assert!(resolved.is_absolute());
        assert!(resolved.ends_with("tokens.json"));
    }

    #[cfg(unix)]
    fn mode_bits(path: &std::path::Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).expect("metadata").permissions().mode() & 0o777
    }

    /// A fresh store must be 0600 from its very first byte on disk — there is
    /// no window where a parallel reader could see a wide-permission file,
    /// because the temp file is created with the final mode and only then
    /// renamed into place.
    #[test]
    #[cfg(unix)]
    fn test_write_tokens_creates_0600() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tokens.json");
        let mut tokens = std::collections::HashMap::new();
        tokens.insert("github-token:a".to_string(), "secret".to_string());
        write_tokens_at(&path, &tokens).expect("write");
        assert_eq!(mode_bits(&path), 0o600);
        assert_eq!(read_tokens_at(&path).get("github-token:a").unwrap(), "secret");
        // No temp residue left behind.
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".tokens.json.tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp files must not survive a write");
    }

    /// Overwriting a legacy wide-permission store must end 0600: the rename
    /// replaces the inode, so the old 0644 bits die with the old file.
    #[test]
    #[cfg(unix)]
    fn test_write_tokens_replaces_legacy_wide_file_with_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tokens.json");
        std::fs::write(&path, "{}").expect("seed legacy file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let mut tokens = std::collections::HashMap::new();
        tokens.insert("github-token:b".to_string(), "s2".to_string());
        write_tokens_at(&path, &tokens).expect("write");
        assert_eq!(mode_bits(&path), 0o600);
    }

    /// Reading an existing legacy store tightens it to 0600 before the bytes
    /// are consumed, so a server that only ever reads (never re-saves) still
    /// heals the volume-mounted file.
    #[test]
    #[cfg(unix)]
    fn test_read_tokens_tightens_existing_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tokens.json");
        std::fs::write(&path, r#"{"github-token:c":"s3"}"#).expect("seed");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let tokens = read_tokens_at(&path);
        assert_eq!(tokens.get("github-token:c").unwrap(), "s3");
        assert_eq!(mode_bits(&path), 0o600);
    }

    /// A secret write against a store that does not parse is refused and
    /// leaves the file as it was, instead of replacing every other token
    /// with a one-entry map (CCR I2-1). A readable store keeps its other
    /// entries.
    #[test]
    fn test_secret_writes_refuse_a_corrupt_store_and_leave_it_unchanged() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tokens.json");
        let corrupt = r#"{"github-token:a":"s1","#;
        std::fs::write(&path, corrupt).expect("seed corrupt store");

        assert!(set_secret_at(&path, "ext", "v").is_err());
        assert_eq!(std::fs::read_to_string(&path).expect("read"), corrupt);
        assert!(delete_secret_at(&path, "ext").is_err());
        assert_eq!(std::fs::read_to_string(&path).expect("read"), corrupt);

        std::fs::write(&path, r#"{"github-token:a":"s1"}"#).expect("seed store");
        set_secret_at(&path, "ext", "v").expect("set");
        let tokens = read_tokens_at_checked(&path).expect("readable");
        assert_eq!(tokens.get("github-token:a").map(String::as_str), Some("s1"));
        assert_eq!(
            tokens.get(&secret_key("ext")).map(String::as_str),
            Some("v")
        );
        delete_secret_at(&path, "ext").expect("delete");
        let tokens = read_tokens_at_checked(&path).expect("readable");
        assert_eq!(tokens.get("github-token:a").map(String::as_str), Some("s1"));
        assert!(!tokens.contains_key(&secret_key("ext")));
    }

    /// Runs `f` with `CODEG_DATA_DIR` pointed at a fresh temp dir and hands it
    /// the store path. `temp_env` serializes every env-touching test.
    fn with_store(f: impl FnOnce(&std::path::Path)) {
        let dir = tempfile::tempdir().expect("tempdir");
        let data_dir = dir.path().to_string_lossy().to_string();
        temp_env::with_vars([("CODEG_DATA_DIR", Some(&data_dir))], || {
            f(&dir.path().join("tokens.json"))
        });
    }

    /// A store that exists but is not valid JSON must refuse every write and
    /// stay byte-for-byte as it was; rewriting it from an empty map would wipe
    /// the account tokens and seal key it may still hold.
    #[test]
    fn test_writes_refuse_corrupt_store_and_leave_it_untouched() {
        with_store(|path| {
            let corrupt = b"{\"github-token:a\":\"keep\",\"secret:srn\":\"keep2\"";
            std::fs::write(path, corrupt).expect("seed corrupt store");
            assert!(set_secret("webdav", "v").is_err());
            assert!(delete_secret("srn").is_err());
            assert!(set_token("a", "t").is_err());
            assert!(delete_token("a").is_err());
            assert!(set_channel_token(1, "t").is_err());
            assert!(delete_channel_token(1).is_err());
            assert_eq!(std::fs::read(path).expect("read"), corrupt);
        });
    }

    #[test]
    fn test_set_secret_creates_missing_store() {
        with_store(|path| {
            assert!(!path.exists());
            set_secret("webdav", "v").expect("first write");
            assert_eq!(get_secret("webdav").unwrap().as_deref(), Some("v"));
        });
    }

    #[test]
    fn test_set_and_delete_preserve_other_entries() {
        with_store(|_| {
            set_token("a", "t").expect("set token");
            set_secret("one", "1").expect("set one");
            set_secret("two", "2").expect("set two");
            delete_secret("one").expect("delete one");
            assert_eq!(get_secret("one").unwrap(), None);
            assert_eq!(get_secret("two").unwrap().as_deref(), Some("2"));
            assert_eq!(get_token("a").as_deref(), Some("t"));
        });
    }
}
