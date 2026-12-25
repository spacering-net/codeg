//! Sign-in and auth status for the settings page: Antigravity, Cursor, Qoder, Codex device code.

use super::*;

/// The environment a real Antigravity launch would compose from the STORED row.
///
/// The read error is PROPAGATED, unlike the `.ok().flatten()` the pi trust path
/// uses. Treating a failed read as "no row" would not merely lose the method —
/// it would hand the caller an empty environment, which would point the
/// browser-free sign-in at the default `~/.gemini` rather than the relocated
/// `GEMINI_HOME` a session uses.
pub(super) async fn antigravity_runtime_env(db: &AppDatabase) -> Result<BTreeMap<String, String>, AcpError> {
    let setting = agent_setting_service::get_by_agent_type(&db.conn, AgentType::Antigravity)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;
    let local_config_json = load_agent_local_config_json(
        AgentType::Antigravity,
        &setting_env_overlay(setting.as_ref()),
    );
    Ok(build_runtime_env_from_setting(
        AgentType::Antigravity,
        setting.as_ref(),
        local_config_json.as_deref(),
    ))
}

/// Start a browser-free Antigravity sign-in and hand back the link to open.
///
/// For headless deployments (codeg on a server with no desktop), where the
/// CLI cannot open a browser itself: drives `agy acp --login`, which prints a
/// consent link and waits for the pasted code. Personal Google accounts only.
/// See [`crate::acp::antigravity_login`].
#[codeg_macros::boxed_async]
pub async fn acp_antigravity_login_start_core(
    db: &AppDatabase,
    method_id: String,
) -> Result<crate::acp::antigravity_login::AntigravityLoginStart, AcpError> {
    let runtime_env = antigravity_runtime_env(db).await?;
    crate::acp::antigravity_login::start(&runtime_env, method_id.trim()).await
}

/// Deliver the pasted authorization code (or landing-page address) to the
/// waiting `agy acp --login`, completing the sign-in started by
/// [`acp_antigravity_login_start_core`].
#[codeg_macros::boxed_async]
pub async fn acp_antigravity_login_finish_core(
    handle: String,
    redirect: String,
) -> Result<crate::acp::antigravity_login::AntigravityLoginOutcome, AcpError> {
    crate::acp::antigravity_login::finish(handle.trim(), &redirect).await
}

/// Abandon a pending browser-free sign-in and stop its agent process.
pub async fn acp_antigravity_login_cancel_core(handle: String) -> Result<(), AcpError> {
    crate::acp::antigravity_login::cancel(handle.trim()).await
}

/// Sign Antigravity out through the CLI's own ACP `logout`.
///
/// `agy acp` owns the credential store (the system keyring, or its file
/// fallback), so codeg does not delete tokens itself. What it does need from
/// codeg is quiescing this agent first, and keeping it quiesced: a live
/// Antigravity process caches OAuth credentials in memory and writes them back
/// on a silent refresh, which would restore the account being signed out of.
/// The lockout is taken BEFORE the connections are enumerated and held across
/// the `logout`, so a session cannot be spawned into the window and inherit
/// the credential being erased.
#[codeg_macros::boxed_async]
pub async fn acp_antigravity_sign_out_core(
    db: &AppDatabase,
    connection_manager: &crate::acp::manager::ConnectionManager,
) -> Result<(), AcpError> {
    let runtime_env = antigravity_runtime_env(db).await?;

    // Before the enumeration, and held across the `logout`: a connection
    // spawned into that window would authenticate with the credential about to
    // be erased and then write it back at its next refresh.
    let _lockout = connection_manager.lock_out_new_connections().await;
    let disconnected = connection_manager
        .disconnect_by_agent_type(AgentType::Antigravity)
        .await;
    if disconnected > 0 {
        tracing::info!(target: "codeg_lib::commands::acp", "[ACP][Antigravity] sign-out ended {disconnected} live connection(s)");
    }

    let signed_out = crate::acp::antigravity_login::sign_out(&runtime_env).await;
    drop(_lockout);
    signed_out
}

