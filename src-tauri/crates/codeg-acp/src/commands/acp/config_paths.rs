//! Native config paths: agent homes, the settings env overlay, the native config file and system instructions readers / writers, Cursor and Qoder files.

use super::*;

// ---------------------------------------------------------------------------
// Native config homes
//
// Every agent CLI finds its own files through a home variable
// (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `PI_CODING_AGENT_DIR`, `GROK_HOME`, …),
// and codeg launches it with its settings row's `env_json` laid over codeg's
// own environment (`acp::connection::merge_agent_env`). The settings page has
// to read and write the files THAT process reads, so every native config path
// in this module is resolved from the agent's env through
// [`agent_native_home`]. Reading codeg's own environment instead edits a file
// the agent never opens, and two accounts of one agent would edit one file.
// ---------------------------------------------------------------------------

/// The directory `agent_type` keeps its own config in, as the agent launched
/// with `env` resolves it. `env` is what the launch lays over codeg's
/// environment (the settings row's `env_json`, or a whole launch env): a
/// non-empty value replaces codeg's, an empty one removes it (the agent falls
/// back to its default), and a variable `env` leaves out is codeg's own.
///
/// One table answers for every agent: the relocatable homes behind
/// [`crate::acp::file_system_runtime::agent_home_dir`], which the fs sandbox
/// and the usage reader use too and the history parsers are pinned to. Pi
/// goes through its own resolver ([`pi_agent_dir_for_env`]) because pi expands
/// a leading `~` in `PI_CODING_AGENT_DIR`, which that table does not model.
/// Trae, which the table leaves out, takes `TRAE_HOME` by its own rule
/// (`acp::trae::resolve_trae_home_dir_from`), under the launch's home.
///
/// The configured directory comes back as written, never canonicalized:
/// Claude Code names its keychain item after the literal path.
///
/// `None` when the directory cannot be named: a relative value (the agent
/// resolves it against a working directory codeg does not know), a home the
/// launch removes, a value naming the whole home directory, or an agent with
/// no such directory. A caller must not fall back to the default home then:
/// that one holds another account's files.
pub fn agent_native_home(agent_type: AgentType, env: &BTreeMap<String, String>) -> Option<PathBuf> {
    match agent_type {
        AgentType::Pi => Some(pi_agent_dir_for_env(env)).filter(|dir| dir.is_absolute()),
        AgentType::Trae => {
            use crate::acp::file_system_runtime::{child_env_value, child_home_dir};
            let configured = child_env_value(env, crate::acp::trae::TRAE_HOME_ENV, false);
            let dir = crate::acp::trae::resolve_trae_home_dir_from(configured, child_home_dir(env));
            dir.is_absolute().then_some(dir)
        }
        _ => crate::acp::file_system_runtime::agent_home_dir(agent_type, env),
    }
}

/// OpenCode 2's global config directory for the OpenCode launched with `env`,
/// by `acp::opencode_config::config_dir_for_env`'s rule under the launch's
/// home: `OPENCODE_CONFIG_DIR`, else `$XDG_CONFIG_HOME/opencode`, else
/// `~/.config/opencode`. `None` when that is relative or the home cannot be
/// located, as for [`agent_native_home`].
pub(super) fn opencode_config_dir(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    use crate::acp::file_system_runtime::{child_env_value, child_home_dir};
    let dir = match child_env_value(env, "OPENCODE_CONFIG_DIR", false) {
        Some(dir) => PathBuf::from(dir),
        None => match child_env_value(env, "XDG_CONFIG_HOME", false) {
            Some(config_home) => PathBuf::from(config_home).join("opencode"),
            None => child_home_dir(env)?.join(".config").join("opencode"),
        },
    };
    dir.is_absolute().then_some(dir)
}

/// Claude Code's global config file (onboarding, project trust, the user's
/// MCP servers) for the Claude launched with `env`, by Claude Code's own rule
/// (`getGlobalClaudeFile`, as `commands::mcp_engine::agents` reads it): a
/// legacy `<config dir>/.config.json` when one exists, else `.claude.json` in
/// `CLAUDE_CONFIG_DIR` when the launch has it, else `.claude.json` in the
/// home directory. So it moves with the config dir, and two accounts never
/// share one. `None` when [`agent_native_home`] cannot name the config dir.
pub fn claude_global_config_path(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let config_dir = agent_native_home(AgentType::ClaudeCode, env)?;
    let legacy = config_dir.join(".config.json");
    if legacy.exists() {
        return Some(legacy);
    }
    let relocated =
        crate::acp::file_system_runtime::child_env_value(env, "CLAUDE_CONFIG_DIR", false)
            .is_some();
    if relocated {
        Some(config_dir.join(".claude.json"))
    } else {
        Some(crate::acp::file_system_runtime::child_home_dir(env)?.join(".claude.json"))
    }
}

