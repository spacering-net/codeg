//! Cursor's plan usage: the dashboard service cursor-agent itself talks to
//! (`GetCurrentPeriodUsage`; paseo `cursor-usage-source/server/usage.ts`,
//! t3code `provider-cursor/src/server/usageLimits.ts`), with the login
//! cursor-agent stored — the macOS keychain item, else its `auth.json` (and
//! sibling Windows `auth.dpapi` when `storedIn` is `"os-secret-store"`) — and
//! the Cursor IDE's `state.vscdb` when cursor-agent has none.
//!
//! The token is never refreshed here: cursor-agent refreshes it on its next
//! run. An expired token is reported as such.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::acp::connection::CURSOR_GROK_API_KEY_ENV as GROK_KEY;
use crate::models::agent::AgentType;
use crate::usage_limits::http;
use crate::usage_limits::model::{
    BalanceUnit, NotApplicable, UsageBalance, UsageFigures, UsageProblem, UsageWindow, WindowKind,
};
use crate::usage_limits::ownership::EffectiveEnv;

use super::{
    clamp_percent, digest, number, report_id, time, title_case, Attempt, Failure, Fetched,
};

const USAGE_URL: &str = "https://api2.cursor.sh/aiserver.v1.DashboardService/GetCurrentPeriodUsage";
const HOSTS: &[&str] = &["api2.cursor.sh"];
/// cursor-agent's production API (`src/utils/service-urls.ts`, 2026.10.19).
const DEFAULT_API: &str = "https://api2.cursor.sh";
/// cursor-agent's keychain item on macOS (`cli-credentials`, domain
/// `cursor`: `{domain}-access-token` / `{domain}-user`).
const KEYCHAIN_SERVICE: &str = "cursor-access-token";
#[cfg(target_os = "macos")]
const KEYCHAIN_ACCOUNT: &str = "cursor-user";
/// Electron safeStorage ciphertext only Cursor can open (paseo `usage.ts:42`).
const ENCRYPTED_PREFIX: &str = "cursor-safe-storage:";
const IDE_TOKEN_KEY: &str = "cursorAuth/accessToken";
const IDE_LEGACY_KEY: &str = "cursorAuthStatus";
const IDE_EMAIL_KEY: &str = "cursorAuth/cachedEmail";
const IDE_MEMBERSHIP_KEY: &str = "cursorAuth/stripeMembershipType";
#[cfg(target_os = "macos")]
const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(2);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const DB_BUSY_TIMEOUT: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Windows,
    Other,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Other
        }
    }
}

/// Where cursor-agent keeps its login (`cli-credentials` `jo()`):
/// `AGENT_CLI_CREDENTIAL_STORE` picks `file` or `memory`; by default macOS
/// uses the keychain and every other platform `auth.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliStore {
    Keychain,
    File(PathBuf),
    /// Nothing kept between runs.
    Memory,
}

impl CliStore {
    fn locator(&self) -> String {
        match self {
            Self::Keychain => format!("keychain:{KEYCHAIN_SERVICE}"),
            Self::File(path) => format!("file:{}", path.display()),
            Self::Memory => "memory".to_string(),
        }
    }
}

/// Where one Cursor login lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorLocation {
    pub cli_store: CliStore,
    /// `cli-config.json`, whose `authInfo.email` labels a cursor-agent login.
    pub cli_config: Option<PathBuf>,
    /// The Cursor IDE's `state.vscdb`, read when cursor-agent has no login.
    pub ide_state_db: Option<PathBuf>,
}

impl CursorLocation {
    pub fn from_env(env: &EffectiveEnv) -> Option<Self> {
        let platform = Platform::current();
        let home = crate::acp::file_system_runtime::child_home_dir(env.overrides());
        let cli_store = cli_store_for(
            platform,
            env.get("AGENT_CLI_CREDENTIAL_STORE"),
            home.as_deref(),
            env.get("APPDATA"),
            env.get("XDG_CONFIG_HOME"),
        )?;
        // The IDE is not launched by codeg: its files are where codeg's own
        // environment says.
        let ide_state_db = ide_state_db_for(
            platform,
            dirs::home_dir().as_deref(),
            std::env::var("APPDATA").ok().as_deref(),
            std::env::var("XDG_CONFIG_HOME").ok().as_deref(),
        );
        Some(Self {
            cli_store,
            cli_config: crate::acp::file_system_runtime::agent_home_dir(
                AgentType::Cursor,
                env.overrides(),
            )
            .map(|dir| dir.join("cli-config.json")),
            ide_state_db,
        })
    }

    pub fn report_id(&self) -> String {
        let ide = self
            .ide_state_db
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        report_id("cursor", &format!("{}\0{ide}", self.cli_store.locator()))
    }
}

/// cursor-agent's store for `platform` (`cli-credentials` `getAuthFilePath`,
/// 2026.10.19; paseo `cursorAgentLogin` 416-439): `None` when the file it
/// would use cannot be named.
pub fn cli_store_for(
    platform: Platform,
    store_kind: Option<&str>,
    home: Option<&Path>,
    appdata: Option<&str>,
    xdg_config_home: Option<&str>,
) -> Option<CliStore> {
    let file = || -> Option<CliStore> {
        let path = match platform {
            Platform::Windows => {
                let root = match appdata.filter(|v| !v.is_empty()) {
                    Some(dir) => PathBuf::from(dir),
                    None => home?.join("AppData").join("Roaming"),
                };
                root.join("Cursor").join("auth.json")
            }
            Platform::MacOs => home?.join(".cursor").join("auth.json"),
            Platform::Other => {
                let root = match xdg_config_home.filter(|v| !v.is_empty()) {
                    Some(dir) => PathBuf::from(dir),
                    None => home?.join(".config"),
                };
                root.join("cursor").join("auth.json")
            }
        };
        Some(CliStore::File(path))
    };
    match store_kind {
        Some("memory") => Some(CliStore::Memory),
        Some("file") => file(),
        _ if platform == Platform::MacOs => Some(CliStore::Keychain),
        _ => file(),
    }
}