/// The `qoder` binary codeg would launch: managed cache first, then the user's
/// own install (PATH / ~/.local/bin) — the same order as `build_agent`.
/// Outside Windows that install is the `qodercli` a launch resolves (see
/// [`npx_command_name`]): a `qoder` there can be Qoder IDE, which `status`
/// would open.
pub(super) async fn resolve_qoder_binary() -> Option<PathBuf> {
    if let Ok(Some((path, _))) =
        binary_cache::find_best_cached_binary_for_agent(AgentType::Qoder, "qoder")
    {
        return Some(path);
    }
    if cfg!(windows) {
        resolve_system_agent_binary("qoder")
    } else {
        resolve_npx_command_for(AgentType::Qoder, "qoder").await
    }
}

/// The Qoder agent's effective probe env: the saved env with the settings
/// form's live personal access token applied on top, so `status` reports on the
/// credential that is on screen rather than a stale saved one.
///
/// `PAT` is always materialized (empty when unset) so `run_qoder_probe` makes
/// an explicit set-or-remove decision — an inherited token from the user's dev
/// shell must not make the card claim an account that a launch would not use.
pub(super) async fn qoder_probe_env(db: &AppDatabase, personal_access_token: Option<&str>) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> =
        agent_setting_service::get_by_agent_type(&db.conn, AgentType::Qoder)
            .await
            .ok()
            .flatten()
            .and_then(|m| m.env_json)
            .and_then(|raw| serde_json::from_str::<BTreeMap<String, String>>(&raw).ok())
            .unwrap_or_default();
    if let Some(token) = personal_access_token {
        env.insert(
            "QODER_PERSONAL_ACCESS_TOKEN".to_string(),
            token.trim().to_string(),
        );
    }
    env.entry("QODER_PERSONAL_ACCESS_TOKEN".to_string())
        .or_default();
    env
}

/// Run a `qoder` subcommand with a timeout, capturing stdout.
pub(super) async fn run_qoder_probe(
    args: &[&str],
    timeout_secs: u64,
    extra_env: &BTreeMap<String, String>,
) -> Result<String, String> {
    let bin = resolve_qoder_binary()
        .await
        .ok_or_else(|| "qoder is not installed".to_string())?;
    let mut cmd = crate::process::tokio_command(&bin);
    cmd.args(args);
    for (key, value) in extra_env {
        if value.trim().is_empty() {
            // This process's env is inherited by the child; an empty value means
            // "ensure absent" so a stale inherited token can't leak in.
            cmd.env_remove(key);
        } else {
            cmd.env(key, value);
        }
    }
    let output = tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), cmd.output())
        .await
        .map_err(|_| format!("qoder {} timed out", args.join(" ")))?
        .map_err(|e| format!("failed to run qoder: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    if !output.status.success() && stdout.trim().is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("qoder {} failed: {}", args.join(" "), stderr.trim()));
    }
    Ok(stdout)
}

