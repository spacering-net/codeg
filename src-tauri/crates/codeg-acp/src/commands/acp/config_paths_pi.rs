//! pi's native config: agent dir and homes, settings / models / auth files, model catalog.

use super::*;

// ---------------------------------------------------------------------------
// Pi config helpers
//
// pi (the self-extensible coding agent) reads its model selection from
// `~/.pi/agent/settings.json` (`defaultProvider`, `defaultModel`,
// `defaultThinkingLevel` — plain strings) and its API keys from
// `~/.pi/agent/auth.json` (`{ "<provider>": { "type": "api_key", "key": ... } }`).
// codeg manages both NATIVE files directly (merge-writes that preserve every
// other key), mirroring how it manages Codex's `auth.json`/`config.toml`. The
// agent dir honors `PI_CODING_AGENT_DIR` so a custom pi install can be targeted.
// ---------------------------------------------------------------------------

/// Resolve pi's coding-agent dir from codeg's own environment:
/// `PI_CODING_AGENT_DIR` through pi's tilde rule, else `~/.pi/agent`. The same
/// resolver the history parser uses, so the two cannot drift.
pub fn pi_agent_dir() -> PathBuf {
    crate::parsers::pi::resolve_pi_agent_dir()
}

/// A variable as a launch with `runtime_env` sets it for its child. On Windows
/// names are case-insensitive — `pi_coding_agent_dir` in the per-agent env IS
/// the `PI_CODING_AGENT_DIR` pi reads — and when several spellings are present
/// the spawn applies them in the map's order, so the last one wins.
pub(super) fn launch_env_value<'a>(runtime_env: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    if cfg!(windows) {
        runtime_env
            .iter()
            .rev()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.as_str())
    } else {
        runtime_env.get(key).map(String::as_str)
    }
}

#[cfg(windows)]
pub const CHILD_HOME_KEY: &str = "USERPROFILE";
#[cfg(not(windows))]
pub const CHILD_HOME_KEY: &str = "HOME";

/// What `os.homedir()` answers in the pi child of a launch with `runtime_env` —
/// the home pi expands `~` against and puts its default `.pi/agent` under.
pub(super) fn pi_child_home(runtime_env: &BTreeMap<String, String>) -> PathBuf {
    pi_child_home_from(runtime_env, std::env::var_os(CHILD_HOME_KEY))
}

/// [`pi_child_home`] with codeg's own home variable (what the child inherits
/// when the launch leaves it alone) handed in.
///
/// Node takes `HOME` (`USERPROFILE` on Windows) verbatim whenever the child HAS
/// the variable — relative or even empty, which pi then resolves against its
/// cwd, the workspace — and asks the OS for the account's home only when it has
/// none: the launch removed it (a blank launch value) or codeg never had one.
pub(super) fn pi_child_home_from(
    runtime_env: &BTreeMap<String, String>,
    inherited: Option<std::ffi::OsString>,
) -> PathBuf {
    let variable = match launch_env_value(runtime_env, CHILD_HOME_KEY) {
        Some("") => None,
        Some(value) => Some(std::ffi::OsString::from(value)),
        None => inherited,
    };
    variable
        .map(PathBuf::from)
        .or_else(account_home_dir)
        // The OS has no home for this account either: pi cannot start then,
        // so no answer here can be wrong about a pi that runs.
        .unwrap_or_else(home_dir_or_default)
}

/// The account's home as the OS records it — Node's fallback without a home
/// variable: the passwd entry on unix.
#[cfg(unix)]
pub(super) fn account_home_dir() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0 as libc::c_char; 4096];
    loop {
        // SAFETY: `entry`, `buf` and `found` are live locals of the stated
        // sizes for the whole call, and `pw_dir` (which points into `buf`) is
        // copied out before `buf` is touched again.
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        let rc = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                &mut entry,
                buf.as_mut_ptr(),
                buf.len(),
                &mut found,
            )
        };
        if rc == libc::ERANGE && buf.len() < 1 << 20 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc != 0 || found.is_null() || entry.pw_dir.is_null() {
            return None;
        }
        let dir = unsafe { std::ffi::CStr::from_ptr(entry.pw_dir) };
        return Some(PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes())));
    }
}

/// The account's profile folder, which libuv falls back to on Windows.
#[cfg(not(unix))]
pub(super) fn account_home_dir() -> Option<PathBuf> {
    dirs::home_dir()
}