/// The IDE's `state.vscdb` (orca `cursor-auth-paths.ts:6-23`, paseo
/// `usage.ts:344-371`).
pub fn ide_state_db_for(
    platform: Platform,
    home: Option<&Path>,
    appdata: Option<&str>,
    xdg_config_home: Option<&str>,
) -> Option<PathBuf> {
    let root = match platform {
        Platform::MacOs => home?.join("Library").join("Application Support"),
        Platform::Windows => match appdata.map(str::trim).filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => home?.join("AppData").join("Roaming"),
        },
        Platform::Other => match xdg_config_home.map(str::trim).filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => home?.join(".config"),
        },
    };
    Some(
        root.join("Cursor")
            .join("User")
            .join("globalStorage")
            .join("state.vscdb"),
    )
}

/// What the agent process would see for `var` once the launch's credential
/// policy has run (`connection.rs` `apply_cursor_env_policy`): with the
/// panel's subscription mode an inherited key is removed unless the agent's
/// own env sets it.
fn launch_value<'a>(env: &'a EffectiveEnv, var: &str) -> Option<&'a str> {
    let own = env
        .overrides()
        .get(var)
        .map(String::as_str)
        .filter(|value| !value.trim().is_empty());
    if own.is_some() {
        return own;
    }
    let cleared: &[&str] = match env.overrides().get("CURSOR_AUTH_MODE").map(String::as_str) {
        Some("subscription") => &["CURSOR_API_KEY", "CURSOR_API_BASE_URL", GROK_KEY],
        Some("custom") => &[GROK_KEY],
        _ => &[],
    };
    if cleared.contains(&var) {
        return None;
    }
    env.get(var).filter(|value| !value.trim().is_empty())
}

/// Credentials in the env win over the stored login (cursor-agent
/// `api-key-auth.ts`: `--auth-token`/`CURSOR_AUTH_TOKEN`, then
/// `--api-key`/`CURSOR_API_KEY`; paseo `usage.ts:420`; `GROK_BUILD_API_KEY`
/// from 2026.11.30, see `connection.rs`), and an endpoint other than the
/// production API sends the traffic elsewhere (`CURSOR_API_ENDPOINT` in
/// `service-urls.ts`, `CURSOR_API_BASE_URL` in the bundled fetch helper;
/// t3code refuses a custom endpoint too).
pub fn not_subscription(env: &EffectiveEnv) -> Option<NotApplicable> {
    for var in ["CURSOR_AUTH_TOKEN", "CURSOR_API_KEY", GROK_KEY] {
        if launch_value(env, var).is_some() {
            return Some(NotApplicable::ApiKey {
                var: var.to_string(),
            });
        }
    }
    for var in ["CURSOR_API_ENDPOINT", "CURSOR_API_BASE_URL"] {
        if let Some(url) = launch_value(env, var) {
            let normalized = url.trim().trim_end_matches('/').to_ascii_lowercase();
            if normalized != DEFAULT_API {
                return Some(NotApplicable::ApiKey {
                    var: var.to_string(),
                });
            }
        }
    }
    None
}

/// A token Cursor can use from here: not blank, not safeStorage ciphertext
/// (paseo `usableCursorToken`).
fn usable(token: Option<&str>) -> Option<String> {
    let token = token?.trim();
    (!token.is_empty() && !token.starts_with(ENCRYPTED_PREFIX)).then(|| token.to_string())
}

/// What cursor-agent's `auth.json` holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthFile {
    Token(String),
    /// Newer Linux / Windows builds leave only `{"storedIn":
    /// "os-secret-store"}` here (orca `cursor-auth.ts:59-109`).
    InSecretStore,
    /// A file codeg cannot read a token from although one may be there —
    /// not JSON, or the token encrypted.
    Unreadable,
    /// Parsed, and no token stored.
    Missing,
}

pub fn parse_auth_file(raw: &str) -> AuthFile {
    let Ok(value) = serde_json::from_str::<Value>(raw.trim()) else {
        return AuthFile::Unreadable;
    };
    let stored = value.get("accessToken").and_then(Value::as_str);
    if let Some(token) = usable(stored) {
        return AuthFile::Token(token);
    }
    if stored.is_some_and(|token| !token.trim().is_empty()) {
        return AuthFile::Unreadable;
    }
    if value.get("storedIn").and_then(Value::as_str) == Some("os-secret-store") {
        return AuthFile::InSecretStore;
    }
    AuthFile::Missing
}