/// Probe `qoder status -o json` for the Qoder settings panel's auth card.
///
/// The CLI prints one flat object — `{logged_in, version, allow_byok, username,
/// email, avatar_url, user_type}` — so unlike the Cursor probe there is no
/// nested `userInfo` to unwrap. A parse failure is reported as `error` with
/// `logged_in: false`; the panel renders that as "could not check", not as
/// "signed out", so a CLI output change never reads as a lost session.
#[codeg_macros::boxed_async]
pub async fn acp_qoder_auth_status_core(
    db: &AppDatabase,
    personal_access_token: Option<String>,
) -> crate::acp::types::QoderAuthStatus {
    let binary_path = resolve_qoder_binary()
        .await
        .map(|p| p.to_string_lossy().to_string());
    if binary_path.is_none() {
        return crate::acp::types::QoderAuthStatus {
            installed: false,
            logged_in: false,
            username: None,
            email: None,
            user_type: None,
            version: None,
            allow_byok: None,
            error: None,
            binary_path: None,
        };
    }
    let extra_env = qoder_probe_env(db, personal_access_token.as_deref()).await;
    let failed = |error: Option<String>| crate::acp::types::QoderAuthStatus {
        installed: true,
        logged_in: false,
        username: None,
        email: None,
        user_type: None,
        version: None,
        allow_byok: None,
        error,
        binary_path: binary_path.clone(),
    };
    match run_qoder_probe(&["status", "-o", "json"], 30, &extra_env).await {
        Ok(stdout) => {
            // Scan to the first `{` so a leading log/update-notice line can't
            // break parsing.
            let json_start = stdout.find('{').unwrap_or(0);
            match serde_json::from_str::<serde_json::Value>(stdout[json_start..].trim()) {
                Ok(v) => {
                    let get_str = |key: &str| {
                        v.get(key)
                            .and_then(serde_json::Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    };
                    crate::acp::types::QoderAuthStatus {
                        installed: true,
                        logged_in: v
                            .get("logged_in")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false),
                        username: get_str("username"),
                        email: get_str("email"),
                        user_type: get_str("user_type"),
                        version: get_str("version"),
                        // The CLI emits 0/1 here rather than a JSON boolean.
                        allow_byok: v
                            .get("allow_byok")
                            .and_then(|b| {
                                b.as_bool().or_else(|| b.as_i64().map(|n| n != 0))
                            }),
                        error: None,
                        binary_path: binary_path.clone(),
                    }
                }
                Err(e) => crate::acp::types::QoderAuthStatus {
                    error: Some(format!(
                        "unexpected status output: {e}: {}",
                        truncate_probe_output(&stdout)
                    )),
                    ..failed(None)
                },
            }
        }
        Err(err) => failed(Some(err)),
    }
}

/// The cursor-agent binary codeg would launch: managed cache first, then the
/// user's own install (PATH / ~/.local/bin) — the same order as `build_agent`.
pub(super) fn resolve_cursor_binary() -> Option<PathBuf> {
    if let Ok(Some((path, _))) =
        binary_cache::find_best_cached_binary_for_agent(AgentType::Cursor, "cursor-agent")
    {
        return Some(path);
    }
    resolve_system_agent_binary("cursor-agent")
}

/// The Cursor agent's effective probe env: the saved env (env_json) with the
/// settings form's live API key applied on top, so `status` / `models` test
/// exactly the credential on screen rather than a stale saved value.
///
/// `api_key` is the form value — `Some(key)` in API-key mode, `Some("")` in
/// subscription mode to force (and verify) the browser-login credential.
/// `CURSOR_API_KEY` is always materialized (empty when unset) so
/// `run_cursor_probe` makes an explicit set-or-remove decision and a stale
/// inherited key can never leak in and produce a bogus "invalid API key".
/// `CURSOR_API_BASE_URL` is always cleared — the CLI has no custom-endpoint
/// support, so a base URL is never a valid probe input.
pub(super) async fn cursor_probe_env(db: &AppDatabase, api_key: Option<&str>) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> =
        agent_setting_service::get_by_agent_type(&db.conn, AgentType::Cursor)
            .await
            .ok()
            .flatten()
            .and_then(|m| m.env_json)
            .and_then(|raw| serde_json::from_str::<BTreeMap<String, String>>(&raw).ok())
            .unwrap_or_default();
    if let Some(key) = api_key {
        env.insert("CURSOR_API_KEY".to_string(), key.trim().to_string());
    }
    // Materialize the key so an unset one becomes an explicit empty ⇒ removed.
    env.entry("CURSOR_API_KEY".to_string()).or_default();
    // cursor-agent reads this ahead of `CURSOR_API_KEY` (see
    // `apply_cursor_env_policy`); unless the agent's own env sets it, an
    // inherited one is removed.
    env.entry(crate::acp::connection::CURSOR_GROK_API_KEY_ENV.to_string())
        .or_default();
    // Scrub any stale base URL (legacy env_json row or inherited dev-shell
    // export): empty ⇒ removed by run_cursor_probe.
    env.insert("CURSOR_API_BASE_URL".to_string(), String::new());
    env
}

