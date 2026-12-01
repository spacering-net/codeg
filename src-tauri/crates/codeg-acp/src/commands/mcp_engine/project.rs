//! Project-scoped MCP configuration (`<project>/.mcp.json`).
//!
//! Stores project-internal MCP servers in the standard `{ "mcpServers": { ... } }`
//! format so they travel cleanly with the project, stay isolated from global
//! agent configs, and are automatically injected by Codeg into ACP sessions
//! started inside that project directory (for every agent that delivers wire
//! MCP servers, including Antigravity, Grok, OpenCode, Codex, Claude Code,
//! Gemini, Cursor, DeepSeek, etc.).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::app_error::AppCommandError;
use crate::models::agent::AgentType;
use crate::parsers::AgentEnv;

use super::agents::{app_of, resolve_paths, spec};
use super::dialect::normalize_type;
use super::model::{
    codes, is_valid_new_key, McpDefinition, McpIssue, McpTransport, RESERVED_KEY,
};
use super::{fsio, lock};

/// Canonical project-level MCP configuration filename at the workspace root.
pub const PROJECT_MCP_FILENAME: &str = ".mcp.json";

/// Resolve `<project_dir>/.mcp.json`.
pub fn project_mcp_file_path(project_dir: &Path) -> PathBuf {
    project_dir.join(PROJECT_MCP_FILENAME)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectMcpServer {
    pub key: String,
    pub definition: Option<McpDefinition>,
    pub enabled: bool,
    pub reserved: bool,
    pub extra: Map<String, Value>,
    pub problems: Vec<McpIssue>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectMcpListResult {
    pub project_path: String,
    pub config_path: String,
    pub exists: bool,
    pub parse_error: Option<String>,
    pub servers: Vec<ProjectMcpServer>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectMcpServerInput {
    pub key: String,
    pub definition: McpDefinition,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectMcpUpsertResult {
    pub project_path: String,
    pub config_path: String,
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub skipped: Vec<String>,
    pub servers: Vec<ProjectMcpServer>,
}

fn validate_project_dir(project_path: &str) -> Result<PathBuf, AppCommandError> {
    let trimmed = project_path.trim();
    if trimmed.is_empty() {
        return Err(AppCommandError::invalid_input(
            "projectPath must not be empty",
        ));
    }
    let path = PathBuf::from(trimmed);
    if !path.is_dir() {
        return Err(AppCommandError::not_found(format!(
            "project directory does not exist: {}",
            path.display()
        )));
    }
    Ok(path)
}

fn non_blank_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn read_string_array(
    value: Option<&Value>,
    field: &str,
    code: &str,
    problems: &mut Vec<McpIssue>,
) -> Vec<String> {
    let mut out = Vec::new();
    let Some(val) = value else {
        return out;
    };
    if val.is_null() {
        return out;
    }
    let Some(items) = val.as_array() else {
        problems.push(McpIssue::new(code).field(field));
        return out;
    };
    let mut bad = false;
    for item in items {
        match item {
            Value::String(s) => out.push(s.clone()),
            Value::Number(n) => out.push(n.to_string()),
            Value::Bool(b) => out.push(b.to_string()),
            _ => bad = true,
        }
    }
    if bad {
        problems.push(McpIssue::new(code).field(field));
    }
    out
}

fn read_string_map(
    value: Option<&Value>,
    field: &str,
    code: &str,
    problems: &mut Vec<McpIssue>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(val) = value else {
        return out;
    };
    if val.is_null() {
        return out;
    }
    let Some(map) = val.as_object() else {
        problems.push(McpIssue::new(code).field(field));
        return out;
    };
    let mut bad = false;
    for (k, v) in map {
        match v {
            Value::String(s) => {
                out.insert(k.clone(), s.clone());
            }
            Value::Number(n) => {
                out.insert(k.clone(), n.to_string());
            }
            Value::Bool(b) => {
                out.insert(k.clone(), b.to_string());
            }
            _ => bad = true,
        }
    }
    if bad {
        problems.push(McpIssue::new(code).field(field));
    }
    out
}

fn parse_project_mcp_entry(key: &str, value: &Value) -> ProjectMcpServer {
    let reserved = key == RESERVED_KEY;
    let mut problems = Vec::new();
    if reserved {
        problems.push(McpIssue::new(codes::RESERVED_KEY));
    }
    let Some(obj) = value.as_object() else {
        problems.push(McpIssue::new(codes::ENTRY_NOT_AN_OBJECT));
        return ProjectMcpServer {
            key: key.to_string(),
            definition: None,
            enabled: true,
            reserved,
            extra: Map::new(),
            problems,
        };
    };

    let enabled = if let Some(disabled_val) = obj.get("disabled") {
        match disabled_val.as_bool() {
            Some(disabled) => !disabled,
            None => {
                problems.push(McpIssue::new(codes::INVALID_ENABLED_FLAG).field("disabled"));
                true
            }
        }
    } else if let Some(enabled_val) = obj.get("enabled") {
        match enabled_val.as_bool() {
            Some(flag) => flag,
            None => {
                problems.push(McpIssue::new(codes::INVALID_ENABLED_FLAG).field("enabled"));
                true
            }
        }
    } else {
        true
    };

    let explicit_type = obj
        .get("type")
        .and_then(Value::as_str)
        .or_else(|| obj.get("transport").and_then(Value::as_str));

    let transport = if let Some(raw_type) = explicit_type {
        match normalize_type(raw_type) {
            Some(t) => Some(t),
            None => {
                problems.push(
                    McpIssue::new(codes::UNSUPPORTED_TYPE)
                        .field("type")
                        .detail(raw_type.to_string()),
                );
                None
            }
        }
    } else if obj.contains_key("command") {
        Some(McpTransport::Stdio)
    } else if obj.contains_key("httpUrl") || obj.contains_key("url") {
        Some(McpTransport::Http)
    } else {
        problems.push(McpIssue::new(codes::MISSING_COMMAND_OR_URL));
        None
    };

    let definition = match transport {
        Some(McpTransport::Stdio) => match non_blank_str(obj, "command") {
            Some(command) => {
                let args = read_string_array(obj.get("args"), "args", codes::INVALID_ARGS, &mut problems);
                let env = read_string_map(obj.get("env"), "env", codes::INVALID_ENV, &mut problems);
                Some(McpDefinition::Stdio {
                    command: command.to_string(),
                    args,
                    env,
                })
            }
            None => {
                problems.push(McpIssue::new(codes::INVALID_COMMAND).field("command"));
                None
            }
        },
        Some(McpTransport::Http) => match non_blank_str(obj, "url").or_else(|| non_blank_str(obj, "httpUrl")) {
            Some(url) => {
                let headers = read_string_map(
                    obj.get("headers"),
                    "headers",
                    codes::INVALID_HEADERS,
                    &mut problems,
                );
                Some(McpDefinition::Http {
                    url: url.to_string(),
                    headers,
                })
            }
            None => {
                problems.push(McpIssue::new(codes::INVALID_URL).field("url"));
                None
            }
        },
        Some(McpTransport::Sse) => match non_blank_str(obj, "url") {
            Some(url) => {
                let headers = read_string_map(
                    obj.get("headers"),
                    "headers",
                    codes::INVALID_HEADERS,
                    &mut problems,
                );
                Some(McpDefinition::Sse {
                    url: url.to_string(),
                    headers,
                })
            }
            None => {
                problems.push(McpIssue::new(codes::INVALID_URL).field("url"));
                None
            }
        },
        None => None,
    };

    const KNOWN_KEYS: &[&str] = &[
        "type",
        "transport",
        "command",
        "args",
        "env",
        "url",
        "httpUrl",
        "headers",
        "disabled",
        "enabled",
    ];
    let mut extra = Map::new();
    for (k, v) in obj {
        if !KNOWN_KEYS.contains(&k.as_str()) {
            extra.insert(k.clone(), v.clone());
        }
    }

    ProjectMcpServer {
        key: key.to_string(),
        definition,
        enabled,
        reserved,
        extra,
        problems,
    }
}

fn definition_to_project_entry(
    def: &McpDefinition,
    enabled: bool,
    existing: Option<&Map<String, Value>>,
) -> Value {
    let mut obj = existing.cloned().unwrap_or_default();
    for k in [
        "type",
        "transport",
        "command",
        "args",
        "env",
        "url",
        "httpUrl",
        "headers",
        "enabled",
        "disabled",
    ] {
        obj.remove(k);
    }

    match def {
        McpDefinition::Stdio { command, args, env } => {
            obj.insert("command".to_string(), Value::String(command.trim().to_string()));
            if !args.is_empty() {
                obj.insert(
                    "args".to_string(),
                    Value::Array(args.iter().cloned().map(Value::String).collect()),
                );
            }
            if !env.is_empty() {
                let mut env_map = Map::new();
                for (k, v) in env {
                    env_map.insert(k.clone(), Value::String(v.clone()));
                }
                obj.insert("env".to_string(), Value::Object(env_map));
            }
        }
        McpDefinition::Http { url, headers } => {
            obj.insert("type".to_string(), Value::String("http".to_string()));
            obj.insert("url".to_string(), Value::String(url.trim().to_string()));
            if !headers.is_empty() {
                let mut h_map = Map::new();
                for (k, v) in headers {
                    h_map.insert(k.clone(), Value::String(v.clone()));
                }
                obj.insert("headers".to_string(), Value::Object(h_map));
            }
        }
        McpDefinition::Sse { url, headers } => {
            obj.insert("type".to_string(), Value::String("sse".to_string()));
            obj.insert("url".to_string(), Value::String(url.trim().to_string()));
            if !headers.is_empty() {
                let mut h_map = Map::new();
                for (k, v) in headers {
                    h_map.insert(k.clone(), Value::String(v.clone()));
                }
                obj.insert("headers".to_string(), Value::Object(h_map));
            }
        }
    }

    if !enabled {
        obj.insert("disabled".to_string(), Value::Bool(true));
    }

    Value::Object(obj)
}

fn validate_definition(key: &str, def: &McpDefinition) -> Result<(), AppCommandError> {
    match def {
        McpDefinition::Stdio { command, env, .. } => {
            if command.trim().is_empty() {
                return Err(AppCommandError::invalid_input(format!(
                    "MCP server '{key}' requires a non-empty command"
                )));
            }
            if env.keys().any(|k| k.trim().is_empty()) {
                return Err(AppCommandError::invalid_input(format!(
                    "MCP server '{key}' contains an empty environment variable name"
                )));
            }
        }
        McpDefinition::Http { url, headers } | McpDefinition::Sse { url, headers } => {
            if url.trim().is_empty() {
                return Err(AppCommandError::invalid_input(format!(
                    "MCP server '{key}' requires a non-empty URL"
                )));
            }
            if headers.keys().any(|k| k.trim().is_empty()) {
                return Err(AppCommandError::invalid_input(format!(
                    "MCP server '{key}' contains an empty header name"
                )));
            }
        }
    }
    Ok(())
}

fn parse_project_mcp_doc(bytes: &[u8]) -> Result<Map<String, Value>, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "file is not valid UTF-8".to_string())?;
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Ok(Map::new());
    }
    let root: Value = serde_json::from_str(trimmed).map_err(|e| format!("invalid JSON: {e}"))?;
    let obj = root
        .as_object()
        .ok_or_else(|| "root JSON value must be an object".to_string())?;
    if obj.get("mcpServers").is_some_and(|v| !v.is_object()) {
        return Err("'mcpServers' must be a JSON object".to_string());
    }
    Ok(obj.clone())
}

fn servers_from_doc(doc: &Map<String, Value>) -> Vec<ProjectMcpServer> {
    let Some(servers_obj) = doc.get("mcpServers").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut keys: Vec<&String> = servers_obj.keys().collect();
    keys.sort();
    keys.into_iter()
        .map(|k| parse_project_mcp_entry(k, &servers_obj[k]))
        .collect()
}

fn read_project_mcp_list(project_dir: &Path) -> Result<ProjectMcpListResult, AppCommandError> {
    let config_path = project_mcp_file_path(project_dir);
    let project_path_str = project_dir.to_string_lossy().to_string();
    let config_path_str = config_path.to_string_lossy().to_string();

    let Some(bytes) = fsio::read_bytes(&config_path).map_err(|err| {
        AppCommandError::io(err).with_detail(config_path_str.clone())
    })? else {
        return Ok(ProjectMcpListResult {
            project_path: project_path_str,
            config_path: config_path_str,
            exists: false,
            parse_error: None,
            servers: Vec::new(),
        });
    };

    match parse_project_mcp_doc(&bytes) {
        Ok(doc) => Ok(ProjectMcpListResult {
            project_path: project_path_str,
            config_path: config_path_str,
            exists: true,
            parse_error: None,
            servers: servers_from_doc(&doc),
        }),
        Err(err) => Ok(ProjectMcpListResult {
            project_path: project_path_str,
            config_path: config_path_str,
            exists: true,
            parse_error: Some(err),
            servers: Vec::new(),
        }),
    }
}

fn write_project_mcp_doc(config_path: &Path, doc: &Map<String, Value>) -> Result<(), AppCommandError> {
    let mut serialized = serde_json::to_string_pretty(&Value::Object(doc.clone()))
        .map_err(|e| AppCommandError::task_execution_failed(format!("failed to serialize .mcp.json: {e}")))?;
    serialized.push('\n');
    fsio::write_atomic(config_path, serialized.as_bytes()).map_err(|err| {
        AppCommandError::io(err).with_detail(config_path.display().to_string())
    })
}

/// List all MCP servers declared in `<project_path>/.mcp.json`.
pub async fn mcp_project_list_core(
    project_path: &str,
) -> Result<ProjectMcpListResult, AppCommandError> {
    let project_dir = validate_project_dir(project_path)?;
    tokio::task::spawn_blocking(move || read_project_mcp_list(&project_dir))
        .await
        .map_err(|e| AppCommandError::task_execution_failed(format!("project MCP list: {e}")))?
}

/// Add or update one or more servers in `<project_path>/.mcp.json`.
pub async fn mcp_project_upsert_core(
    project_path: &str,
    servers: Vec<ProjectMcpServerInput>,
    overwrite: bool,
) -> Result<ProjectMcpUpsertResult, AppCommandError> {
    let project_dir = validate_project_dir(project_path)?;
    if servers.is_empty() {
        return Err(AppCommandError::invalid_input(
            "at least one MCP server must be provided",
        ));
    }

    for item in &servers {
        let key = item.key.trim();
        if key.is_empty() {
            return Err(AppCommandError::invalid_input(
                "MCP server key must not be empty",
            ));
        }
        if key == RESERVED_KEY {
            return Err(AppCommandError::invalid_input(format!(
                "MCP server name '{RESERVED_KEY}' is reserved by Codeg"
            )));
        }
        validate_definition(key, &item.definition)?;
    }

    let _guard = lock::acquire().await.map_err(|e| {
        super::coded_error(
            AppCommandError::task_execution_failed(format!("MCP lock busy: {}", e.code())),
            e.code(),
            e.detail(),
        )
    })?;

    tokio::task::spawn_blocking(move || {
        let config_path = project_mcp_file_path(&project_dir);
        let existing_bytes = fsio::read_bytes(&config_path).map_err(|err| {
            AppCommandError::io(err).with_detail(config_path.display().to_string())
        })?;
        let mut doc = match existing_bytes.as_deref() {
            Some(bytes) => parse_project_mcp_doc(bytes).map_err(|err| {
                AppCommandError::configuration_invalid(format!(
                    "cannot parse {}: {err}",
                    config_path.display()
                ))
            })?,
            None => Map::new(),
        };

        let servers_map = doc
            .entry("mcpServers".to_string())
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .ok_or_else(|| {
                AppCommandError::configuration_invalid(format!(
                    "'mcpServers' in {} must be a JSON object",
                    config_path.display()
                ))
            })?;

        let mut added = Vec::new();
        let mut updated = Vec::new();
        let mut skipped = Vec::new();

        for item in servers {
            let key = item.key.trim().to_string();
            let exists = servers_map.contains_key(&key);
            if !exists && !is_valid_new_key(&key) {
                return Err(AppCommandError::invalid_input(format!(
                    "invalid MCP server name '{key}': use 1-64 ASCII letters, digits, '_' or '-'"
                )));
            }
            if exists && !overwrite {
                skipped.push(key);
                continue;
            }
            let existing_obj = servers_map.get(&key).and_then(Value::as_object);
            let existing_enabled = existing_obj
                .map(|obj| {
                    if let Some(d) = obj.get("disabled").and_then(Value::as_bool) {
                        !d
                    } else {
                        obj.get("enabled").and_then(Value::as_bool).unwrap_or(true)
                    }
                })
                .unwrap_or(true);
            let enabled = item.enabled.unwrap_or(existing_enabled);
            let entry_val = definition_to_project_entry(&item.definition, enabled, existing_obj);
            servers_map.insert(key.clone(), entry_val);
            if exists {
                updated.push(key);
            } else {
                added.push(key);
            }
        }

        if !added.is_empty() || !updated.is_empty() {
            write_project_mcp_doc(&config_path, &doc)?;
        }

        Ok(ProjectMcpUpsertResult {
            project_path: project_dir.to_string_lossy().to_string(),
            config_path: config_path.to_string_lossy().to_string(),
            added,
            updated,
            skipped,
            servers: servers_from_doc(&doc),
        })
    })
    .await
    .map_err(|e| AppCommandError::task_execution_failed(format!("project MCP upsert: {e}")))?
}

/// Enable or disable a single server in `<project_path>/.mcp.json`.
pub async fn mcp_project_set_enabled_core(
    project_path: &str,
    key: &str,
    enabled: bool,
) -> Result<ProjectMcpListResult, AppCommandError> {
    let project_dir = validate_project_dir(project_path)?;
    let key = key.trim().to_string();
    if key.is_empty() {
        return Err(AppCommandError::invalid_input(
            "MCP server key must not be empty",
        ));
    }

    let _guard = lock::acquire().await.map_err(|e| {
        super::coded_error(
            AppCommandError::task_execution_failed(format!("MCP lock busy: {}", e.code())),
            e.code(),
            e.detail(),
        )
    })?;

    tokio::task::spawn_blocking(move || {
        let config_path = project_mcp_file_path(&project_dir);
        let Some(bytes) = fsio::read_bytes(&config_path).map_err(|err| {
            AppCommandError::io(err).with_detail(config_path.display().to_string())
        })? else {
            return Err(AppCommandError::not_found(format!(
                "{} does not exist",
                config_path.display()
            )));
        };

        let mut doc = parse_project_mcp_doc(&bytes).map_err(|err| {
            AppCommandError::configuration_invalid(format!(
                "cannot parse {}: {err}",
                config_path.display()
            ))
        })?;

        let entry_obj = doc
            .get_mut("mcpServers")
            .and_then(Value::as_object_mut)
            .and_then(|servers| servers.get_mut(&key))
            .and_then(Value::as_object_mut)
            .ok_or_else(|| {
                AppCommandError::not_found(format!(
                    "MCP server '{key}' not found in {}",
                    config_path.display()
                ))
            })?;

        entry_obj.remove("enabled");
        if enabled {
            entry_obj.remove("disabled");
        } else {
            entry_obj.insert("disabled".to_string(), Value::Bool(true));
        }

        write_project_mcp_doc(&config_path, &doc)?;

        Ok(ProjectMcpListResult {
            project_path: project_dir.to_string_lossy().to_string(),
            config_path: config_path.to_string_lossy().to_string(),
            exists: true,
            parse_error: None,
            servers: servers_from_doc(&doc),
        })
    })
    .await
    .map_err(|e| AppCommandError::task_execution_failed(format!("project MCP toggle: {e}")))?
}

/// Remove a server from `<project_path>/.mcp.json`.
pub async fn mcp_project_remove_core(
    project_path: &str,
    key: &str,
) -> Result<ProjectMcpListResult, AppCommandError> {
    let project_dir = validate_project_dir(project_path)?;
    let key = key.trim().to_string();
    if key.is_empty() {
        return Err(AppCommandError::invalid_input(
            "MCP server key must not be empty",
        ));
    }

    let _guard = lock::acquire().await.map_err(|e| {
        super::coded_error(
            AppCommandError::task_execution_failed(format!("MCP lock busy: {}", e.code())),
            e.code(),
            e.detail(),
        )
    })?;

    tokio::task::spawn_blocking(move || {
        let config_path = project_mcp_file_path(&project_dir);
        let Some(bytes) = fsio::read_bytes(&config_path).map_err(|err| {
            AppCommandError::io(err).with_detail(config_path.display().to_string())
        })? else {
            return read_project_mcp_list(&project_dir);
        };

        let mut doc = parse_project_mcp_doc(&bytes).map_err(|err| {
            AppCommandError::configuration_invalid(format!(
                "cannot parse {}: {err}",
                config_path.display()
            ))
        })?;

        let removed = doc
            .get_mut("mcpServers")
            .and_then(Value::as_object_mut)
            .and_then(|servers| servers.remove(&key))
            .is_some();

        if removed {
            write_project_mcp_doc(&config_path, &doc)?;
        }

        Ok(ProjectMcpListResult {
            project_path: project_dir.to_string_lossy().to_string(),
            config_path: config_path.to_string_lossy().to_string(),
            exists: true,
            parse_error: None,
            servers: servers_from_doc(&doc),
        })
    })
    .await
    .map_err(|e| AppCommandError::task_execution_failed(format!("project MCP remove: {e}")))?
}

/// Load enabled, agent-compatible project MCP servers from `<working_dir>/.mcp.json`
/// in canonical JSON format for ACP wire injection.
///
/// Errors are logged and ignored so a malformed `.mcp.json` never prevents an
/// ACP session from starting.
pub(crate) fn project_servers_for_session(
    agent_type: AgentType,
    env: &AgentEnv,
    working_dir: &Path,
) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    let config_path = project_mcp_file_path(working_dir);
    if !config_path.is_file() {
        return out;
    }

    // Avoid double-loading if the workspace happens to be the directory holding
    // this agent's own global config (e.g. `$HOME/.mcp.json` for CodeBuddy).
    let app_spec = app_of(agent_type).map(|app| {
        let paths = resolve_paths(app, env);
        (spec(app), paths.servers)
    });
    if let Some((_, ref global_path)) = app_spec {
        let same_file = global_path == &config_path
            || match (
                std::fs::canonicalize(global_path),
                std::fs::canonicalize(&config_path),
            ) {
                (Ok(a), Ok(b)) => a == b,
                _ => false,
            };
        if same_file {
            return out;
        }
    }

    let bytes = match fsio::read_bytes(&config_path) {
        Ok(Some(b)) => b,
        Ok(None) => return out,
        Err(err) => {
            tracing::warn!(
                target: "codeg_lib::commands::mcp_engine::project",
                agent = %agent_type,
                path = %config_path.display(),
                "[MCP] failed to read project MCP config: {err}"
            );
            return out;
        }
    };

    let doc = match parse_project_mcp_doc(&bytes) {
        Ok(doc) => doc,
        Err(err) => {
            tracing::warn!(
                target: "codeg_lib::commands::mcp_engine::project",
                agent = %agent_type,
                path = %config_path.display(),
                "[MCP] failed to parse project MCP config: {err}"
            );
            return out;
        }
    };

    for entry in servers_from_doc(&doc) {
        if !entry.enabled || entry.reserved {
            continue;
        }
        let Some(definition) = entry.definition else {
            tracing::warn!(
                target: "codeg_lib::commands::mcp_engine::project",
                agent = %agent_type,
                server = %entry.key,
                path = %config_path.display(),
                "[MCP] skipping unusable project MCP server entry"
            );
            continue;
        };
        if app_spec
            .as_ref()
            .is_some_and(|(agent_spec, _)| !agent_spec.supports(definition.transport()))
        {
            continue;
        }
        out.insert(entry.key, definition.to_canonical_json());
    }
    out
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn mcp_project_list(
    project_path: String,
) -> Result<ProjectMcpListResult, AppCommandError> {
    mcp_project_list_core(&project_path).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn mcp_project_upsert(
    project_path: String,
    servers: Vec<ProjectMcpServerInput>,
    overwrite: Option<bool>,
) -> Result<ProjectMcpUpsertResult, AppCommandError> {
    mcp_project_upsert_core(&project_path, servers, overwrite.unwrap_or(false)).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn mcp_project_set_enabled(
    project_path: String,
    key: String,
    enabled: bool,
) -> Result<ProjectMcpListResult, AppCommandError> {
    mcp_project_set_enabled_core(&project_path, &key, enabled).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn mcp_project_remove(
    project_path: String,
    key: String,
) -> Result<ProjectMcpListResult, AppCommandError> {
    mcp_project_remove_core(&project_path, &key).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn project_mcp_crud_and_session_injection_roundtrip() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let project = tmp.path().join("my-project");
        std::fs::create_dir_all(&project).unwrap();
        let project_str = project.to_string_lossy().to_string();

        // Missing .mcp.json returns empty list without error
        let initial = mcp_project_list_core(&project_str).await.expect("list");
        assert!(!initial.exists);
        assert!(initial.servers.is_empty());
        assert!(initial.parse_error.is_none());

        // Pre-seed an unrelated top-level key and verify it is preserved
        std::fs::write(
            project.join(PROJECT_MCP_FILENAME),
            r#"{"customTopLevel": 42, "mcpServers": {}}"#,
        )
        .unwrap();

        let upsert = mcp_project_upsert_core(
            &project_str,
            vec![
                ProjectMcpServerInput {
                    key: "metis-reverse".to_string(),
                    definition: McpDefinition::Stdio {
                        command: "uvx".to_string(),
                        args: vec![
                            "--from".to_string(),
                            "git+https://example.com/metis-reverse.git".to_string(),
                            "metis-reverse".to_string(),
                        ],
                        env: BTreeMap::from([("TOKEN".to_string(), "abc".to_string())]),
                    },
                    enabled: None,
                },
                ProjectMcpServerInput {
                    key: "remote-docs".to_string(),
                    definition: McpDefinition::Http {
                        url: "https://docs.example.com/mcp".to_string(),
                        headers: BTreeMap::from([(
                            "Authorization".to_string(),
                            "Bearer secret".to_string(),
                        )]),
                    },
                    enabled: None,
                },
            ],
            false,
        )
        .await
        .expect("upsert");

        assert_eq!(upsert.added, vec!["metis-reverse", "remote-docs"]);
        assert!(upsert.updated.is_empty());
        assert!(upsert.skipped.is_empty());
        assert_eq!(upsert.servers.len(), 2);

        // Unrelated top-level key preserved
        let raw: Value =
            serde_json::from_str(&std::fs::read_to_string(project.join(PROJECT_MCP_FILENAME)).unwrap())
                .unwrap();
        assert_eq!(raw["customTopLevel"], Value::from(42));

        // Upsert with overwrite=false skips existing
        let skip_res = mcp_project_upsert_core(
            &project_str,
            vec![ProjectMcpServerInput {
                key: "metis-reverse".to_string(),
                definition: McpDefinition::Stdio {
                    command: "other".to_string(),
                    args: vec![],
                    env: BTreeMap::new(),
                },
                enabled: None,
            }],
            false,
        )
        .await
        .expect("upsert skip");
        assert_eq!(skip_res.skipped, vec!["metis-reverse"]);

        // Session injection includes both for Antigravity, Grok, OpenCode
        let env = AgentEnv::inherited();
        let ag_servers = project_servers_for_session(AgentType::Antigravity, &env, &project);
        assert_eq!(ag_servers.len(), 2);
        assert_eq!(ag_servers["metis-reverse"]["type"], "stdio");
        assert_eq!(ag_servers["remote-docs"]["type"], "http");

        // ZCode supports stdio only -> remote-docs filtered out
        let zcode_servers = project_servers_for_session(AgentType::ZCode, &env, &project);
        assert_eq!(zcode_servers.len(), 1);
        assert!(zcode_servers.contains_key("metis-reverse"));

        // Disable metis-reverse -> excluded from session injection
        let disabled = mcp_project_set_enabled_core(&project_str, "metis-reverse", false)
            .await
            .expect("disable");
        assert!(!disabled
            .servers
            .iter()
            .find(|s| s.key == "metis-reverse")
            .unwrap()
            .enabled);
        let ag_after_disable = project_servers_for_session(AgentType::Antigravity, &env, &project);
        assert_eq!(ag_after_disable.len(), 1);
        assert!(!ag_after_disable.contains_key("metis-reverse"));

        // Re-enable -> included again
        mcp_project_set_enabled_core(&project_str, "metis-reverse", true)
            .await
            .expect("enable");
        let ag_after_enable = project_servers_for_session(AgentType::Antigravity, &env, &project);
        assert_eq!(ag_after_enable.len(), 2);

        // Remove remote-docs
        let after_remove = mcp_project_remove_core(&project_str, "remote-docs")
            .await
            .expect("remove");
        assert_eq!(after_remove.servers.len(), 1);
        assert_eq!(after_remove.servers[0].key, "metis-reverse");

        // Reserved key rejected
        let reserved_err = mcp_project_upsert_core(
            &project_str,
            vec![ProjectMcpServerInput {
                key: RESERVED_KEY.to_string(),
                definition: McpDefinition::Stdio {
                    command: "echo".to_string(),
                    args: vec![],
                    env: BTreeMap::new(),
                },
                enabled: None,
            }],
            true,
        )
        .await;
        assert!(reserved_err.is_err());
    }
}