/// `authInfo.email` of `cli-config.json` (orca `readCursorCliIdentity`;
/// written by cursor-agent's `auth-info-sync.ts`).
pub fn parse_cli_email(raw: &str) -> Option<String> {
    let value: Value = serde_json::from_str(raw).ok()?;
    value
        .pointer("/authInfo/email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

/// The IDE's token: the modern key, else the legacy JSON blob (paseo
/// `cursorTokenFromDb`).
pub fn ide_token(modern: Option<&str>, legacy: Option<&str>) -> Option<String> {
    usable(modern).or_else(|| {
        let blob: Value = serde_json::from_str(legacy?).ok()?;
        usable(blob.get("accessToken").and_then(Value::as_str))
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginSource {
    Cli,
    Ide,
}

#[derive(Clone, PartialEq, Eq)]
pub struct CursorLogin {
    pub token: String,
    pub source: LoginSource,
    pub email: Option<String>,
    pub membership: Option<String>,
}

// Hand-written so a token never reaches a log line or a panic message.
impl std::fmt::Debug for CursorLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CursorLogin")
            .field("source", &self.source)
            .field("email", &self.email)
            .field("membership", &self.membership)
            .finish_non_exhaustive()
    }
}

/// The claims a token is keyed and dated by. Read locally, never verified.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TokenClaims {
    pub subject: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
}

/// `sub` and `exp` of a JWT (orca `cursor-session-token.ts`).
pub fn token_claims(token: &str) -> TokenClaims {
    use base64::Engine;
    let Some(payload) = token.split('.').nth(1) else {
        return TokenClaims::default();
    };
    let Ok(bytes) =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.trim_end_matches('='))
    else {
        return TokenClaims::default();
    };
    let Ok(claims) = serde_json::from_slice::<Value>(&bytes) else {
        return TokenClaims::default();
    };
    TokenClaims {
        subject: claims
            .get("sub")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string),
        expires_at: claims
            .get("exp")
            .and_then(Value::as_f64)
            .and_then(super::epoch),
    }
}

/// The account the figures belong to — its subject survives cursor-agent's
/// token refreshes (paseo `cursorAccount`, orca `accountFingerprint`) —
/// else the token itself.
pub fn fingerprint_of(token: &str) -> String {
    match token_claims(token).subject {
        Some(subject) => digest(&["cursor-account", &subject]),
        None => digest(&["cursor-token", token]),
    }
}

/// What cursor-agent's own store said.
enum CliRead {
    Token(String),
    /// Plainly empty: nothing stored there. Only then may the IDE's login
    /// stand in.
    Empty,
    /// There may be a login that could not be read (a keychain that did not
    /// answer, a file that could not be opened, a login kept in memory or a
    /// secret store): the IDE's account may be another one, so it does not
    /// stand in.
    Unreadable(NoLogin),
}

/// `security`'s exit status for "the item could not be found".
#[cfg(target_os = "macos")]
const KEYCHAIN_NOT_FOUND: i32 = 44;

#[cfg(target_os = "macos")]
async fn keychain_read() -> CliRead {
    match keychain_query().await {
        Some(Ok(token)) => CliRead::Token(token),
        Some(Err(Some(KEYCHAIN_NOT_FOUND))) => CliRead::Empty,
        _ => CliRead::Unreadable(NoLogin::Unreadable),
    }
}

/// `None` when `security` could not be run or timed out; `Err(status)` when
/// it answered without a usable token.
#[cfg(target_os = "macos")]
async fn keychain_query() -> Option<Result<String, Option<i32>>> {
    let mut command = crate::process::tokio_command("/usr/bin/security");
    command
        .arg("find-generic-password")
        .arg("-s")
        .arg(KEYCHAIN_SERVICE)
        .arg("-a")
        .arg(KEYCHAIN_ACCOUNT)
        .arg("-w")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(KEYCHAIN_TIMEOUT, command.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return Some(Err(output.status.code()));
    }
    let text = String::from_utf8(output.stdout).ok();
    Some(usable(text.as_deref()).ok_or(None))
}

#[cfg(not(target_os = "macos"))]
async fn keychain_read() -> CliRead {
    CliRead::Empty
}

/// The IDE's token, e-mail and membership, read-only with a short busy wait
/// (the IDE may hold the database).
fn read_ide_state(path: &Path) -> Option<CursorLogin> {
    use rusqlite::types::ValueRef;
    use rusqlite::{Connection, OpenFlags, OptionalExtension};
    if !path.is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(DB_BUSY_TIMEOUT);
    let read = |key: &str| -> Option<String> {
        conn.query_row("SELECT value FROM ItemTable WHERE key = ?1", [key], |row| {
            Ok(match row.get_ref(0)? {
                ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
                    Some(String::from_utf8_lossy(bytes).trim().to_string())
                }
                _ => None,
            })
        })
        .optional()
        .ok()
        .flatten()
        .flatten()
        .filter(|value| !value.is_empty())
    };
    let token = ide_token(
        read(IDE_TOKEN_KEY).as_deref(),
        read(IDE_LEGACY_KEY).as_deref(),
    )?;
    Some(CursorLogin {
        token,
        source: LoginSource::Ide,
        email: read(IDE_EMAIL_KEY),
        membership: read(IDE_MEMBERSHIP_KEY),
    })
}

async fn read_cli_email(location: &CursorLocation) -> Option<String> {
    let raw = tokio::fs::read_to_string(location.cli_config.as_ref()?)
        .await
        .ok()?;
    parse_cli_email(&raw)
}

/// Why no login was found, when the reason is worth more than "not signed
/// in".
#[derive(Debug)]
enum NoLogin {
    Missing,
    InSecretStore,
    /// cursor-agent's store could not be read.
    Unreadable,
}