/// A native config path for a write: an agent whose home cannot be located
/// from its env is refused, never written in the default home instead.
pub(super) fn native_path_for_write(
    agent_type: AgentType,
    path: Option<PathBuf>,
) -> Result<PathBuf, AcpError> {
    path.ok_or_else(|| {
        AcpError::protocol(format!(
            "cannot locate {agent_type}'s own config directory from its environment \
             (its home variable and HOME must be absolute paths, not removed, and \
             not the home directory itself); its config files were not changed"
        ))
    })
}

// ---------------------------------------------------------------------------
// Files a change is merged into
//
// The agents' files are the user's: edited by hand, with a comment or a
// trailing comma the agent itself may read past. Taken for empty, such a file
// would come out of a save with nothing but the change in it, so a writer that
// merges starts from the readers here. A missing or blank file is an empty
// one; one that can't be read as what it is refuses the change and stays.
// ---------------------------------------------------------------------------

/// Why a change to `path` isn't made: the file isn't `expected`. It says where
/// and never what is there, which may be a key.
pub(super) fn not_changed(
    path: &Path,
    expected: &str,
    place: Option<(usize, usize)>,
) -> AcpError {
    let place = place
        .map(|(line, column)| format!(" (line {line}, column {column})"))
        .unwrap_or_default();
    AcpError::protocol(format!(
        "{} is not {expected}{place}; it was left as it is, fix it first",
        path.display()
    ))
}

/// The text of a file a change is merged into, empty when there is none.
pub(super) fn text_to_change(path: &Path) -> Result<String, AcpError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(AcpError::protocol(format!(
            "read {} failed: {e}",
            path.display()
        ))),
    }
}

/// The JSON object in a file a change is merged into.
pub(super) fn json_to_change(
    path: &Path,
) -> Result<serde_json::Map<String, serde_json::Value>, AcpError> {
    let text = text_to_change(path)?;
    let text = without_bom(&text);
    if text.trim().is_empty() {
        return Ok(serde_json::Map::new());
    }
    match serde_json::from_str(text) {
        Ok(serde_json::Value::Object(map)) => Ok(map),
        Ok(_) => Err(not_changed(path, "a JSON object", None)),
        Err(e) => Err(not_changed(
            path,
            "valid JSON",
            Some((e.line(), e.column())),
        )),
    }
}

/// Merge `patch` into the JSON file at `path` and write it back.
fn merge_into_json_file(path: &Path, patch: &serde_json::Value) -> Result<(), AcpError> {
    let mut settings = serde_json::Value::Object(json_to_change(path)?);
    merge_json_values(&mut settings, patch);
    write_json_pretty(path, &settings, &path.display().to_string())
}

/// The line and column where the TOML parser stopped in `text`, both from 1.
pub(super) fn toml_place(
    text: &str,
    span: Option<std::ops::Range<usize>>,
) -> Option<(usize, usize)> {
    let before = text.get(..span?.start)?;
    let line_start = before.rfind('\n').map_or(0, |at| at + 1);
    let line = before.matches('\n').count() + 1;
    Some((line, before[line_start..].chars().count() + 1))
}

/// What the TOML parser found wrong in `text`, without the line its own error
/// quotes: that one may hold a key.
pub(crate) fn toml_fault(
    text: &str,
    span: Option<std::ops::Range<usize>>,
    message: &str,
) -> String {
    match toml_place(text, span) {
        Some((line, column)) => format!("line {line}, column {column}: {message}"),
        None => message.to_string(),
    }
}

/// What a launch from `setting` lays over codeg's environment: its
/// `env_json`. JSON that does not parse contributes nothing, as at launch.
pub(super) fn setting_env_overlay(
    setting: Option<&crate::db::entities::agent_setting::Model>,
) -> BTreeMap<String, String> {
    setting
        .and_then(|model| model.env_json.as_deref())
        .and_then(|raw| serde_json::from_str::<BTreeMap<String, String>>(raw).ok())
        .unwrap_or_default()
}

/// [`setting_env_overlay`] of `agent_type`'s stored settings row. A row that
/// cannot be read is an error rather than "no overlay": that guess would
/// point the reads and writes at the default home.
pub(super) async fn agent_env_overlay_from_db(
    db: &AppDatabase,
    agent_type: AgentType,
) -> Result<BTreeMap<String, String>, AcpError> {
    let setting = agent_setting_service::get_by_agent_type(&db.conn, agent_type)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;
    Ok(setting_env_overlay(setting.as_ref()))
}

/// Commit a Codex settings change through the commit coordinator
/// (`codex_catalog::commit_user_change_at`), into the `CODEX_HOME` the Codex
/// launched with `env` reads.
pub(super) async fn commit_codex_change(
    env: &BTreeMap<String, String>,
    change: &crate::commands::codex_catalog::CodexUserChange,
) -> Result<(), AcpError> {
    let home = native_path_for_write(AgentType::Codex, agent_native_home(AgentType::Codex, env))?;
    crate::commands::codex_catalog::commit_user_change_at(
        &home,
        &crate::acp::codex_endpoint_catalog::EndpointCache::default(),
        change,
    )
    .await
    .map(|_| ())
    .map_err(crate::commands::codex_catalog::to_acp_error)
}

