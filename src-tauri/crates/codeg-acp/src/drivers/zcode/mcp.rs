//! zcode driver: `mcp`. The MCP servers of a conversation.
//!
//! A session has the ones it is opened with. ZCode takes those for all there are:
//! once there is one, it leaves out what the user has set up in ZCode itself
//! (`mcp.servers` in `~/.zcode/cli/config.json`). So these go along
//! ([`with_the_users`]). One of Codeg's has the name when both have it.
//!
//! What a project's files say isn't among them: whether that folder is trusted
//! with it is for ZCode to ask.

use std::collections::HashSet;
use std::path::Path;

use serde_json::{Map, Value};

use super::types::McpServerConfig;
use crate::driver::McpServer;

/// `servers`, as ZCode is told them.
pub fn given(servers: &[McpServer]) -> Vec<McpServerConfig> {
    servers.iter().map(McpServerConfig::of).collect()
}

/// `given`, and what the user has set up in ZCode's `config`. Without any given
/// ZCode finds those by itself.
pub fn with_the_users(given: &[McpServerConfig], config: &Path) -> Vec<McpServerConfig> {
    let mut servers = given.to_vec();
    if !given.is_empty() {
        let names: HashSet<&str> = given.iter().map(McpServerConfig::name).collect();
        let added = configured(config).into_iter().filter(|server| !names.contains(server.name()));
        servers.extend(added);
    }
    servers
}

/// The servers in `config` that are on. What can't be read is left out, as ZCode
/// does.
fn configured(config: &Path) -> Vec<McpServerConfig> {
    let config = std::fs::read(config).ok();
    let config = config.and_then(|text| serde_json::from_slice::<Value>(&text).ok());
    let config = config.unwrap_or_default();
    if config["features"]["mcp"] == Value::Bool(false) {
        return Vec::new();
    }
    let Some(servers) = config["mcp"]["servers"].as_object() else {
        return Vec::new();
    };
    let server = |(name, server): (&String, &Value)| on_the_wire(name, server.as_object()?);
    servers.iter().filter_map(server).map(McpServerConfig::Own).collect()
}

/// The entry `name` of the config, as a command has it: ZCode refuses one it
/// doesn't know all of.
fn on_the_wire(name: &str, server: &Map<String, Value>) -> Option<Map<String, Value>> {
    let is_off = |key: &str| server.get(key) == Some(&Value::Bool(false));
    if name.trim().is_empty() || is_off("enabled") || is_off("enable") {
        return None;
    }
    let text = |key: &str| server.get(key)?.as_str().filter(|text| !text.trim().is_empty());
    let kind = match server.get("type").and_then(Value::as_str) {
        Some("remote") => "http",
        Some(kind) => kind,
        None if text("command").is_some() => "stdio",
        None => "http",
    };
    let mut wire = Map::from_iter([
        ("name".to_owned(), Value::from(name)),
        ("scope".to_owned(), Value::from("user")),
    ]);
    let mut also = vec!["isolation", "protocolVersion", "alwaysLoad", "timeoutMs"];
    match kind {
        "stdio" => {
            wire.insert("command".to_owned(), Value::from(text("command")?));
            let args = server.get("args").cloned().unwrap_or_else(|| Value::Array(Vec::new()));
            wire.insert("args".to_owned(), args);
            wire.insert("env".to_owned(), entries(server, &["env", "environment"])?);
            also.push("cwd");
        }
        "http" | "sse" => {
            wire.insert("type".to_owned(), Value::from(kind));
            wire.insert("url".to_owned(), Value::from(text("url")?));
            wire.insert("headers".to_owned(), entries(server, &["headers", "http_headers"])?);
            also.push("oauth");
        }
        _ => return None,
    }
    for key in also {
        if let Some(value) = server.get(key) {
            wire.insert(key.to_owned(), value.clone());
        }
    }
    Some(wire)
}

/// The map under the first of `keys` there is, as `[{name, value}]`. `None` when
/// it is something else.
fn entries(server: &Map<String, Value>, keys: &[&str]) -> Option<Value> {
    let Some(map) = keys.iter().find_map(|key| server.get(*key)) else {
        return Some(Value::Array(Vec::new()));
    };
    let entry = |(name, value): (&String, &Value)| {
        let value = value.as_str()?;
        Some(serde_json::json!({ "name": name, "value": value }))
    };
    map.as_object()?.iter().map(entry).collect::<Option<Vec<_>>>().map(Value::Array)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;

    fn file(config: Value) -> tempfile::NamedTempFile {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), config.to_string()).unwrap();
        file
    }

    fn codegs(name: &str) -> McpServerConfig {
        McpServerConfig::of(&McpServer::Http {
            name: name.to_owned(),
            url: "http://127.0.0.1:1/mcp".to_owned(),
            headers: BTreeMap::new(),
        })
    }

    fn servers(given: &[McpServerConfig], config: &Path) -> Vec<Value> {
        let servers = with_the_users(given, config);
        servers.iter().map(|server| serde_json::to_value(server).unwrap()).collect()
    }

    #[test]
    fn what_the_user_set_up_goes_along() {
        let config = file(json!({ "mcp": { "servers": {
            "files": { "command": "files-mcp", "environment": { "KEY": "secret" }, "timeout": 5 },
            "docs": {
                "type": "remote", "url": "https://docs.invalid/mcp",
                "http_headers": { "Authorization": "secret" }, "alwaysLoad": true,
            },
            "off": { "type": "stdio", "command": "x", "enabled": false },
            "off-too": { "type": "stdio", "command": "x", "enabled": true, "enable": false },
            "codeg-mcp": { "type": "stdio", "command": "x" },
            "odd": { "type": "stdio", "command": "x", "env": { "PORT": 1 } },
            "none": { "type": "websocket", "url": "wss://x" },
        } } }));
        let given = [codegs("codeg-mcp")];
        let all = servers(&given, config.path());
        assert_eq!(all[0], serde_json::to_value(&given[0]).unwrap());
        assert_eq!(all.len(), 3, "{all:?}");
        let has = |server: Value| all.contains(&server);
        assert!(has(json!({
            "name": "files", "scope": "user", "command": "files-mcp", "args": [],
            "env": [{ "name": "KEY", "value": "secret" }],
        })));
        assert!(has(json!({
            "name": "docs", "scope": "user", "type": "http", "url": "https://docs.invalid/mcp",
            "headers": [{ "name": "Authorization", "value": "secret" }], "alwaysLoad": true,
        })));

        // Their keys are for ZCode alone.
        let told = format!("{:?}", with_the_users(&given, config.path()));
        assert!(told.contains("files") && !told.contains("secret"), "{told}");
        assert!(!told.contains("docs.invalid"), "{told}");
    }

    #[test]
    fn zcode_finds_them_itself_when_it_is_given_none() {
        let config = json!({ "mcp": { "servers": { "files": { "command": "files-mcp" } } } });
        let has = file(config.clone());
        assert_eq!(servers(&[], has.path()), Vec::<Value>::new());
        assert_eq!(servers(&[codegs("a")], has.path()).len(), 2);

        let mut without = config;
        without["features"] = json!({ "mcp": false });
        assert_eq!(servers(&[codegs("a")], file(without).path()).len(), 1);
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(servers(&[codegs("a")], &folder.path().join("none.json")).len(), 1);
    }
}