/// Run a cursor-agent subcommand with a timeout, capturing stdout.
pub(super) async fn run_cursor_probe(
    args: &[&str],
    timeout_secs: u64,
    extra_env: &BTreeMap<String, String>,
) -> Result<String, String> {
    let bin = resolve_cursor_binary().ok_or_else(|| "cursor-agent is not installed".to_string())?;
    let mut cmd = crate::process::tokio_command(&bin);
    cmd.args(args);
    for (key, value) in extra_env {
        if value.trim().is_empty() {
            // This process's env is inherited by the child; an empty value means
            // "ensure absent" so a stale inherited CURSOR_API_KEY can't leak in.
            cmd.env_remove(key);
        } else {
            cmd.env(key, value);
        }
    }
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(timeout_secs),
        cmd.output(),
    )
    .await
    .map_err(|_| format!("cursor-agent {} timed out", args.join(" ")))?
    .map_err(|e| format!("failed to run cursor-agent: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    if !output.status.success() && stdout.trim().is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "cursor-agent {} failed: {}",
            args.join(" "),
            stderr.trim()
        ));
    }
    Ok(stdout)
}

/// The exact phrase `cursor-agent status` prints when it HAS a stored login but
/// could not use it: `gatherStatusInfo` calls `getMe` with the access token and
/// falls into this branch when that call throws, while still reporting
/// `isAuthenticated: true` (it decides that from token presence alone, never
/// from the token's `exp`).
///
/// Matched as a literal because it is one: the CLI emits these strings in
/// English regardless of locale, and they are what carries the difference
/// between "signed in" and "signed in with a credential that no longer works".
pub(super) const CURSOR_STATUS_UNVERIFIED_MARKER: &str = "unable to fetch user details";