/// The `CODEX_HOME` the default account's Codex runs in: its settings row's env
/// over codeg's own environment, as a launch has it. An error when that names no
/// usable folder (see [`agent_native_home`]).
pub async fn default_codex_home(db: &AppDatabase) -> Result<PathBuf, AcpError> {
    let env = agent_env_overlay_from_db(db, AgentType::Codex).await?;
    native_path_for_write(AgentType::Codex, agent_native_home(AgentType::Codex, &env))
}

/// Codex's home from codeg's own environment alone (`CODEX_HOME`, trimmed and
/// `~`-expanded, else `~/.codex`). A caller that knows the agent's env uses
/// [`agent_native_home`] instead, which also follows its settings row; one with
/// the database, [`default_codex_home`].
pub fn codex_home_dir() -> PathBuf {
    let configured = std::env::var("CODEX_HOME").ok().and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });

    match configured {
        Some(value) => {
            if value == "~" {
                home_dir_or_default()
            } else if let Some(remain) = value.strip_prefix("~/") {
                home_dir_or_default().join(remain)
            } else {
                PathBuf::from(value)
            }
        }
        None => home_dir_or_default().join(".codex"),
    }
}

/// Hermes config/data directory. Honors `HERMES_HOME`, defaults to `~/.hermes`.
/// Hermes self-manages credentials (`.env`), config (`config.yaml`), session
/// store (`state.db`), and skills (`skills/`) here.
pub fn hermes_home_dir() -> PathBuf {
    let configured = std::env::var("HERMES_HOME").ok().and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });

    match configured {
        Some(value) => {
            if value == "~" {
                home_dir_or_default()
            } else if let Some(remain) = value.strip_prefix("~/") {
                home_dir_or_default().join(remain)
            } else {
                PathBuf::from(value)
            }
        }
        None => home_dir_or_default().join(".hermes"),
    }
}

/// OpenCode 2's global config file: the `opencode.jsonc` or `opencode.json`
/// that wins in its config directory (`OPENCODE_CONFIG_DIR`, else
/// `$XDG_CONFIG_HOME/opencode`, else `~/.config/opencode`; see
/// `acp::opencode_config`). 1.x's `config.json` is not read by OpenCode 2, so it
/// is no fallback. Of the OpenCode launched with `env` ([`opencode_config_dir`]).
pub(crate) fn resolve_opencode_config_path(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    Some(crate::acp::opencode_config::config_file_in(&opencode_config_dir(env)?))
}

/// OpenCode's config as the user wrote it — comments, trailing commas and
/// formatting included — so the panel's raw editor round-trips it and its
/// structured editors change single keys in place. Text that does not parse is
/// handed over as well: the panel shows it and refuses structured edits, where
/// an empty config would invite a save that replaces the user's file.
pub(super) fn load_opencode_config_text(env: &BTreeMap<String, String>) -> Option<String> {
    let raw = fs::read_to_string(resolve_opencode_config_path(env)?).ok()?;
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    (!raw.trim().is_empty()).then(|| raw.to_string())
}

/// Write the panel's OpenCode config text as is, once it parses as OpenCode
/// would parse it (JSON with comments and trailing commas, an object at the
/// root). Written atomically, so OpenCode never reads a half-written file.
pub(super) fn persist_opencode_config_text(
    env: &BTreeMap<String, String>,
    text: &str,
) -> Result<(), AcpError> {
    crate::acp::opencode_config::parse_object(text)
        .map_err(|e| AcpError::protocol(format!("invalid OpenCode config: {e}")))?;
    let text = if text.ends_with('\n') {
        text.to_string()
    } else {
        format!("{text}\n")
    };
    // `mcp.servers` lives in this file.
    let _mcp_lock = mcp_write_lock()?;
    let path = native_path_for_write(AgentType::OpenCode, resolve_opencode_config_path(env))?;
    crate::acp::opencode_config::write_atomic(&path, &text)
        .map_err(|e| AcpError::protocol(format!("write OpenCode config failed: {e}")))
}

/// Merge `patch` into agy's own `settings.json`, which the user's terminal
/// `agy` reads and writes too.
pub(super) fn persist_antigravity_settings(path: &Path, patch: &str) -> Result<(), AcpError> {
    let patch = serde_json::from_str::<serde_json::Value>(patch)
        .map_err(|e| AcpError::protocol(format!("invalid config_json: {e}")))?;
    merge_into_json_file(path, &patch)
}

/// The agent's native config file the settings page edits, for the agent
/// launched with `env` (see [`agent_native_home`]).
pub(super) fn agent_local_config_path(
    agent_type: AgentType,
    env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    agent_local_config_file(agent_type, env).flatten()
}