/// What `os.homedir()` answers in a Node child that inherits codeg's own
/// environment: `HOME` (`USERPROFILE` on Windows) when it is set, otherwise the
/// account's home. `dirs::home_dir()` gives the same answer on unix, but on
/// Windows it asks the OS for the profile folder and never reads `USERPROFILE`,
/// so a codeg started with `USERPROFILE` pointing elsewhere would name another
/// home than its Node children use.
pub(super) fn inherited_node_home_dir() -> PathBuf {
    node_home_from(std::env::var_os(CHILD_HOME_KEY))
}

/// [`inherited_node_home_dir`] with codeg's home variable handed in. An empty
/// value counts as unset: it names no folder codeg could manage.
pub(super) fn node_home_from(variable: Option<std::ffi::OsString>) -> PathBuf {
    variable
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(account_home_dir)
        .unwrap_or_else(home_dir_or_default)
}

/// Pi's agent dir as the pi CHILD of a launch with `runtime_env` resolves it —
/// before a relative value is anchored: pi starts with the session's workspace
/// as its cwd, so such a value names a directory inside THAT workspace.
///
/// Follows the spawn chain rather than one map: a non-empty `runtime_env` value
/// replaces codeg's, an exactly-empty one is `env_remove`d (pi then falls back
/// to its default instead of inheriting codeg's value), and an absent key
/// inherits codeg's own. `~` and the default expand against the child's home
/// ([`pi_child_home`]). Never trimmed: pi reads the raw value (`normalizePath`
/// expands `~` and nothing else).
pub(crate) fn pi_agent_dir_for_env(runtime_env: &BTreeMap<String, String>) -> PathBuf {
    pi_agent_dir_for_child(runtime_env, std::env::var_os("PI_CODING_AGENT_DIR"))
}

/// [`pi_agent_dir_for_env`] with codeg's own `PI_CODING_AGENT_DIR` (what the
/// child inherits when the launch leaves the key alone) handed in.
pub(super) fn pi_agent_dir_for_child(
    runtime_env: &BTreeMap<String, String>,
    inherited: Option<std::ffi::OsString>,
) -> PathBuf {
    let value = match launch_env_value(runtime_env, "PI_CODING_AGENT_DIR") {
        Some("") => None,
        Some(value) => Some(std::ffi::OsString::from(value)),
        None => inherited,
    };
    crate::parsers::pi::resolve_pi_agent_dir_from(value, Some(&pi_child_home(runtime_env)))
}

/// The per-agent env the launch path hands pi — where a BYO
/// `PI_CODING_AGENT_DIR` lives. The override only ever lands in the per-agent
/// env, never codeg's own process env, so reading `std::env` alone would
/// silently target the wrong agent dir for BYO-pi users.
///
/// Fails closed: when the setting cannot be read, guessing "no override" would
/// point every read AND write at the default profile — writing API keys into a
/// profile the sessions never open.
pub(super) async fn pi_runtime_env_from_db(db: &AppDatabase) -> Result<BTreeMap<String, String>, AcpError> {
    let setting = agent_setting_service::get_by_agent_type(&db.conn, AgentType::Pi)
        .await
        .map_err(|error| {
            AcpError::protocol(format!(
                "Cannot read Pi agent settings from the Codeg database: {error}. Check database access and retry; Pi profile files were not changed."
            ))
        })?;
    let local_config_json =
        load_agent_local_config_json(AgentType::Pi, &setting_env_overlay(setting.as_ref()));
    Ok(build_runtime_env_from_setting(
        AgentType::Pi,
        setting.as_ref(),
        local_config_json.as_deref(),
    ))
}

/// Settings have no workspace, and a relative agent dir names a different
/// directory in every workspace pi runs in (see [`pi_agent_dir_for_env`]),
/// so there is no single profile they could read or write. Refuse rather than
/// resolve it against codeg's own cwd, which no pi process ever uses.
pub(super) fn pi_settings_dir_checked(pi_dir: PathBuf) -> Result<PathBuf, AcpError> {
    if pi_dir.is_absolute() {
        Ok(pi_dir)
    } else {
        Err(AcpError::protocol(format!(
            "Pi agent directory must be absolute or start with ~/ before editing native settings \
             (this agent's pi uses \"{}\", relative to each workspace; check \
             PI_CODING_AGENT_DIR and HOME in its environment)",
            pi_dir.display()
        )))
    }
}