/// Cap on `auth.dpapi` size before parsing/decrypting.
#[cfg(windows)]
const DPAPI_MAX_BYTES: usize = 1024 * 1024;

/// Parse cursor-agent's Windows `auth.dpapi` JSON envelope
/// (`{"version": 1, "dpapi": "<base64>"}`) into raw DPAPI ciphertext bytes.
#[cfg(any(windows, test))]
fn parse_dpapi_envelope(raw: &str) -> Result<Vec<u8>, NoLogin> {
    use base64::Engine;
    let value: Value = serde_json::from_str(raw).map_err(|_| NoLogin::Unreadable)?;
    if value.get("version").and_then(Value::as_u64) != Some(1) {
        return Err(NoLogin::Unreadable);
    }
    let blob_b64 = value
        .get("dpapi")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(NoLogin::Unreadable)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(blob_b64)
        .map_err(|_| NoLogin::Unreadable)?;
    if bytes.is_empty() {
        return Err(NoLogin::Unreadable);
    }
    Ok(bytes)
}

#[cfg(windows)]
fn zero_bytes(buf: &mut [u8]) {
    for byte in buf.iter_mut() {
        // SAFETY: `byte` is a valid aligned mutable reference to a `u8`.
        unsafe {
            std::ptr::write_volatile(byte, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Decrypt a Windows CurrentUser DPAPI blob (matching cursor-agent's
/// `ProtectedData::Protect($d, $null, CurrentUser)`), zeroing the OS buffer
/// before `LocalFree` and never showing a UI prompt.
#[cfg(windows)]
fn dpapi_unprotect(ciphertext: &[u8]) -> Result<Vec<u8>, NoLogin> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let cb_data = u32::try_from(ciphertext.len()).map_err(|_| NoLogin::Unreadable)?;
    if cb_data == 0 {
        return Err(NoLogin::Unreadable);
    }
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: cb_data,
        pbData: ciphertext.as_ptr().cast_mut(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: `in_blob` points to `ciphertext` for the duration of the call;
    // `out_blob` is initialized by Win32 on success and freed via `LocalFree`.
    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pbData.is_null() {
        return Err(NoLogin::Unreadable);
    }
    let len = out_blob.cbData as usize;
    // SAFETY: `out_blob.pbData` is a valid buffer of `len` bytes allocated by
    // `CryptUnprotectData`; we copy, wipe it, and immediately release it.
    let result = unsafe {
        let slice = std::slice::from_raw_parts_mut(out_blob.pbData, len);
        let copied = slice.to_vec();
        zero_bytes(slice);
        LocalFree(out_blob.pbData.cast());
        copied
    };
    Ok(result)
}

#[cfg(windows)]
async fn read_windows_dpapi_file(auth_json_path: &Path) -> CliRead {
    let dpapi_path = auth_json_path.with_file_name("auth.dpapi");
    let raw = match tokio::fs::read(&dpapi_path).await {
        Ok(bytes) if bytes.len() <= DPAPI_MAX_BYTES => match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(_) => return CliRead::Unreadable(NoLogin::Unreadable),
        },
        Ok(_) => return CliRead::Unreadable(NoLogin::Unreadable),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return CliRead::Unreadable(NoLogin::InSecretStore);
        }
        Err(_) => return CliRead::Unreadable(NoLogin::Unreadable),
    };
    let ciphertext = match parse_dpapi_envelope(&raw) {
        Ok(bytes) => bytes,
        Err(why) => return CliRead::Unreadable(why),
    };
    let decrypted = match tokio::task::spawn_blocking(move || dpapi_unprotect(&ciphertext)).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(why)) => return CliRead::Unreadable(why),
        Err(_) => return CliRead::Unreadable(NoLogin::Unreadable),
    };
    let mut decrypted = decrypted;
    let parsed = match std::str::from_utf8(&decrypted) {
        Ok(text) => match parse_auth_file(text) {
            AuthFile::Token(token) => CliRead::Token(token),
            AuthFile::Missing => CliRead::Empty,
            AuthFile::InSecretStore | AuthFile::Unreadable => {
                CliRead::Unreadable(NoLogin::Unreadable)
            }
        },
        Err(_) => CliRead::Unreadable(NoLogin::Unreadable),
    };
    zero_bytes(&mut decrypted);
    parsed
}

#[cfg(not(windows))]
async fn read_windows_dpapi_file(_auth_json_path: &Path) -> CliRead {
    CliRead::Unreadable(NoLogin::InSecretStore)
}

/// cursor-agent's own store first (keychain or file, as it would pick),
/// then — only when that store is plainly empty — the IDE's. A cursor-agent
/// login that is there but expired or unreadable is still its login: the IDE
/// does not stand in for it.
async fn read_login(location: &CursorLocation) -> Result<CursorLogin, NoLogin> {
    let cli = match &location.cli_store {
        CliStore::Keychain => keychain_read().await,
        CliStore::File(path) => match tokio::fs::read_to_string(path).await {
            Ok(raw) => match parse_auth_file(&raw) {
                AuthFile::Token(token) => CliRead::Token(token),
                AuthFile::InSecretStore => read_windows_dpapi_file(path).await,
                AuthFile::Unreadable => CliRead::Unreadable(NoLogin::Unreadable),
                AuthFile::Missing => CliRead::Empty,
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => CliRead::Empty,
            Err(_) => CliRead::Unreadable(NoLogin::Unreadable),
        },
        // Kept in the running agent's memory: not a login codeg can see.
        CliStore::Memory => CliRead::Unreadable(NoLogin::Missing),
    };
    match cli {
        CliRead::Token(token) => {
            return Ok(CursorLogin {
                token,
                source: LoginSource::Cli,
                email: read_cli_email(location).await,
                membership: None,
            })
        }
        CliRead::Unreadable(why) => return Err(why),
        CliRead::Empty => {}
    }
    if let Some(path) = location.ide_state_db.clone() {
        let ide = tokio::task::spawn_blocking(move || read_ide_state(&path))
            .await
            .ok()
            .flatten();
        if let Some(login) = ide {
            return Ok(login);
        }
    }
    Err(NoLogin::Missing)
}

/// The fingerprint of the login at `location` now.
pub async fn current_fingerprint(location: &CursorLocation) -> Option<String> {
    read_login(location)
        .await
        .ok()
        .map(|login| fingerprint_of(&login.token))
}

/// `pro` → `Pro`, `free_trial` → `Free trial`.
fn membership_label(membership: Option<&str>) -> Option<String> {
    title_case(&membership?.replace('_', " "))
}

pub async fn fetch(location: &CursorLocation, now: DateTime<Utc>) -> Attempt {
    let attempt = read_once(location, now).await;
    // Signed in to another account while the request was out: what came back
    // is the old login's.
    if attempt.fingerprint.is_some() {
        let now_fingerprint = current_fingerprint(location).await;
        if now_fingerprint != attempt.fingerprint {
            let retry_after_secs = match &attempt.result {
                Err(failure) => failure.retry_after_secs,
                Ok(_) => 0,
            };
            return Attempt {
                fingerprint: now_fingerprint,
                result: Err(Failure {
                    problem: UsageProblem::Failed {
                        message: "the sign-in changed during the read".into(),
                    },
                    retry_after_secs,
                    claude_rate_limited: false,
                }),
            };
        }
    }
    attempt
}

async fn read_once(location: &CursorLocation, now: DateTime<Utc>) -> Attempt {
    let login = match read_login(location).await {
        Ok(login) => login,
        Err(NoLogin::Missing) => {
            return Attempt {
                fingerprint: None,
                result: Err(Failure::new(UsageProblem::NotSignedIn)),
            }
        }
        Err(NoLogin::InSecretStore) => {
            return Attempt {
                fingerprint: None,
                result: Err(Failure::failed(
                    "cursor-agent keeps its sign-in in the system secret store, which codeg does not read",
                )),
            }
        }
        Err(NoLogin::Unreadable) => {
            return Attempt {
                fingerprint: None,
                result: Err(Failure::failed("cursor-agent's sign-in could not be read")),
            }
        }
    };
    let token = login.token.as_str();
    let fingerprint = Some(fingerprint_of(token));
    let expires_at = token_claims(token).expires_at;
    if expires_at.is_some_and(|at| at <= now) {
        return Attempt {
            fingerprint,
            result: Err(Failure::new(UsageProblem::Expired {
                expires_at,
                refreshed_by: AgentType::Cursor,
            })),
        };
    }
    let result = request(token, now).await.map(|figures| Fetched {
        figures,
        account_label: login.email.clone(),
        plan_label: membership_label(login.membership.as_deref()),
    });
    Attempt {
        fingerprint,
        result: result.map_err(|failure| failure.redacted(token)),
    }
}

async fn request(token: &str, now: DateTime<Utc>) -> Result<UsageFigures, Failure> {
    // paseo `usage.ts:215-227`; t3code `usageLimits.ts:90-99` adds the client
    // type.
    let headers = [
        ("Authorization", format!("Bearer {token}")),
        ("Content-Type", "application/json".to_string()),
        ("connect-protocol-version", "1".to_string()),
        ("x-cursor-client-type", "cli".to_string()),
    ];
    let answer = http::send(
        reqwest::Method::POST,
        USAGE_URL,
        HOSTS,
        &headers,
        Some("{}".to_string()),
        token,
        REQUEST_TIMEOUT,
    )
    .await
    .map_err(Failure::new)?;
    if answer.status == 429 {
        return Err(Failure {
            problem: UsageProblem::Failed {
                message: "rate limited".into(),
            },
            retry_after_secs: http::retry_after_secs(answer.retry_after.as_deref(), now),
            claude_rate_limited: false,
        });
    }
    if let Some(problem) = http::status_problem(&answer, token) {
        return Err(Failure::new(problem));
    }
    if answer.body.trim_start().starts_with('<') {
        return Err(Failure::failed("the usage endpoint answered HTML"));
    }
    let body: Value = serde_json::from_str(&answer.body)
        .map_err(|_| Failure::failed("the usage endpoint did not answer JSON"))?;
    let figures = parse_usage(&body);
    if figures.is_empty() {
        return Err(Failure::new(UsageProblem::NoSubscription {
            message: Some("Cursor reported no plan usage for this account".into()),
        }));
    }
    Ok(figures)
}

/// Cents as dollars (paseo `centsToDollars`).
fn dollars(value: Option<&Value>) -> Option<f64> {
    number(value).map(|cents| cents / 100.0)
}

/// The figures in one `GetCurrentPeriodUsage` answer. The percentages are
/// the plan's pools as Cursor's dashboard shows them (bonus usage included);
/// only without any of them is the spend shown, in dollars (paseo
/// `usage.ts:237-271`, t3code `cursorUsageResponseToLimits`).
pub fn parse_usage(body: &Value) -> UsageFigures {
    let start = time(body.get("billingCycleStart"));
    let end = time(body.get("billingCycleEnd"));
    let mins = match (start, end) {
        (Some(start), Some(end)) if end > start => u32::try_from((end - start).num_minutes())
            .ok()
            .filter(|mins| *mins > 0),
        _ => None,
    };
    let Some(plan) = body.get("planUsage").filter(|v| v.is_object()) else {
        return UsageFigures::default();
    };
    let mut windows = Vec::new();
    for (field, id, label, scope) in [
        ("totalPercentUsed", "monthly", "Monthly", None),
        (
            "autoPercentUsed",
            "cursor:auto",
            "Monthly · Cursor models",
            Some("Cursor models"),
        ),
        (
            "apiPercentUsed",
            "cursor:api",
            "Monthly · Other models",
            Some("Other models"),
        ),
    ] {
        let Some(used) = number(plan.get(field)) else {
            continue;
        };
        windows.push(UsageWindow {
            id: id.to_string(),
            kind: WindowKind::Monthly,
            label: label.to_string(),
            scope_label: scope.map(str::to_string),
            used_percent: clamp_percent(used),
            resets_at: end,
            duration_mins: mins,
            model_scope: Vec::new(),
        });
    }
    let mut balances = Vec::new();
    if windows.is_empty() {
        let used = dollars(plan.get("totalSpend"));
        let remaining = dollars(plan.get("remaining"));
        let limit = dollars(plan.get("limit"));
        if used.is_some() || remaining.is_some() || limit.is_some() {
            let mut balance = UsageBalance::new(
                "plan_usage",
                "Plan usage",
                BalanceUnit::Currency("USD".into()),
            );
            balance.used = used;
            balance.remaining = remaining;
            balance.limit = limit;
            balances.push(balance);
        }
    }
    UsageFigures {
        windows,
        balances,
        reset_credits: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::{BTreeMap, HashMap};

    fn env(overrides: &[(&str, &str)], parent: &[(&str, &str)]) -> EffectiveEnv {
        EffectiveEnv::with_parent(
            overrides
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>(),
            parent
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<HashMap<_, _>>(),
        )
    }

    fn jwt(claims: Value) -> String {
        use base64::Engine;
        let body = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
        format!("e30.{body}.sig")
    }

    fn api_key(var: &str) -> Option<NotApplicable> {
        Some(NotApplicable::ApiKey {
            var: var.to_string(),
        })
    }

    #[test]
    fn stores_follow_cursor_agent_per_platform() {
        let home = Path::new("/h");
        let path = |root: &str, parts: &[&str]| {
            parts
                .iter()
                .fold(PathBuf::from(root), |path, part| path.join(part))
        };
        let file = |root: &str, parts: &[&str]| Some(CliStore::File(path(root, parts)));
        // macOS: the keychain unless the file store is asked for.
        assert_eq!(
            cli_store_for(Platform::MacOs, None, Some(home), None, None),
            Some(CliStore::Keychain)
        );
        assert_eq!(
            cli_store_for(Platform::MacOs, Some("file"), Some(home), None, None),
            file("/h", &[".cursor", "auth.json"])
        );
        assert_eq!(
            cli_store_for(Platform::MacOs, Some("memory"), Some(home), None, None),
            Some(CliStore::Memory)
        );
        // Linux: XDG_CONFIG_HOME, else ~/.config (paseo test 330-344).
        assert_eq!(
            cli_store_for(Platform::Other, None, Some(home), None, Some("/x")),
            file("/x", &["cursor", "auth.json"])
        );
        assert_eq!(
            cli_store_for(Platform::Other, None, Some(home), None, None),
            file("/h", &[".config", "cursor", "auth.json"])
        );
        // Windows: %APPDATA%\Cursor\auth.json, APPDATA defaulting from home.
        assert_eq!(
            cli_store_for(Platform::Windows, None, Some(home), Some("/ad"), None),
            file("/ad", &["Cursor", "auth.json"])
        );
        assert_eq!(
            cli_store_for(Platform::Windows, None, Some(home), None, None),
            file("/h", &["AppData", "Roaming", "Cursor", "auth.json"])
        );
        // No home, no file to name.
        assert_eq!(cli_store_for(Platform::Other, None, None, None, None), None);
        let db = ["Cursor", "User", "globalStorage", "state.vscdb"];
        assert_eq!(
            ide_state_db_for(Platform::MacOs, Some(home), None, None),
            Some(
                path("/h", &["Library", "Application Support"])
                    .join(db.iter().collect::<PathBuf>())
            )
        );
        assert_eq!(
            ide_state_db_for(Platform::Other, Some(home), None, Some("/x")),
            Some(path("/x", &db))
        );
    }

    #[test]
    fn env_credentials_and_other_endpoints_are_not_the_subscription() {
        assert_eq!(not_subscription(&env(&[], &[])), None);
        for var in ["CURSOR_AUTH_TOKEN", "CURSOR_API_KEY", "GROK_BUILD_API_KEY"] {
            assert_eq!(not_subscription(&env(&[], &[(var, "k")])), api_key(var));
        }
        assert_eq!(
            not_subscription(&env(&[("CURSOR_API_ENDPOINT", "https://gw.example")], &[])),
            api_key("CURSOR_API_ENDPOINT")
        );
        assert_eq!(
            not_subscription(&env(&[], &[("CURSOR_API_BASE_URL", "http://127.0.0.1:9")])),
            api_key("CURSOR_API_BASE_URL")
        );
        // The production API written out is still the subscription.
        assert_eq!(
            not_subscription(&env(
                &[("CURSOR_API_ENDPOINT", "https://api2.cursor.sh/")],
                &[]
            )),
            None
        );
        // Subscription mode removes inherited keys at launch …
        let sub_mode = [("CURSOR_AUTH_MODE", "subscription")];
        assert_eq!(
            not_subscription(&env(
                &sub_mode,
                &[
                    ("CURSOR_API_KEY", "k"),
                    ("GROK_BUILD_API_KEY", "g"),
                    ("CURSOR_API_BASE_URL", "https://gw")
                ]
            )),
            None
        );
        // … but not CURSOR_AUTH_TOKEN, and not what the agent's env sets.
        assert_eq!(
            not_subscription(&env(&sub_mode, &[("CURSOR_AUTH_TOKEN", "t")])),
            api_key("CURSOR_AUTH_TOKEN")
        );
        assert_eq!(
            not_subscription(&env(
                &[
                    ("CURSOR_AUTH_MODE", "subscription"),
                    ("CURSOR_API_KEY", "k")
                ],
                &[]
            )),
            api_key("CURSOR_API_KEY")
        );
        // Custom mode removes only the Grok Build key.
        assert_eq!(
            not_subscription(&env(
                &[("CURSOR_AUTH_MODE", "custom")],
                &[("GROK_BUILD_API_KEY", "g")]
            )),
            None
        );
        // An empty override removes an inherited key.
        assert_eq!(
            not_subscription(&env(&[("CURSOR_API_KEY", "")], &[("CURSOR_API_KEY", "k")])),
            None
        );
    }

    #[test]
    fn tokens_skip_ciphertext_and_read_every_shape() {
        // paseo usage.test.ts 410-429 / 562-600: ciphertext is never sent.
        let encrypted = "cursor-safe-storage:v1:Y2lwaGVydGV4dA==";
        assert_eq!(
            parse_auth_file(r#"{"accessToken":"tok","refreshToken":"r"}"#),
            AuthFile::Token("tok".into())
        );
        assert_eq!(
            parse_auth_file(&format!(r#"{{"accessToken":"{encrypted}"}}"#)),
            AuthFile::Unreadable
        );
        assert_eq!(
            parse_auth_file(r#"{"storedIn":"os-secret-store"}"#),
            AuthFile::InSecretStore
        );
        assert_eq!(parse_auth_file("not json"), AuthFile::Unreadable);
        assert_eq!(
            parse_auth_file(r#"{"refreshToken":"r"}"#),
            AuthFile::Missing
        );
        assert_eq!(ide_token(Some(" tok "), None).as_deref(), Some("tok"));
        assert_eq!(
            ide_token(Some(encrypted), Some(r#"{"accessToken":"legacy"}"#)).as_deref(),
            Some("legacy")
        );
        assert_eq!(ide_token(Some(encrypted), Some("{broken")), None);
        assert_eq!(
            parse_cli_email(r#"{"authInfo":{"email":"a@example.com","displayName":"A"}}"#)
                .as_deref(),
            Some("a@example.com")
        );
        assert_eq!(parse_cli_email(r#"{"authInfo":{}}"#), None);
    }

    #[test]
    fn the_ide_database_is_read_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.vscdb");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);",
            )
            .unwrap();
            for (key, value) in [
                (IDE_TOKEN_KEY, "ide-token"),
                (IDE_EMAIL_KEY, "ide@example.com"),
                (IDE_MEMBERSHIP_KEY, "pro"),
            ] {
                conn.execute(
                    "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
                    [key, value],
                )
                .unwrap();
            }
        }
        let login = read_ide_state(&path).unwrap();
        assert_eq!(login.token, "ide-token");
        assert_eq!(login.source, LoginSource::Ide);
        assert_eq!(login.email.as_deref(), Some("ide@example.com"));
        assert_eq!(
            membership_label(login.membership.as_deref()).as_deref(),
            Some("Pro")
        );
        assert!(read_ide_state(&dir.path().join("missing.vscdb")).is_none());
    }

    #[test]
    fn the_subject_keys_the_account_across_token_refreshes() {
        let one = jwt(json!({"sub": "auth0|user_1", "exp": 1_800_000_000}));
        let two = jwt(json!({"sub": "auth0|user_1", "exp": 1_900_000_000}));
        let other = jwt(json!({"sub": "auth0|user_2"}));
        assert_eq!(fingerprint_of(&one), fingerprint_of(&two));
        assert_ne!(fingerprint_of(&one), fingerprint_of(&other));
        // Without a readable subject the token stands in.
        assert_ne!(fingerprint_of("opaque-a"), fingerprint_of("opaque-b"));
        let claims = token_claims(&one);
        assert_eq!(claims.subject.as_deref(), Some("auth0|user_1"));
        assert_eq!(claims.expires_at.unwrap().timestamp(), 1_800_000_000);
        assert_eq!(token_claims("not-a-jwt"), TokenClaims::default());
    }

    #[test]
    fn usage_maps_the_reported_pools_to_the_billing_cycle() {
        // paseo usage-reported-pools.test.ts 7-38 (Pro), cycle end from
        // t3code usageLimits.test.ts 13 (milliseconds as a string).
        let body: Value = serde_json::from_str(include_str!("fixtures/cursor_usage.json")).unwrap();
        let figures = parse_usage(&body);
        let ids: Vec<&str> = figures.windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["monthly", "cursor:auto", "cursor:api"]);
        assert!((figures.windows[0].used_percent - 11.54949494949495).abs() < 1e-9);
        assert!((figures.windows[2].used_percent - 35.46666666666667).abs() < 1e-9);
        let reset = figures.windows[0].resets_at.unwrap();
        assert_eq!(
            reset,
            DateTime::parse_from_rfc3339("2026-09-20T03:53:06Z")
                .unwrap()
                .with_timezone(&Utc)
        );
        assert_eq!(figures.windows[0].duration_mins, Some(30 * 24 * 60));
        assert!(figures
            .windows
            .iter()
            .all(|w| w.kind == WindowKind::Monthly));
        // Bonus spend is not an overage: no balance beside the pools.
        assert!(figures.balances.is_empty());
    }

    #[test]
    fn zero_is_kept_and_absent_pools_are_not_invented() {
        // paseo usage-reported-pools.test.ts 66-72.
        let figures = parse_usage(&json!({
            "planUsage": {"totalPercentUsed": "0", "autoPercentUsed": null}
        }));
        assert_eq!(figures.windows.len(), 1);
        assert_eq!(figures.windows[0].used_percent, 0.0);
        assert_eq!(figures.windows[0].resets_at, None);
        assert_eq!(figures.windows[0].duration_mins, None);
    }

    #[test]
    fn dollars_only_without_percentages_and_bad_dates_are_dropped() {
        // paseo usage.test.ts 147-183 and usage-reported-pools.test.ts 74-80.
        let figures = parse_usage(&json!({
            "planUsage": {"totalSpend": "1500", "includedSpend": "1000", "bonusSpend": "500", "remaining": "2500", "limit": "4000"},
            "billingCycleStart": "2026-01-14T12:42:14.000Z",
            "billingCycleEnd": "not-a-date"
        }));
        assert!(figures.windows.is_empty());
        let balance = &figures.balances[0];
        assert_eq!(balance.id, "plan_usage");
        assert_eq!(balance.unit, BalanceUnit::Currency("USD".into()));
        assert_eq!(balance.used, Some(15.0));
        assert_eq!(balance.remaining, Some(25.0));
        assert_eq!(balance.limit, Some(40.0));
        // No plan at all: nothing to show.
        assert!(parse_usage(&json!({"billingCycleEnd": null})).is_empty());
        assert!(parse_usage(&json!({"planUsage": {}})).is_empty());
    }

    #[test]
    fn dpapi_envelope_validates_version_and_base64() {
        assert_eq!(
            parse_dpapi_envelope(r#"{"version":1,"dpapi":"AQID"}"#).ok(),
            Some(vec![1, 2, 3])
        );
        for bad in [
            "not-json",
            "[]",
            r#"{"version":2,"dpapi":"AQID"}"#,
            r#"{"version":1,"dpapi":""}"#,
            r#"{"version":1,"dpapi":"!!!not-base64!!!"}"#,
            r#"{"version":1}"#,
        ] {
            assert!(
                matches!(parse_dpapi_envelope(bad), Err(NoLogin::Unreadable)),
                "expected Unreadable for {bad}"
            );
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_dpapi_auth_file_decrypts_and_reads_token() {
        use base64::Engine;
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Cryptography::{
            CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        };

        let dir = tempfile::tempdir().unwrap();
        let auth_json = dir.path().join("auth.json");
        let auth_dpapi = dir.path().join("auth.dpapi");
        std::fs::write(&auth_json, r#"{"storedIn":"os-secret-store"}"#).unwrap();

        // Missing auth.dpapi keeps the honest InSecretStore error.
        let loc = CursorLocation {
            cli_store: CliStore::File(auth_json.clone()),
            cli_config: None,
            ide_state_db: None,
        };
        assert!(matches!(
            read_login(&loc).await,
            Err(NoLogin::InSecretStore)
        ));

        // Encrypt a realistic cursor-agent credential payload with CurrentUser DPAPI.
        let payload = br#"{"accessToken":"tok_dpapi_roundtrip","refreshToken":"ref_1"}"#;
        let in_blob = CRYPT_INTEGER_BLOB {
            cbData: payload.len() as u32,
            pbData: payload.as_ptr().cast_mut(),
        };
        let mut out_blob = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        // SAFETY: `in_blob` points to `payload`; `out_blob` is freed via `LocalFree`.
        let ok = unsafe {
            CryptProtectData(
                &in_blob,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out_blob,
            )
        };
        assert_ne!(ok, 0, "CryptProtectData failed");
        let ciphertext = unsafe {
            let bytes =
                std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec();
            LocalFree(out_blob.pbData.cast());
            bytes
        };
        let envelope = json!({
            "version": 1,
            "dpapi": base64::engine::general_purpose::STANDARD.encode(&ciphertext),
        });
        std::fs::write(&auth_dpapi, envelope.to_string()).unwrap();

        let login = read_login(&loc).await.expect("should decrypt auth.dpapi");
        assert_eq!(login.token, "tok_dpapi_roundtrip");
        assert_eq!(login.source, LoginSource::Cli);

        // Corrupt ciphertext fails cleanly as Unreadable (does not silently fall back).
        std::fs::write(&auth_dpapi, r#"{"version":1,"dpapi":"AQIDBA=="}"#).unwrap();
        assert!(matches!(read_login(&loc).await, Err(NoLogin::Unreadable)));
    }
}