/// [`agent_local_config_path`], telling the two `None`s apart: `None` for an
/// agent with no such file, `Some(None)` for one whose home `env` does not let
/// codeg locate — which a write must refuse rather than skip.
pub(super) fn agent_local_config_file(
    agent_type: AgentType,
    env: &BTreeMap<String, String>,
) -> Option<Option<PathBuf>> {
    let home = || agent_native_home(agent_type, env);
    match agent_type {
        // `<CLAUDE_CONFIG_DIR>/settings.json` (default `~/.claude`), and
        // `<GEMINI_CLI_HOME>/.gemini/settings.json` (default `~/.gemini`).
        AgentType::ClaudeCode | AgentType::Gemini => {
            Some(home().map(|dir| dir.join("settings.json")))
        }
        // Antigravity CLI (`agy acp`) 的自身配置文件位于
        // `<GEMINI_HOME>/antigravity-cli/settings.json`（与 Gemini CLI 的
        // `~/.gemini/settings.json` 及旧版 `antigravity-acp/settings.json` 不同）。
        // 暴露路径供设置页展示与打开；codeg 不写入 `auth.type`，只写面板里的
        // `useG1Credits`（见 `persist_antigravity_settings`）。
        AgentType::Antigravity => Some(
            home().map(|dir| dir.join("antigravity-cli").join("settings.json")),
        ),
        // `<OPENCODE_CONFIG_DIR>/opencode.json[c]` (default
        // `$XDG_CONFIG_HOME/opencode`, else `~/.config/opencode`).
        AgentType::OpenCode => Some(resolve_opencode_config_path(env)),
        // The CLI's live credential store, NOT the legacy `globalState.json`
        // it migrates from once and then ignores — so "open config file" shows
        // the file that is actually in effect. Both the load and the persist
        // sides are special-cased below (the store is two files, and the shape
        // is schema-validated), so this path only feeds that link and the
        // staleness fingerprint.
        AgentType::Cline => Some(cline_provider_settings_path(env)),
        // Kimi Code's native config is `~/.kimi-code/config.toml`. Exposing the
        // path lights up "open config file" + staleness tracking; the actual
        // load/persist are special-cased below (TOML, not the generic JSON path).
        AgentType::KimiCode => Some(kimi_code_config_toml_path(env)),
        // Qoder's native config is `<QODER_CONFIG_DIR>/settings.json` (default
        // `~/.qoder`), plain JSON — so the generic loader above reads it as-is
        // and the Qoder panel's advanced editor round-trips it through
        // `config_json`. The WRITE side is special-cased in
        // `acp_update_agent_config_core` (written verbatim) and never reaches
        // this module's generic merge-persist, which could not delete a key.
        //
        // Note this file has other writers: codeg's own MCP settings page owns
        // its top-level `mcpServers` (see `commands::mcp::qoder_settings_path`,
        // which resolves the same path from codeg's own environment).
        AgentType::Qoder => Some(qoder_settings_json_path(env)),
        _ => None,
    }
}

/// `<QODER_CONFIG_DIR>/settings.json` (default `~/.qoder/settings.json`) of
/// the Qoder launched with `env`. The home table honours both
/// `QODER_CONFIG_DIR` (absolute path) and `QODER_CONFIG_DIR_NAME` (dir rename),
/// as the parser's resolver does.
pub(super) fn qoder_settings_json_path(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    Some(agent_native_home(AgentType::Qoder, env)?.join("settings.json"))
}