/// Whether the login `cursor-agent status` reports actually worked against
/// Cursor's backend — see [`crate::acp::types::CursorAuthStatus::credential_verified`]
/// for why the two are not the same question.
///
/// Deliberately conservative: only the CLI's own "I could not reach the
/// backend with this token" branch counts as unverified. Every other shape —
/// user details present, details missing for some other reason, a field we do
/// not recognize — is left as verified, so an unfamiliar status output cannot
/// invent a login problem the user does not have.
pub(super) fn cursor_credential_verified(status: &serde_json::Value) -> Option<bool> {
    let authenticated = status
        .get("isAuthenticated")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if !authenticated {
        // Nothing to verify: the panel already renders this as "not signed in".
        return None;
    }
    let message = status
        .get("message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    Some(!message.contains(CURSOR_STATUS_UNVERIFIED_MARKER))
}

#[codeg_macros::boxed_async]
pub async fn acp_cursor_auth_status_core(
    db: &AppDatabase,
    api_key: Option<String>,
) -> crate::acp::types::CursorAuthStatus {
    let binary_path = resolve_cursor_binary().map(|p| p.to_string_lossy().to_string());
    if binary_path.is_none() {
        return crate::acp::types::CursorAuthStatus {
            installed: false,
            is_authenticated: false,
            raw_status: None,
            email: None,
            membership: None,
            error: None,
            binary_path: None,
            credential_verified: None,
        };
    }
    let extra_env = cursor_probe_env(db, api_key.as_deref()).await;
    match run_cursor_probe(&["status", "--format", "json"], 20, &extra_env).await {
        Ok(stdout) => {
            // The CLI prints one JSON object; scan to the first `{` so a
            // leading log line can't break parsing.
            let json_start = stdout.find('{').unwrap_or(0);
            match serde_json::from_str::<serde_json::Value>(stdout[json_start..].trim()) {
                Ok(v) => {
                    let get_str = |keys: &[&str]| {
                        keys.iter().find_map(|k| {
                            v.get(*k)
                                .and_then(serde_json::Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                        })
                    };
                    // Email is nested under `userInfo` in current CLI output;
                    // fall back to a top-level field for forward-compatibility.
                    let email = v
                        .get("userInfo")
                        .and_then(|u| u.get("email"))
                        .and_then(serde_json::Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .or_else(|| get_str(&["email", "userEmail", "user_email"]));
                    crate::acp::types::CursorAuthStatus {
                        installed: true,
                        is_authenticated: v
                            .get("isAuthenticated")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false),
                        raw_status: get_str(&["status", "message"]),
                        email,
                        membership: get_str(&["membershipType", "membership", "plan"]),
                        error: None,
                        binary_path: binary_path.clone(),
                        credential_verified: cursor_credential_verified(&v),
                    }
                }
                Err(e) => crate::acp::types::CursorAuthStatus {
                    installed: true,
                    is_authenticated: false,
                    raw_status: Some(truncate_probe_output(&stdout)),
                    email: None,
                    membership: None,
                    error: Some(format!("unexpected status output: {e}")),
                    binary_path: binary_path.clone(),
                    credential_verified: None,
                },
            }
        }
        Err(err) => crate::acp::types::CursorAuthStatus {
            installed: true,
            is_authenticated: false,
            raw_status: None,
            email: None,
            membership: None,
            error: Some(err),
            binary_path,
            credential_verified: None,
        },
    }
}

pub async fn acp_cursor_list_models_core(
    db: &AppDatabase,
    api_key: Option<String>,
) -> crate::acp::types::CursorModelsResult {
    let extra_env = cursor_probe_env(db, api_key.as_deref()).await;
    match run_cursor_probe(&["models"], 30, &extra_env).await {
        Ok(stdout) => {
            let (models, default_model) = parse_cursor_models(&stdout);
            crate::acp::types::CursorModelsResult {
                models,
                default_model,
                error: None,
            }
        }
        Err(err) => crate::acp::types::CursorModelsResult {
            models: Vec::new(),
            default_model: None,
            error: Some(err),
        },
    }
}

/// Parse `cursor-agent models` output. Each model line is
/// `<id> - <label> [(default)]` (e.g. `claude-opus-4-8-high - Opus 4.8 1M`,
/// `auto - Auto (default)`); a leading `Available models` header and blank
/// lines are skipped. Returns the entries in CLI order plus the default id.
pub(super) fn parse_cursor_models(stdout: &str) -> (Vec<crate::acp::types::CursorModelInfo>, Option<String>) {
    let mut models: Vec<crate::acp::types::CursorModelInfo> = Vec::new();
    let mut default_model = None;
    for line in stdout.lines() {
        let cleaned = strip_ansi(line);
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Split id from label on the first " - ". A line with no " - " is only
        // a model if it's a bare single-token id — otherwise it's prose (the
        // "Available models" header has a space, so it's skipped below).
        let (id_raw, label_raw) = trimmed.split_once(" - ").unwrap_or((trimmed, ""));
        let id = id_raw
            .trim()
            .trim_start_matches(['-', '*', '\u{2022}'])
            .trim();
        if id.is_empty() || id.contains(char::is_whitespace) {
            continue;
        }
        let is_default = label_raw.contains("(default)") || label_raw.contains("(current)");
        let label = label_raw
            .replace("(default)", "")
            .replace("(current)", "")
            .trim()
            .to_string();
        if is_default {
            default_model = Some(id.to_string());
        }
        if !models.iter().any(|m| m.id == id) {
            models.push(crate::acp::types::CursorModelInfo {
                id: id.to_string(),
                label,
                is_default,
            });
        }
    }
    (models, default_model)
}

/// Strip ANSI SGR escape sequences from CLI output.
pub(super) fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for esc in chars.by_ref() {
                    if esc.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

pub(super) fn truncate_probe_output(s: &str) -> String {
    let t = s.trim();
    if t.len() > 400 {
        format!("{}…", &t[..t.char_indices().take_while(|(i, _)| *i < 400).last().map(|(i, c)| i + c.len_utf8()).unwrap_or(400)])
    } else {
        t.to_string()
    }
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_cursor_auth_status(
    db: State<'_, AppDatabase>,
    api_key: Option<String>,
) -> Result<crate::acp::types::CursorAuthStatus, AcpError> {
    Ok(acp_cursor_auth_status_core(&db, api_key).await)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_qoder_auth_status(
    db: State<'_, AppDatabase>,
    personal_access_token: Option<String>,
) -> Result<crate::acp::types::QoderAuthStatus, AcpError> {
    Ok(acp_qoder_auth_status_core(&db, personal_access_token).await)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_cursor_list_models(
    db: State<'_, AppDatabase>,
    api_key: Option<String>,
) -> Result<crate::acp::types::CursorModelsResult, AcpError> {
    Ok(acp_cursor_list_models_core(&db, api_key).await)
}

/// Start a browser-free Antigravity sign-in for a machine with no desktop.
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_antigravity_login_start(
    db: tauri::State<'_, AppDatabase>,
    method_id: String,
) -> Result<crate::acp::antigravity_login::AntigravityLoginStart, AcpError> {
    acp_antigravity_login_start_core(&db, method_id).await
}

/// Complete a browser-free Antigravity sign-in from the address the user's
/// browser was redirected to.
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_antigravity_login_finish(
    handle: String,
    redirect: String,
) -> Result<crate::acp::antigravity_login::AntigravityLoginOutcome, AcpError> {
    acp_antigravity_login_finish_core(handle, redirect).await
}

/// Abandon a pending browser-free Antigravity sign-in.
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_antigravity_login_cancel(handle: String) -> Result<(), AcpError> {
    acp_antigravity_login_cancel_core(handle).await
}

/// Clear the Antigravity credential so another account can be signed in.
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_antigravity_sign_out(
    db: tauri::State<'_, AppDatabase>,
    manager: tauri::State<'_, crate::acp::manager::ConnectionManager>,
) -> Result<(), AcpError> {
    acp_antigravity_sign_out_core(&db, &manager).await
}

// ─── Codex Device Code OAuth ───

pub(super) const CODEX_OAUTH_ISSUER: &str = "https://auth.openai.com";
pub(super) const CODEX_OAUTH_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexDeviceCodeResponse {
    pub user_code: String,
    pub verification_url: String,
    pub device_auth_id: String,
    pub interval: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexDeviceCodePollResult {
    pub status: String,
    pub message: Option<String>,
    pub id_token: Option<String>,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub account_id: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct DeviceCodeUserCodeResp {
    pub(super) device_auth_id: String,
    #[serde(alias = "usercode")]
    pub(super) user_code: String,
    #[serde(
        default = "default_interval",
        deserialize_with = "deserialize_interval"
    )]
    pub(super) interval: u64,
}

pub(super) fn default_interval() -> u64 {
    5
}

pub(super) fn extract_jwt_account_id(jwt: &str) -> Option<String> {
    let payload = jwt.split('.').nth(1)?;
    let decoded =
        base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, payload).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    value
        .get("https://api.openai.com/auth")
        .and_then(|auth| auth.get("chatgpt_account_id"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

pub(super) fn deserialize_interval<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de;
    let value = serde_json::Value::deserialize(deserializer)?;
    match &value {
        serde_json::Value::Number(n) => n
            .as_u64()
            .ok_or_else(|| de::Error::custom(format!("invalid interval number: {n}"))),
        serde_json::Value::String(s) => s.trim().parse::<u64>().map_err(de::Error::custom),
        _ => Err(de::Error::custom(format!(
            "unexpected interval type: {value}"
        ))),
    }
}

#[derive(Deserialize)]
pub(super) struct DeviceCodeTokenResp {
    pub(super) authorization_code: String,
    #[allow(dead_code)]
    pub(super) code_challenge: String,
    pub(super) code_verifier: String,
}

#[derive(Deserialize)]
pub(super) struct OAuthTokenResp {
    pub(super) id_token: String,
    pub(super) access_token: String,
    pub(super) refresh_token: String,
}

#[codeg_macros::boxed_async]
pub async fn codex_request_device_code_core() -> Result<CodexDeviceCodeResponse, AcpError> {
    let client = reqwest::Client::new();
    let url = format!("{CODEX_OAUTH_ISSUER}/api/accounts/deviceauth/usercode");
    let body = serde_json::json!({ "client_id": CODEX_OAUTH_CLIENT_ID });

    let resp = client
        .post(&url)
        .json(&body)
        .send()
        .await
        .map_err(|e| AcpError::protocol(format!("device code request failed: {e}")))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(AcpError::protocol(format!(
            "device code request returned {status}: {text}"
        )));
    }

    let raw_body = resp
        .text()
        .await
        .map_err(|e| AcpError::protocol(format!("read device code response failed: {e}")))?;
    let uc: DeviceCodeUserCodeResp = serde_json::from_str(&raw_body).map_err(|e| {
        AcpError::protocol(format!(
            "parse device code response failed: {e} | body: {raw_body}"
        ))
    })?;

    Ok(CodexDeviceCodeResponse {
        user_code: uc.user_code,
        verification_url: format!("{CODEX_OAUTH_ISSUER}/codex/device"),
        device_auth_id: uc.device_auth_id,
        interval: uc.interval,
    })
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn codex_request_device_code() -> Result<CodexDeviceCodeResponse, AcpError> {
    codex_request_device_code_core().await
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn codex_poll_device_code(
    device_auth_id: String,
    user_code: String,
) -> Result<CodexDeviceCodePollResult, AcpError> {
    codex_poll_device_code_core(device_auth_id, user_code).await
}

#[codeg_macros::boxed_async]
pub async fn codex_poll_device_code_core(
    device_auth_id: String,
    user_code: String,
) -> Result<CodexDeviceCodePollResult, AcpError> {
    let client = reqwest::Client::new();
    let poll_url = format!("{CODEX_OAUTH_ISSUER}/api/accounts/deviceauth/token");
    let poll_body = serde_json::json!({
        "device_auth_id": device_auth_id,
        "user_code": user_code,
    });

    let resp = client
        .post(&poll_url)
        .json(&poll_body)
        .send()
        .await
        .map_err(|e| AcpError::protocol(format!("device code poll failed: {e}")))?;

    if !resp.status().is_success() {
        return Ok(CodexDeviceCodePollResult {
            status: "pending".into(),
            message: None,
            id_token: None,
            access_token: None,
            refresh_token: None,
            account_id: None,
        });
    }

    let code_resp: DeviceCodeTokenResp = resp
        .json()
        .await
        .map_err(|e| AcpError::protocol(format!("parse poll response failed: {e}")))?;

    let redirect_uri = format!("{CODEX_OAUTH_ISSUER}/deviceauth/callback");
    let token_url = format!("{CODEX_OAUTH_ISSUER}/oauth/token");

    let token_resp = client
        .post(&token_url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(format!(
            "grant_type=authorization_code&code={}&redirect_uri={}&client_id={}&code_verifier={}",
            urlencoding::encode(&code_resp.authorization_code),
            urlencoding::encode(&redirect_uri),
            urlencoding::encode(CODEX_OAUTH_CLIENT_ID),
            urlencoding::encode(&code_resp.code_verifier),
        ))
        .send()
        .await
        .map_err(|e| AcpError::protocol(format!("token exchange failed: {e}")))?;

    if !token_resp.status().is_success() {
        let status = token_resp.status();
        let text = token_resp.text().await.unwrap_or_default();
        return Ok(CodexDeviceCodePollResult {
            status: "error".into(),
            message: Some(format!("token exchange returned {status}: {text}")),
            id_token: None,
            access_token: None,
            refresh_token: None,
            account_id: None,
        });
    }

    let tokens: OAuthTokenResp = token_resp
        .json()
        .await
        .map_err(|e| AcpError::protocol(format!("parse token response failed: {e}")))?;

    let account_id = extract_jwt_account_id(&tokens.id_token).unwrap_or_default();

    Ok(CodexDeviceCodePollResult {
        status: "success".into(),
        message: None,
        id_token: Some(tokens.id_token),
        access_token: Some(tokens.access_token),
        refresh_token: Some(tokens.refresh_token),
        account_id: Some(account_id),
    })
}