pub(super) async fn pi_settings_dir_from_db(db: &AppDatabase) -> Result<PathBuf, AcpError> {
    pi_settings_dir_checked(pi_agent_dir_for_env(&pi_runtime_env_from_db(db).await?))
}

/// The API key pi keeps for `provider` in its `auth.json`
/// (`{"<provider>": {"type": "api_key", "key": …}}`), if it keeps one.
pub async fn pi_stored_api_key(
    db: &AppDatabase,
    provider: &str,
) -> Result<Option<String>, AcpError> {
    let dir = pi_settings_dir_from_db(db).await?;
    Ok(pi_stored_api_key_at(&dir, provider))
}

pub(super) fn pi_stored_api_key_at(pi_dir: &Path, provider: &str) -> Option<String> {
    let auth = read_json_object_or_empty(&pi_dir.join("auth.json"));
    let entry = auth.get(provider)?;
    if entry.get("type").and_then(serde_json::Value::as_str) != Some("api_key") {
        return None;
    }
    entry
        .get("key")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(str::to_string)
}

/// Structured Pi config update from the settings UI. Writes pi's native files:
/// `settings.json` always (provider/model/thinking level), and `auth.json` only
/// when an API key is supplied (merge-preserving other providers).
#[derive(Debug, Clone)]
pub struct PiConfigUpdate {
    pub provider: String,
    pub model: String,
    pub thinking_level: Option<String>,
    pub api_key: Option<String>,
    /// When set (non-empty), `provider` is a custom / self-hosted provider: its
    /// definition is merge-written to `models.json` (`baseUrl` + `api`, with the
    /// chosen `model` folded into the provider's `models` array). `None` leaves
    /// `models.json` untouched (built-in provider).
    pub custom_base_url: Option<String>,
    /// Wire protocol for the custom provider (defaults to `openai-completions`).
    /// Ignored when `custom_base_url` is `None`.
    pub custom_api: Option<String>,
    /// Reasoning declaration for `model` inside the custom provider. `None` leaves
    /// whatever the model entry already declares untouched (built-in provider path,
    /// or a client that predates the control). Ignored when `custom_base_url` is
    /// `None` — a built-in model carries pi's own, more accurate declaration.
    pub model_reasoning: Option<PiModelReasoningSpec>,
    /// The custom provider's whole model list, when the panel sends one: its
    /// `models` become exactly these ids, `model` always among them. `None`
    /// adds `model` to whatever the list holds. Ignored without
    /// `custom_base_url`.
    pub custom_models: Option<Vec<String>>,
}

/// A model's reasoning capability as pi records it in `models.json`.
///
/// pi reads `reasoning: modelDef.reasoning ?? false`, and an undeclared model gets
/// `["off"]` as its entire thinking-level vocabulary — so every level the composer
/// sends is clamped straight back to `off`. `thinking_level_map` is pi's
/// `thinkingLevelMap`: `None` removes a level from the picker, `Some(value)` both
/// keeps it and sets the effort string pi sends to the provider.
///
/// The panel owns the derivation (`src/lib/pi-thinking.ts`) so the availability rules
/// live in exactly one place; this side only validates the level names and writes.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PiModelReasoningSpec {
    pub reasoning: bool,
    #[serde(default)]
    pub thinking_level_map: BTreeMap<String, Option<String>>,
}

/// pi's fixed thinking-level vocabulary (`EXTENDED_THINKING_LEVELS` in pi-ai).
/// `getSupportedThinkingLevels` only ever walks these seven, so a
/// `thinkingLevelMap` key outside the list is dead weight in `models.json` that
/// no picker will ever offer.
pub(super) const PI_THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// `raw` past a leading UTF-8 byte-order mark, which pi strips from its files
/// before parsing them and serde_json rejects.
pub(super) fn without_bom(raw: &str) -> &str {
    raw.strip_prefix('\u{feff}').unwrap_or(raw)
}