/// The user-global instructions file the agent itself loads at session start,
/// or `None` when it has no such file codeg can edit safely.
///
/// Each entry is the file the agent's shipped code reads (checked against the
/// pinned releases), resolved with the same environment overrides as the rest
/// of this panel. `None` on purpose:
/// - Hermes: its only global file is `SOUL.md`, which REPLACES the persona;
/// - Cursor: user rules are `.mdc` files with front matter, or server-side;
/// - MiniMax Code: the data dir moves with profiles and a legacy migration;
/// - OpenClaw: the file lives in a workspace configured in openclaw.json, and
///   may be on a remote Gateway;
/// - custom agents: codeg does not know their file layout.
///
/// Also `None` when the agent's home cannot be located from `env`, the env
/// of the agent launched ([`agent_native_home`]).
pub fn agent_system_instructions_path(
    agent_type: AgentType,
    env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    let home = || agent_native_home(agent_type, env);
    let child_home = || crate::acp::file_system_runtime::child_home_dir(env);
    match agent_type {
        AgentType::ClaudeCode => Some(home()?.join("CLAUDE.md")),
        // `AGENTS.override.md` wins while it is non-blank.
        AgentType::Codex => Some(codex_style_instructions_file(&home()?)),
        AgentType::Gemini => Some(home()?.join("GEMINI.md")),
        // Antigravity reads every one of `~/.gemini/{AGENTS,GEMINI}.md` from a
        // hardcoded `~/.gemini` (it ignores `GEMINI_HOME`); `AGENTS.md` keeps
        // it apart from Gemini CLI's `GEMINI.md`.
        AgentType::Antigravity => Some(child_home()?.join(".gemini").join("AGENTS.md")),
        AgentType::OpenCode => Some(opencode_config_dir(env)?.join("AGENTS.md")),
        // Cline's "Global AGENTS.md" is the cross-agent `~/.agents` one.
        AgentType::Cline => Some(child_home()?.join(".agents").join("AGENTS.md")),
        // User memory is `<config dir>/CODEBUDDY.md` (or `.mdc`, first found);
        // an `AGENTS.md` there is only read when the workspace IS the home.
        AgentType::CodeBuddy => Some(first_existing_file(&home()?, CODEBUDDY_INSTRUCTIONS_FILES)),
        AgentType::KimiCode => Some(home()?.join("AGENTS.md")),
        // Pi loads the first of these that exists.
        AgentType::Pi => Some(first_existing_file(&home()?, PI_INSTRUCTIONS_FILES)),
        AgentType::Grok => Some(home()?.join("AGENTS.md")),
        AgentType::DeepSeek => Some(home()?.join("AGENTS.md")),
        AgentType::Qoder => Some(home()?.join("AGENTS.md")),
        // Kiro's global instructions are steering files.
        AgentType::Kiro => Some(home()?.join("steering").join("AGENTS.md")),
        AgentType::Copilot => Some(home()?.join("copilot-instructions.md")),
        // A Codex fork: same override precedence, in `TRAE_HOME`.
        AgentType::Trae => Some(codex_style_instructions_file(&home()?)),
        // `~/.commandcode` (`acp::command_code::command_code_home_dir`), under
        // the launch's home.
        AgentType::CommandCode => Some(child_home()?.join(".commandcode").join("AGENTS.md")),
        // ZCode follows HOME / USERPROFILE only: the launch's when it sets one,
        // else the one it inherits from codeg, as Node reads it.
        AgentType::ZCode => {
            let node_home = match launch_env_value(env, CHILD_HOME_KEY) {
                Some(_) => child_home()?,
                None => inherited_node_home_dir(),
            };
            Some(node_home.join(".zcode").join("AGENTS.md"))
        }
        AgentType::Hermes
        | AgentType::Cursor
        | AgentType::MiniMaxCode
        | AgentType::OpenClaw
        | AgentType::Custom(_) => None,
    }
}

pub(super) const CODEX_INSTRUCTIONS_FILES: &[&str] = &["AGENTS.override.md", "AGENTS.md"];
pub(super) const PI_INSTRUCTIONS_FILES: &[&str] =
    &["AGENTS.override.md", "AGENTS.md", "AGENTS.MD", "CLAUDE.md", "CLAUDE.MD"];
pub(super) const CODEBUDDY_INSTRUCTIONS_FILES: &[&str] = &["CODEBUDDY.md", "CODEBUDDY.mdc"];

/// Every file [`agent_system_instructions_path`] may resolve to for the agent,
/// whichever is in effect right now. A save goes to the file the panel showed
/// (when it is one of these), not to a fresh resolution: blanking Codex's
/// override, say, flips the resolution to `AGENTS.md`, whose content the
/// editor never displayed.
pub(super) fn agent_system_instructions_candidates(
    agent_type: AgentType,
    env: &BTreeMap<String, String>,
) -> Vec<PathBuf> {
    let Some(resolved) = agent_system_instructions_path(agent_type, env) else {
        return Vec::new();
    };
    let siblings: &[&str] = match agent_type {
        AgentType::Codex | AgentType::Trae => CODEX_INSTRUCTIONS_FILES,
        AgentType::Pi => PI_INSTRUCTIONS_FILES,
        AgentType::CodeBuddy => CODEBUDDY_INSTRUCTIONS_FILES,
        _ => &[],
    };
    let mut candidates = vec![resolved.clone()];
    if let Some(dir) = resolved.parent() {
        candidates.extend(siblings.iter().map(|name| dir.join(name)));
    }
    candidates
}

/// `<dir>/AGENTS.override.md` while it holds anything but whitespace, else
/// `<dir>/AGENTS.md` — the file Codex (and its forks) actually loads.
pub(super) fn codex_style_instructions_file(dir: &Path) -> PathBuf {
    let override_file = dir.join(CODEX_INSTRUCTIONS_FILES[0]);
    match fs::read_to_string(&override_file) {
        Ok(text) if !text.trim().is_empty() => override_file,
        _ => dir.join(CODEX_INSTRUCTIONS_FILES[1]),
    }
}

/// The first of `names` in `dir` that is a file, else the first name.
pub(super) fn first_existing_file(dir: &Path, names: &[&str]) -> PathBuf {
    names
        .iter()
        .map(|name| dir.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| dir.join(names[0]))
}

/// The agent's global instructions file as `(path, content)` for the settings
/// panel; the content is `None` when the file does not exist or cannot be read
/// as UTF-8 text.
pub fn load_agent_system_instructions(
    agent_type: AgentType,
    env: &BTreeMap<String, String>,
) -> (Option<String>, Option<String>) {
    let path = agent_system_instructions_path(agent_type, env);
    let path_str = path.as_ref().map(|p| p.display().to_string());
    let content = path.and_then(|p| fs::read_to_string(p).ok());
    (path_str, content)
}

/// Write `content` as the agent's global instructions file.
///
/// The file belongs to the agent (and to the user, who may edit it by hand or
/// keep it in a dotfiles checkout), so the write is careful with it:
/// - content equal to what is on disk is not written at all, and empty content
///   for a missing file does not create it (nor its directory);
/// - a file that exists but cannot be read as text is refused rather than
///   replaced, since the panel showed it empty;
/// - the write is atomic and goes through a symlink, keeping the link and the
///   file's permissions.
///
/// `shown_path` is the file the panel displayed (the `system_instructions_file_path`
/// it was given); the write goes there, and only when it is one of the
/// agent's own instruction files. Without it the file is resolved afresh.
pub(super) fn persist_agent_system_instructions(
    agent_type: AgentType,
    env: &BTreeMap<String, String>,
    content: &str,
    shown_path: Option<&str>,
) -> Result<(), AcpError> {
    let Some(resolved) = agent_system_instructions_path(agent_type, env) else {
        return Err(AcpError::protocol(
            "this agent has no global instructions file codeg can locate from its environment",
        ));
    };
    let path = instructions_write_target(
        resolved,
        agent_system_instructions_candidates(agent_type, env),
        shown_path,
    )?;
    write_instructions_file(&path, content)
}

/// The file a save writes: the one the panel showed when it is among the
/// agent's `candidates`, else (nothing shown) the `resolved` one.
pub(super) fn instructions_write_target(
    resolved: PathBuf,
    candidates: Vec<PathBuf>,
    shown_path: Option<&str>,
) -> Result<PathBuf, AcpError> {
    let Some(shown) = shown_path else {
        return Ok(resolved);
    };
    candidates
        .into_iter()
        .find(|candidate| candidate.display().to_string() == shown)
        .ok_or_else(|| {
            AcpError::protocol(format!(
                "{shown} is not this agent's instructions file (it is now {}); reopen the settings to edit it",
                resolved.display()
            ))
        })
}

pub(super) fn write_instructions_file(path: &Path, content: &str) -> Result<(), AcpError> {
    let current = match fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(AcpError::protocol(format!(
                "failed to read instructions file {}: {e}",
                path.display()
            )))
        }
    };
    if current.as_deref().unwrap_or_default() == content {
        return Ok(());
    }
    crate::acp::opencode_config::write_atomic(path, content).map_err(|e| {
        AcpError::protocol(format!(
            "failed to write instructions file {}: {e}",
            path.display()
        ))
    })
}


/// The agent's native config for the settings page and the launch env, read
/// from the files of the agent launched with `env` ([`agent_native_home`]).
pub fn load_agent_local_config_json(
    agent_type: AgentType,
    env: &BTreeMap<String, String>,
) -> Option<String> {
    if agent_type == AgentType::Codex {
        return load_codex_local_config_json(env);
    }
    if agent_type == AgentType::Cline {
        return load_cline_local_config_json(env);
    }
    if agent_type == AgentType::KimiCode {
        return load_kimi_code_config_json(env);
    }
    if agent_type == AgentType::OpenCode {
        return load_opencode_config_text(env);
    }

    let path = agent_local_config_path(agent_type, env)?;
    if !path.exists() {
        return None;
    }

    let raw = fs::read_to_string(path).ok()?;
    let parsed = serde_json::from_str::<serde_json::Value>(without_bom(&raw)).ok()?;
    if !parsed.is_object() {
        return None;
    }
    serde_json::to_string_pretty(&parsed).ok()
}

/// What a patch subtree means where the base has nothing to merge it into: a
/// copy with its nested removal sentinels (`null` object values) dropped, or
/// `None` when it carried nothing but removals.
///
/// Copying such a subtree verbatim is what turned the "remove this key"
/// sentinel into a literal `null` on disk — and a `null` under
/// `~/.claude/settings.json`'s `env` is not "unset": the Claude Code CLI
/// stringifies it into `process.env`, so `ANTHROPIC_DEFAULT_OPUS_MODEL` becomes
/// the model name `"null"` and every row of the composer's model picker reads
/// `null`. It takes a settings file that has no `env` object yet, and a patch
/// whose `ANTHROPIC_*_MODEL` keys are all removals.
///
/// Arrays are copied as-is: `merge_json_values` never treats their elements as
/// keys, so a `null` inside one is data, not a sentinel.
pub(super) fn patch_addition(patch: &serde_json::Value) -> Option<serde_json::Value> {
    let Some(patch_obj) = patch.as_object() else {
        return Some(patch.clone());
    };
    let mut kept = serde_json::Map::new();
    for (key, value) in patch_obj {
        if value.is_null() {
            continue;
        }
        if let Some(value) = patch_addition(value) {
            kept.insert(key.clone(), value);
        }
    }
    // An object the patch author wrote as empty is a value in its own right; one
    // left empty by dropping removals asks for nothing and creates nothing.
    if kept.is_empty() && !patch_obj.is_empty() {
        return None;
    }
    Some(serde_json::Value::Object(kept))
}