/// Read a JSON file into an owned object map, returning an empty map when the
/// file is absent, unreadable, or does not parse to a JSON object. For showing
/// what is there only: a save starts from [`json_to_change`]. A leading
/// byte-order mark is not corruption: pi reads past it, and so does this.
pub(super) fn read_json_object_or_empty(path: &Path) -> serde_json::Map<String, serde_json::Value> {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(without_bom(&raw)).ok())
        .and_then(|value| match value {
            serde_json::Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default()
}

/// Pretty-print a JSON object (with a trailing newline) to `path`, creating the
/// parent directory if needed.
pub(super) fn write_json_object_pretty(
    path: &Path,
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), AcpError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| AcpError::protocol(format!("create pi config directory failed: {e}")))?;
    }
    let mut text = serde_json::to_string_pretty(&serde_json::Value::Object(obj.clone()))
        .map_err(|e| AcpError::protocol(format!("serialize pi config failed: {e}")))?;
    text.push('\n');
    fs::write(path, text)
        .map_err(|e| AcpError::protocol(format!("write pi config failed: {e}")))?;
    Ok(())
}

/// Make a custom provider's `models` exactly `ids`, `model_id` always among
/// them: an entry that stays keeps every field it had, a new one is
/// `{id, name: id}`. Every entry written is one pi's schema accepts — pi drops
/// the whole of `models.json`, every custom provider with it, over a single
/// invalid entry — so one without an `id` (already invalid) goes.
pub(super) fn set_pi_custom_models(
    entry: &mut serde_json::Map<String, serde_json::Value>,
    ids: &[String],
    model_id: &str,
) {
    let mut existing: HashMap<String, serde_json::Value> = HashMap::new();
    if let Some(serde_json::Value::Array(items)) = entry.remove("models") {
        for item in items {
            if let Some(id) = item.get("id").and_then(serde_json::Value::as_str) {
                existing.entry(id.to_string()).or_insert(item);
            }
        }
    }
    let mut wanted: Vec<String> = Vec::new();
    for id in ids.iter().map(|id| id.trim()).chain([model_id]) {
        if !id.is_empty() && !wanted.iter().any(|w| w == id) {
            wanted.push(id.to_string());
        }
    }
    let models = wanted
        .into_iter()
        .map(|id| {
            existing
                .remove(&id)
                .unwrap_or_else(|| serde_json::json!({ "id": id, "name": id }))
        })
        .collect();
    entry.insert("models".to_string(), serde_json::Value::Array(models));
}

/// Upsert `model_id` into a custom provider's `models` array, applying `reasoning`
/// when the panel sent one.
///
/// Merge-preserving by design: a model the user hand-tuned in `models.json` keeps its
/// `cost` / `contextWindow` / `headers` / `compat` / renamed `name`, because those are
/// fields codeg's form has no opinion about. Only the reasoning keys are re-authored.
///
/// The upsert also fixes the older skip-if-present behaviour, under which re-saving an
/// already-listed model wrote nothing at all — the reason a reasoning declaration could
/// never reach an existing entry.
pub(super) fn apply_pi_custom_model(
    entry: &mut serde_json::Map<String, serde_json::Value>,
    model_id: &str,
    reasoning: Option<&PiModelReasoningSpec>,
) {
    let mut models = match entry.remove("models") {
        Some(serde_json::Value::Array(arr)) => arr,
        _ => Vec::new(),
    };

    let existing = models.iter_mut().find_map(|item| {
        let obj = item.as_object_mut()?;
        (obj.get("id").and_then(serde_json::Value::as_str) == Some(model_id)).then_some(obj)
    });
    let model_obj = match existing {
        Some(obj) => obj,
        None => {
            let mut fresh = serde_json::Map::new();
            fresh.insert("id".to_string(), model_id.into());
            fresh.insert("name".to_string(), model_id.into());
            models.push(serde_json::Value::Object(fresh));
            models
                .last_mut()
                .and_then(serde_json::Value::as_object_mut)
                .expect("just pushed an object")
        }
    };

    if let Some(spec) = reasoning {
        model_obj.insert("reasoning".to_string(), spec.reasoning.into());
        // An empty map means "pi's defaults" — drop the key rather than write `{}`,
        // which reads as a declaration but constrains nothing.
        let map: serde_json::Map<String, serde_json::Value> = spec
            .thinking_level_map
            .iter()
            // A name pi does not know would make pi reject the level with
            // `invalidParams`; drop it rather than let it reach disk.
            .filter(|(level, _)| PI_THINKING_LEVELS.contains(&level.as_str()))
            .map(|(level, value)| {
                let value = match value {
                    Some(wire) => serde_json::Value::String(wire.clone()),
                    None => serde_json::Value::Null,
                };
                (level.clone(), value)
            })
            .collect();
        if map.is_empty() {
            model_obj.remove("thinkingLevelMap");
        } else {
            model_obj.insert(
                "thinkingLevelMap".to_string(),
                serde_json::Value::Object(map),
            );
        }
    }

    entry.insert("models".to_string(), serde_json::Value::Array(models));
}