pub(super) fn merge_json_values(base: &mut serde_json::Value, patch: &serde_json::Value) {
    if let (Some(base_obj), Some(patch_obj)) = (base.as_object_mut(), patch.as_object()) {
        for (key, patch_value) in patch_obj {
            if patch_value.is_null() {
                // null in patch means "remove this key"
                base_obj.remove(key);
                continue;
            }
            match base_obj.get_mut(key) {
                Some(base_value) => merge_json_values(base_value, patch_value),
                // Nothing here to remove, so the subtree's own removal sentinels
                // must not be materialized alongside its real values.
                None => {
                    if let Some(value) = patch_addition(patch_value) {
                        base_obj.insert(key.clone(), value);
                    }
                }
            }
        }
        return;
    }

    // Type mismatch (or a non-object base): the patch replaces the base
    // wholesale, minus its removal sentinels — there is nothing here for them to
    // remove either. An all-removals object collapses to `{}` rather than
    // leaving the mistyped value in place.
    *base = patch_addition(patch).unwrap_or_else(|| serde_json::Value::Object(Default::default()));
}

/// Merge `config_patch_json` into the native config of the agent launched with
/// `env` ([`agent_native_home`]). An agent whose home `env` does not let codeg
/// locate is refused: its default home holds another account's files.
pub(super) fn persist_agent_local_config_json(
    agent_type: AgentType,
    env: &BTreeMap<String, String>,
    config_patch_json: Option<&str>,
) -> Result<(), AcpError> {
    if agent_type == AgentType::Codex {
        // codex's files are written by the commit coordinator alone
        // (`codex_catalog::commit_user_change_at`), which owns the keys codeg
        // manages and writes config.toml and auth.json as one change; every
        // Codex save returns before reaching here.
        return Err(AcpError::protocol(
            "codex's config is written by the commit coordinator, not merged here",
        ));
    }
    if agent_type == AgentType::Cline {
        return persist_cline_local_config(env, config_patch_json);
    }
    if agent_type == AgentType::KimiCode {
        // Kimi's config.toml is written exclusively through the dedicated
        // `acp_update_kimi_code_config` command (structured/raw modes). The
        // generic JSON-merge persist must never touch it (it would write JSON
        // into a TOML file).
        return Ok(());
    }

    let Some(path) = agent_local_config_file(agent_type, env) else {
        return Ok(());
    };
    let Some(raw_patch) = config_patch_json else {
        return Ok(());
    };

    // The panel sends OpenCode's whole file, possibly with comments: it is
    // validated as OpenCode parses it and written as sent, never re-serialized.
    if agent_type == AgentType::OpenCode {
        return persist_opencode_config_text(env, raw_patch);
    }

    let patch = serde_json::from_str::<serde_json::Value>(raw_patch)
        .map_err(|e| AcpError::protocol(format!("invalid config_json: {e}")))?;
    if !patch.is_object() {
        return Err(AcpError::protocol(
            "invalid config_json: root must be a JSON object",
        ));
    }
    let path = native_path_for_write(agent_type, path)?;

    // From the read to the write: Gemini's and Qoder's `settings.json` hold
    // `mcpServers`, Claude Code's the `enabledPlugins` the MCP engine edits.
    let _mcp_lock = mcp_write_lock()?;
    merge_into_json_file(&path, &patch)
}

// ---------------------------------------------------------------------------
// Cursor settings panel (cli-config.json + auth / models probes)
// ---------------------------------------------------------------------------

/// `<cursor config dir>/cli-config.json` of the Cursor launched with `env`.
pub(super) fn cursor_cli_config_path(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    Some(agent_native_home(AgentType::Cursor, env)?.join("cli-config.json"))
}

pub(super) fn load_cursor_cli_config_raw(env: &BTreeMap<String, String>) -> Option<String> {
    fs::read_to_string(cursor_cli_config_path(env)?).ok()
}

/// `cli-config.json` as the text a structured patch is applied to.
pub(super) fn cursor_cli_config_to_change(
    env: &BTreeMap<String, String>,
) -> Result<String, AcpError> {
    let path = native_path_for_write(AgentType::Cursor, cursor_cli_config_path(env))?;
    Ok(serde_json::Value::Object(json_to_change(&path)?).to_string())
}

/// Project the structured controls out of a raw cli-config.json text.
/// Malformed JSON yields defaults (the panel shows the raw text separately).
pub fn parse_cursor_settings(raw: &str) -> crate::acp::types::CursorSettings {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else {
        return crate::acp::types::CursorSettings::default();
    };
    let string_list = |val: Option<&serde_json::Value>| -> Vec<String> {
        val.and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|i| i.as_str())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    crate::acp::types::CursorSettings {
        sandbox_mode: v
            .pointer("/sandbox/mode")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        permissions_allow: string_list(v.pointer("/permissions/allow")),
        permissions_deny: string_list(v.pointer("/permissions/deny")),
    }
}

/// Merge the Cursor panel's structured controls into the raw cli-config.json
/// text. Only the managed keys are touched; every other key (editor prefs,
/// hints, network, …) is preserved verbatim. `None` fields leave their key
/// as-is; `Some` fields replace it (lists wholesale).
pub(super) fn apply_cursor_structured_config(
    base: &str,
    patch: &crate::acp::types::CursorStructuredConfig,
) -> Result<String, AcpError> {
    let mut root: serde_json::Value = if base.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(base)
            .map_err(|e| AcpError::protocol(format!("invalid cursor cli-config.json: {e}")))?
    };
    if !root.is_object() {
        return Err(AcpError::protocol(
            "invalid cursor cli-config.json: root must be a JSON object",
        ));
    }
    let obj = root.as_object_mut().expect("checked object");

    // Drop the legacy `approvalMode` key an earlier panel version wrote: the
    // CLI never reads it from cli-config.json (approval mode lives in each
    // chat's store.db metadata, seeded by the `--force`/`--auto-review`
    // launch flags), so leaving it around only misleads whoever inspects the
    // file.
    obj.remove("approvalMode");
    if let Some(mode) = &patch.sandbox_mode {
        let sandbox = obj
            .entry("sandbox")
            .or_insert_with(|| serde_json::json!({}));
        if let Some(sandbox_obj) = sandbox.as_object_mut() {
            if mode.trim().is_empty() {
                sandbox_obj.remove("mode");
            } else {
                sandbox_obj.insert("mode".into(), serde_json::Value::String(mode.clone()));
            }
        }
    }
    let mut set_rules = |key: &str, rules: &Option<Vec<String>>| {
        if let Some(rules) = rules {
            let permissions = obj
                .entry("permissions")
                .or_insert_with(|| serde_json::json!({}));
            if let Some(perm_obj) = permissions.as_object_mut() {
                let cleaned: Vec<serde_json::Value> = rules
                    .iter()
                    .map(|r| r.trim())
                    .filter(|r| !r.is_empty())
                    .map(|r| serde_json::Value::String(r.to_string()))
                    .collect();
                perm_obj.insert(key.to_string(), serde_json::Value::Array(cleaned));
            }
        }
    };
    set_rules("allow", &patch.permissions_allow);
    set_rules("deny", &patch.permissions_deny);

    serde_json::to_string_pretty(&root)
        .map_err(|e| AcpError::protocol(format!("serialize cursor cli-config failed: {e}")))
}

/// Validate + write cli-config.json (whole-document; the merge already
/// preserved unmanaged keys).
pub(super) fn persist_cursor_cli_config(env: &BTreeMap<String, String>, text: &str) -> Result<(), AcpError> {
    let parsed = serde_json::from_str::<serde_json::Value>(text)
        .map_err(|e| AcpError::protocol(format!("invalid cursor cli-config.json: {e}")))?;
    if !parsed.is_object() {
        return Err(AcpError::protocol(
            "invalid cursor cli-config.json: root must be a JSON object",
        ));
    }
    let path = native_path_for_write(AgentType::Cursor, cursor_cli_config_path(env))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| AcpError::protocol(format!("create cursor config dir failed: {e}")))?;
    }
    fs::write(&path, format!("{text}\n"))
        .map_err(|e| AcpError::protocol(format!("write cursor cli-config failed: {e}")))
}

// ---------------------------------------------------------------------------
// Qoder settings.json helpers
// ---------------------------------------------------------------------------

/// Validate + write settings.json, whole-document.
///
/// The text is whatever the panel's advanced editor holds, which is the file as
/// codeg last read it plus the user's edits — writing it verbatim is what lets
/// a key be DELETED, which the generic merge-persist path cannot do.
///
/// Note this file has other writers (the Qoder CLI itself, and codeg's MCP
/// settings page, which owns the top-level `mcpServers`). A verbatim write
/// therefore reverts anything they wrote since the editor last loaded — the
/// same last-writer-wins contract every raw editor in this module has.
pub(super) fn persist_qoder_settings(env: &BTreeMap<String, String>, text: &str) -> Result<(), AcpError> {
    let parsed = serde_json::from_str::<serde_json::Value>(text)
        .map_err(|e| AcpError::protocol(format!("invalid qoder settings.json: {e}")))?;
    if !parsed.is_object() {
        return Err(AcpError::protocol(
            "invalid qoder settings.json: root must be a JSON object",
        ));
    }
    let path = native_path_for_write(AgentType::Qoder, qoder_settings_json_path(env))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| AcpError::protocol(format!("create qoder config dir failed: {e}")))?;
    }
    // `mcpServers` lives in this file.
    let _mcp_lock = mcp_write_lock()?;
    // The editor shows a file codeg can't read as an empty one, so the text
    // would replace settings its author never saw.
    json_to_change(&path)?;
    fs::write(&path, format!("{text}\n"))
        .map_err(|e| AcpError::protocol(format!("write qoder settings failed: {e}")))
}