/// One built-in model's thinking capability, as pi's own model registry reports
/// it (`get_available_models`). Only these fields cross the settings API
/// boundary — a registry entry also carries base URLs and headers.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PiModelCapability {
    pub provider: String,
    pub id: String,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub thinking_level_map: BTreeMap<String, Option<String>>,
}

/// Whether pi answered the catalog query, and if not, why. The settings panel
/// words its hint from this: "pi does not list this model" is only true when pi
/// actually answered.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PiCatalogStatus {
    /// pi answered. Its list covers only providers it has credentials for.
    Ok,
    /// The configured pi command does not resolve to an executable.
    NotFound,
    /// A relative command or agent dir names a different file in every workspace
    /// pi runs in, and this query has no workspace.
    RelativePath,
    /// pi started but gave no usable answer (exited, refused, or unparseable).
    Failed,
    /// pi did not answer before the deadline.
    TimedOut,
}

/// pi's model catalog for the settings panel: `models` is empty unless `status`
/// is [`PiCatalogStatus::Ok`].
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PiModelCatalog {
    pub status: PiCatalogStatus,
    pub models: Vec<PiModelCapability>,
}

impl PiModelCatalog {
    pub(super) fn unavailable(status: PiCatalogStatus) -> Self {
        Self {
            status,
            models: Vec::new(),
        }
    }
}

/// Read one line of pi's RPC output: `None` for anything that is not the answer
/// to the catalog request (pi may emit other lines first), `Some(Err(()))` for
/// an answer that refuses or cannot be read, `Some(Ok(models))` otherwise.
pub(super) fn parse_pi_model_capabilities(line: &str) -> Option<Result<Vec<PiModelCapability>, ()>> {
    let response: serde_json::Value = serde_json::from_str(line).ok()?;
    if response.get("id")?.as_str()? != "codeg-models"
        || response.get("type")?.as_str()? != "response"
        || response.get("command")?.as_str()? != "get_available_models"
    {
        return None;
    }
    if response.get("success").and_then(serde_json::Value::as_bool) != Some(true) {
        return Some(Err(()));
    }
    Some(
        response
            .get("data")
            .and_then(|data| data.get("models"))
            .and_then(|models| serde_json::from_value(models.clone()).ok())
            .ok_or(()),
    )
}

/// Ask pi itself for its model catalog — `pi` is the copy a session would run,
/// with a session's agent dir — without a session, a prompt, or the network.
pub(super) async fn query_pi_model_catalog(
    pi: Option<crate::readiness::UsedCopy>,
    runtime_env: &BTreeMap<String, String>,
    deadline: Duration,
) -> PiModelCatalog {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    // The query has no workspace, and a relative agent dir names a different
    // folder in every workspace pi runs in. Decline rather than resolve it
    // against the query's own scratch cwd.
    if !pi_agent_dir_for_env(runtime_env).is_absolute() {
        return PiModelCatalog::unavailable(PiCatalogStatus::RelativePath);
    }
    let Some(pi) = pi else {
        return PiModelCatalog::unavailable(PiCatalogStatus::NotFound);
    };
    // A private, empty working directory: pi runs where no repository or other
    // user put anything. Kept alive until the child is reaped below.
    let Ok(query_dir) = tempfile::Builder::new()
        .prefix("codeg-pi-catalog-")
        .tempdir()
    else {
        return PiModelCatalog::unavailable(PiCatalogStatus::Failed);
    };
    let mut command = crate::process::tokio_command(&pi.program);
    command
        .args([
            "--mode",
            "rpc",
            // Without it, pi's RPC mode starts a background model refresh that
            // renews EXPIRED OAuth logins (rotating the refresh token), and it
            // exits on stdin EOF without waiting for that — so a query this short
            // could cut a token rotation off mid-flight. Offline, pi still lists
            // the same models from its registry and auth store.
            "--offline",
            "--no-session",
            "--no-extensions",
            "--no-skills",
            "--no-prompt-templates",
            "--no-context-files",
            "--no-approve",
        ])
        .current_dir(query_dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    // The launch convention: an exactly-empty value removes the variable.
    for (key, value) in runtime_env {
        if value.is_empty() {
            command.env_remove(key);
        } else {
            command.env(key, value);
        }
    }
    command.envs(pi.extra_env);
    let Ok(mut child) = command.spawn() else {
        return PiModelCatalog::unavailable(PiCatalogStatus::Failed);
    };
    let query = async {
        let mut stdin = child.stdin.take()?;
        stdin
            .write_all(b"{\"id\":\"codeg-models\",\"type\":\"get_available_models\"}\n")
            .await
            .ok()?;
        stdin.flush().await.ok()?;
        let stdout = child.stdout.take()?;
        let mut lines = BufReader::new(stdout.take(8 * 1024 * 1024)).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(answer) = parse_pi_model_capabilities(&line) {
                return Some(answer);
            }
        }
        None
    };
    let result = tokio::time::timeout(deadline, query).await;
    if tokio::time::timeout(Duration::from_secs(1), child.wait())
        .await
        .is_err()
    {
        let _ = child.start_kill();
        let _ = child.wait().await;
    }
    match result {
        Err(_) => PiModelCatalog::unavailable(PiCatalogStatus::TimedOut),
        Ok(Some(Ok(models))) => PiModelCatalog {
            status: PiCatalogStatus::Ok,
            models,
        },
        Ok(_) => PiModelCatalog::unavailable(PiCatalogStatus::Failed),
    }
}

#[codeg_macros::boxed_async]
pub async fn list_pi_model_catalog_core(db: &AppDatabase, data_dir: &Path) -> PiModelCatalog {
    let env = build_runtime_env_for_agent(db, AgentType::Pi, None, data_dir, true).await;
    pi_models_with(env).await
}

/// [`list_pi_model_catalog_core`] as Pi has it in a terminal.
#[codeg_macros::boxed_async]
pub(crate) async fn pi_models_in_terminal(db: &AppDatabase, data_dir: &Path) -> PiModelCatalog {
    let env = build_runtime_env_for_agent(db, AgentType::Pi, None, data_dir, true).await;
    pi_models_with(env.map(|env| as_in_terminal(AgentType::Pi, env))).await
}

async fn pi_models_with(env: Result<BTreeMap<String, String>, AcpError>) -> PiModelCatalog {
    let Ok(env) = env else {
        return PiModelCatalog::unavailable(PiCatalogStatus::Failed);
    };
    let pi = located_native(AgentType::Pi).await;
    query_pi_model_catalog(pi, &env, Duration::from_secs(12)).await
}

/// Apply a structured Pi config update to pi's native files. Validates the whole
/// request before any write: provider/model must be non-empty after trim and the
/// API key must not contain newlines (it lands verbatim in a JSON string), and
/// the files it changes must be ones it can read. Writes `settings.json` first
/// (merge-preserving), then `auth.json` only when an API key is supplied. Ensures
/// the settings row exists, then emits the agents-updated event so the settings
/// panel refreshes.
#[codeg_macros::boxed_async]
pub async fn acp_update_pi_config_core(
    update: PiConfigUpdate,
    db: &AppDatabase,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    // ---- Validate (no writes yet) ----
    let provider = update.provider.trim();
    if provider.is_empty() {
        return Err(AcpError::protocol("pi provider is required"));
    }
    let model = update.model.trim();
    if model.is_empty() {
        return Err(AcpError::protocol("pi model is required"));
    }
    let thinking_level = update
        .thinking_level
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let api_key = update
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(key) = api_key {
        if key.contains('\n') || key.contains('\r') {
            return Err(AcpError::protocol(
                "pi API key must not contain line breaks",
            ));
        }
    }

    // The profile sessions will read: resolved (and refused if unknowable) before
    // anything is written anywhere.
    let pi_dir = pi_settings_dir_from_db(db).await?;

    // Ensure the settings row exists (mirrors the kimi flow) so the agent shows
    // up as configured/enabled in the DB-backed settings list.
    let default = agent_setting_service::AgentDefaultInput {
        agent_type: AgentType::Pi,
        registry_id: registry::registry_id_for(AgentType::Pi).to_string(),
        default_sort_order: i32::MAX / 2,
    };
    agent_setting_service::ensure_defaults(&db.conn, &[default])
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;

    let custom_base_url = update
        .custom_base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // Every file that changes, read before the first is written: one that
    // refuses the change leaves the others as they were.
    let settings_path = pi_dir.join("settings.json");
    let auth_path = pi_dir.join("auth.json");
    let models_path = pi_dir.join("models.json");
    let mut settings = json_to_change(&settings_path)?;
    let auth = api_key.map(|_| json_to_change(&auth_path)).transpose()?;
    let models_doc = custom_base_url
        .map(|_| json_to_change(&models_path))
        .transpose()?;

    // ---- settings.json: merge-write provider/model/thinking level ----
    settings.insert(
        "defaultProvider".to_string(),
        serde_json::Value::String(provider.to_string()),
    );
    settings.insert(
        "defaultModel".to_string(),
        serde_json::Value::String(model.to_string()),
    );
    if let Some(level) = thinking_level {
        settings.insert(
            "defaultThinkingLevel".to_string(),
            serde_json::Value::String(level.to_string()),
        );
    }
    write_json_object_pretty(&settings_path, &settings)?;

    // ---- auth.json: merge-write the provider credential (only when given) ----
    if let Some((key, mut auth)) = api_key.zip(auth) {
        let mut entry = serde_json::Map::new();
        entry.insert(
            "type".to_string(),
            serde_json::Value::String("api_key".to_string()),
        );
        entry.insert(
            "key".to_string(),
            serde_json::Value::String(key.to_string()),
        );
        auth.insert(provider.to_string(), serde_json::Value::Object(entry));
        write_json_object_pretty(&auth_path, &auth)?;
    }

    // ---- models.json: define the custom provider (only when a base URL is
    // given). Built-in providers leave this file untouched. Merge-preserving:
    // `baseUrl`/`api` are overwritten from the form, but any other fields the
    // user hand-tuned (headers/compat/modelOverrides) and previously-defined
    // models are kept; the chosen model is upserted into the `models` array
    // along with its reasoning declaration. ----
    if let Some((base_url, mut models_doc)) = custom_base_url.zip(models_doc) {
        let custom_api = update
            .custom_api
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("openai-completions");
        let mut providers = match models_doc.remove("providers") {
            Some(serde_json::Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        };
        let mut entry = match providers.remove(provider) {
            Some(serde_json::Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        };
        entry.insert(
            "baseUrl".to_string(),
            serde_json::Value::String(base_url.to_string()),
        );
        entry.insert(
            "api".to_string(),
            serde_json::Value::String(custom_api.to_string()),
        );
        if let Some(ids) = update.custom_models.as_deref() {
            set_pi_custom_models(&mut entry, ids, model);
        }
        apply_pi_custom_model(&mut entry, model, update.model_reasoning.as_ref());
        providers.insert(provider.to_string(), serde_json::Value::Object(entry));
        models_doc.insert(
            "providers".to_string(),
            serde_json::Value::Object(providers),
        );
        write_json_object_pretty(&models_path, &models_doc)?;
    }

    emit_acp_agents_updated(emitter, "config_updated", Some(AgentType::Pi));
    Ok(())
}

/// Projection of pi's current native config for the settings panel: the three
/// `settings.json` model keys plus the provider names present in `auth.json`
/// (sorted). Missing files surface as all-`None` / empty.
/// A custom / self-hosted provider defined in `models.json`, projected for the
/// settings panel so it can rehydrate the custom-provider form (and detect that
/// the current `defaultProvider` is a custom one).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiCustomProvider {
    pub id: String,
    pub base_url: String,
    pub api: String,
    /// Models this provider defines, sorted by id. The panel reads the entry
    /// matching `default_model` to rehydrate its reasoning controls — reading the
    /// file (rather than defaulting the form to "off") is what stops a save from
    /// wiping a declaration the user hand-wrote.
    pub models: Vec<PiCustomModel>,
}

/// One model inside a custom provider, carrying only the reasoning keys the panel
/// edits. Absent keys stay absent (`None` / empty) so "never declared" is
/// distinguishable from "declared false".
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiCustomModel {
    pub id: String,
    pub reasoning: Option<bool>,
    /// pi's `thinkingLevelMap`: a level mapped to `None` is removed from the picker,
    /// `Some(wire)` keeps it and sets the effort string sent to the provider.
    pub thinking_level_map: BTreeMap<String, Option<String>>,
}

/// Project a custom provider's `models` array. Entries without a string `id` are
/// skipped (pi ignores them too), and a `thinkingLevelMap` value that is neither a
/// string nor `null` is dropped rather than guessed at.
pub(super) fn pi_custom_models_from_entry(entry: &serde_json::Value) -> Vec<PiCustomModel> {
    let mut models: Vec<PiCustomModel> = entry
        .get("models")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let id = item.get("id").and_then(serde_json::Value::as_str)?;
                    let thinking_level_map = item
                        .get("thinkingLevelMap")
                        .and_then(serde_json::Value::as_object)
                        .map(|map| {
                            map.iter()
                                .filter_map(|(level, value)| match value {
                                    serde_json::Value::Null => Some((level.clone(), None)),
                                    serde_json::Value::String(wire) => {
                                        Some((level.clone(), Some(wire.clone())))
                                    }
                                    _ => None,
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    Some(PiCustomModel {
                        id: id.to_string(),
                        reasoning: item.get("reasoning").and_then(serde_json::Value::as_bool),
                        thinking_level_map,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiConfigProjection {
    pub default_provider: Option<String>,
    pub default_model: Option<String>,
    pub default_thinking_level: Option<String>,
    pub auth_providers: Vec<String>,
    pub custom_providers: Vec<PiCustomProvider>,
}

/// Read pi's native files into a `PiConfigProjection`. Never errors: absent or
/// malformed files yield `None` / an empty provider list (the panel treats that
/// as "not configured yet").
pub fn load_pi_config_at(pi_dir: &Path) -> PiConfigProjection {
    let settings = read_json_object_or_empty(&pi_dir.join("settings.json"));
    let string_key = |key: &str| {
        settings
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    };
    let mut auth_providers: Vec<String> = read_json_object_or_empty(&pi_dir.join("auth.json"))
        .keys()
        .cloned()
        .collect();
    auth_providers.sort();
    let mut custom_providers: Vec<PiCustomProvider> =
        read_json_object_or_empty(&pi_dir.join("models.json"))
            .get("providers")
            .and_then(serde_json::Value::as_object)
            .map(|providers| {
                providers
                    .iter()
                    .map(|(id, entry)| PiCustomProvider {
                        id: id.clone(),
                        base_url: entry
                            .get("baseUrl")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        api: entry
                            .get("api")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("openai-completions")
                            .to_string(),
                        models: pi_custom_models_from_entry(entry),
                    })
                    .collect()
            })
            .unwrap_or_default();
    custom_providers.sort_by(|a, b| a.id.cmp(&b.id));
    PiConfigProjection {
        default_provider: string_key("defaultProvider"),
        default_model: string_key("defaultModel"),
        default_thinking_level: string_key("defaultThinkingLevel"),
        auth_providers,
        custom_providers,
    }
}

pub async fn load_pi_config_for_db(db: &AppDatabase) -> Result<PiConfigProjection, AcpError> {
    Ok(load_pi_config_at(&pi_settings_dir_from_db(db).await?))
}

/// Apply a structured Pi config update, writing pi's native `settings.json`
/// (provider/model/thinking level) and `auth.json` (when an API key is given).
/// Desktop command; the web handler calls `acp_update_pi_config_core` directly.
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn acp_update_pi_config(
    provider: String,
    model: String,
    thinking_level: Option<String>,
    api_key: Option<String>,
    custom_base_url: Option<String>,
    custom_api: Option<String>,
    model_reasoning: Option<PiModelReasoningSpec>,
    custom_models: Option<Vec<String>>,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<(), AcpError> {
    let data_dir = app
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    let emitter = EventEmitter::from_app(&app);
    acp_update_pi_config_core(
        PiConfigUpdate {
            provider,
            model,
            thinking_level,
            api_key,
            custom_base_url,
            custom_api,
            model_reasoning,
            custom_models,
        },
        &db,
        &emitter,
    )
    .await?;
    own_settings_changed(AgentType::Pi, &db, &data_dir, &emitter).await;
    Ok(())
}

/// Read pi's current native config from the same per-agent directory that
/// the ACP launch path passes to Pi. Desktop and web use the same DB-backed
/// directory resolution.
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_load_pi_config(db: State<'_, AppDatabase>) -> Result<PiConfigProjection, AcpError> {
    load_pi_config_for_db(&db).await
}

/// pi's built-in model catalog, asked of the configured runtime (see
/// [`list_pi_model_catalog_core`]).
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_list_pi_model_capabilities(
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<PiModelCatalog, AcpError> {
    let data_dir = app
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| PathBuf::from("."));
    Ok(list_pi_model_catalog_core(&db, &data_dir).await)
}
