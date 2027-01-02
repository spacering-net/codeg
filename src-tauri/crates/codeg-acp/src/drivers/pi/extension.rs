//! pi driver: `extension` (task D5). Codeg's Pi extension and how a launch
//! loads it (DESIGN §3.2, §16.4).
//!
//! The extension (`resources/pi-extension/codeg.ts`) registers the MCP
//! servers Codeg hands the session with `registerMcpServer(…, exposure:
//! "direct")`, so Pi gets delegation, questions and feedback through
//! `mcp__codeg__*`. It is embedded here and written, before each launch, to
//! `<root>/codeg-<short sha>.ts` (atomically, and only when the file there
//! differs), so every Pi process loads exactly this build's file; the launch
//! gets `-e <that file>` and the servers in [`MCP_VAR`]. Never `--no-mcp`.
//!
//! A pi-acp-era conversation is resumed the same way: Pi declares the new
//! tool loadout on its first request (`pi-acp-era-resume`), so nothing in the
//! old transcript needs migrating.
//!
//! The variable carries codeg-mcp's session token: it is never logged, and
//! the extension removes it from Pi's environment once read.
//!
//! The extension also limits a launch to one model provider (`source`), so
//! such a launch loads it in the processes that have no server to register
//! too.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::commands::mcp_engine::fsio;
use crate::driver::process::LaunchSpec;
use crate::driver::McpServer;
use crate::drivers::CODEG_MCP_CALL_LIMIT;

/// The extension's source, as shipped.
pub const SOURCE: &str = include_str!("../../../resources/pi-extension/codeg.ts");

/// The variable the extension reads its servers from.
pub const MCP_VAR: &str = "CODEG_PI_MCP";

/// The flag Pi loads an extension with.
pub const EXTENSION_FLAG: &str = "-e";

/// The name Codeg's own MCP server runs under in Codeg (`acp::connection`).
pub const CODEG_MCP_SERVER: &str = "codeg-mcp";

/// The name Pi registers it under: its tools are `mcp__codeg__*`, as in the
/// conversations pi-acp ran.
pub const CODEG_MCP_NAME_IN_PI: &str = "codeg";

/// Where the extension files go by default: a directory of their own under
/// Codeg's data dir, next to the ACP transcripts.
pub fn default_root() -> PathBuf {
    crate::paths::codeg_acp_transcripts_root().with_file_name("pi-extension")
}

/// The extension's file name: its content's short hash, so a file name
/// always holds the same content.
pub fn file_name() -> String {
    let hash = fsio::sha256_hex(SOURCE.as_bytes());
    format!("codeg-{}.ts", &hash[..12])
}

/// Write the extension under `root` unless the file there already holds it;
/// its path either way. A failure is a launch failure (Pi exits at once on
/// an `-e` file it can't load).
pub fn ensure(root: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(root)?;
    let path = root.join(file_name());
    if fsio::read_bytes(&path)?.as_deref() == Some(SOURCE.as_bytes()) {
        return Ok(path);
    }
    fsio::write_atomic(&path, SOURCE.as_bytes())?;
    // Read back: a launch never points Pi at a file that isn't this one.
    if fsio::read_bytes(&path)?.as_deref() != Some(SOURCE.as_bytes()) {
        return Err(std::io::Error::other(format!(
            "{} does not hold Codeg's Pi extension after writing it",
            path.display()
        )));
    }
    Ok(path)
}

/// The name a server is registered under in Pi.
fn name_in_pi(name: &str) -> &str {
    if name == CODEG_MCP_SERVER {
        CODEG_MCP_NAME_IN_PI
    } else {
        name
    }
}

/// The servers as the extension reads them: `mcpServers` entries by name.
/// `None` without servers.
pub fn servers_json(servers: &[McpServer]) -> Option<String> {
    if servers.is_empty() {
        return None;
    }
    let mut entries = Map::new();
    for server in servers {
        let (name, entry) = match server {
            McpServer::Stdio {
                name,
                command,
                args,
                env,
            } => {
                let mut entry = json!({
                    "command": command.to_string_lossy(),
                    "args": args,
                });
                if !env.is_empty() {
                    entry["env"] = string_map(env);
                }
                if name == CODEG_MCP_SERVER {
                    entry["timeout"] = json!(CODEG_MCP_CALL_LIMIT.as_secs());
                }
                (name, entry)
            }
            McpServer::Http { name, url, headers } => {
                let mut entry = json!({ "url": url });
                if !headers.is_empty() {
                    entry["headers"] = string_map(headers);
                }
                (name, entry)
            }
        };
        entries.insert(name_in_pi(name).to_owned(), entry);
    }
    Some(Value::Object(entries).to_string())
}

fn string_map(map: &BTreeMap<String, String>) -> Value {
    Value::Object(
        map.iter()
            .map(|(key, value)| (key.clone(), Value::String(value.clone())))
            .collect(),
    )
}

/// Load the extension at `path` in `spec` and hand it `servers`. The
/// variable is removed when there are none, so an inherited one never
/// reaches Pi.
pub fn apply(spec: &mut LaunchSpec, path: &Path, servers: &[McpServer]) {
    spec.args.extend([
        EXTENSION_FLAG.to_owned(),
        path.to_string_lossy().into_owned(),
    ]);
    spec.env.retain(|(name, _)| name != MCP_VAR);
    spec.env
        .push((MCP_VAR.to_owned(), servers_json(servers).unwrap_or_default()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drivers::pi::source;

    fn codeg_mcp() -> McpServer {
        McpServer::Stdio {
            name: CODEG_MCP_SERVER.to_owned(),
            command: PathBuf::from("/fixture/bin/codeg-mcp"),
            args: vec!["--stdio".to_owned()],
            env: BTreeMap::from([(
                "CODEG_MCP_TOKEN".to_owned(),
                "session-token-fixture".to_owned(),
            )]),
        }
    }

    #[test]
    fn the_source_imports_only_pi_s_own_packages() {
        for line in SOURCE.lines() {
            let line = line.trim();
            if let Some(from) = line.split(" from ").nth(1).filter(|_| {
                line.starts_with("import") || line.starts_with('}')
            }) {
                let module = from.trim_matches(|c| c == '"' || c == '\'' || c == ';');
                assert!(
                    [
                        "@earendil-works/pi-coding-agent",
                        "@earendil-works/pi-ai",
                        "typebox",
                    ]
                    .contains(&module),
                    "{line}"
                );
            }
            assert!(!line.contains("require("), "{line}");
        }
        assert!(SOURCE.contains("registerMcpServer"));
        assert!(SOURCE.contains("exposure: \"direct\""));
        assert!(SOURCE.contains(MCP_VAR));
        // The variables of a launch limited to one provider: the names are
        // the only thing the two sides share.
        for name in [source::SOURCE_VAR, source::KEY_VAR] {
            assert!(SOURCE.contains(&format!("\"{name}\"")), "{name}");
        }
        // It answers no trust question: RPC has no UI there.
        assert!(!SOURCE.contains("project_trust"));
    }

    #[test]
    fn the_file_is_written_once_and_reused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pi-extension");
        let path = ensure(&root).unwrap();
        assert_eq!(path, root.join(file_name()));
        assert!(file_name().starts_with("codeg-") && file_name().ends_with(".ts"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SOURCE);
        let written = std::fs::metadata(&path).unwrap().modified().unwrap();

        // The same content: left alone.
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(ensure(&root).unwrap(), path);
        let again = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(written, again);

        // Another content under that name (a torn write): replaced whole,
        // and no temp file is left beside it.
        std::fs::write(&path, "torn").unwrap();
        assert_eq!(ensure(&root).unwrap(), path);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SOURCE);
        let names: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, [file_name()]);
    }

    #[test]
    fn codeg_s_server_is_registered_as_codeg() {
        let user = McpServer::Http {
            name: "docs".to_owned(),
            url: "https://example.invalid/mcp".to_owned(),
            headers: BTreeMap::from([("Authorization".to_owned(), "Bearer x".to_owned())]),
        };
        let text = servers_json(&[codeg_mcp(), user]).unwrap();
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["codeg"]["command"], "/fixture/bin/codeg-mcp");
        assert_eq!(parsed["codeg"]["args"], json!(["--stdio"]));
        assert_eq!(parsed["codeg"]["env"]["CODEG_MCP_TOKEN"], "session-token-fixture");
        assert!(parsed.get(CODEG_MCP_SERVER).is_none());
        assert_eq!(parsed["codeg"]["timeout"], 86_400);
        assert_eq!(parsed["docs"]["url"], "https://example.invalid/mcp");
        assert!(parsed["docs"].get("timeout").is_none());
        assert_eq!(parsed["docs"]["headers"]["Authorization"], "Bearer x");
        assert_eq!(servers_json(&[]), None);
    }

    #[test]
    fn a_launch_loads_the_extension_and_gets_the_servers_never_no_mcp() {
        let mut spec = LaunchSpec::new("pi");
        spec.args = vec!["--mode".into(), "rpc".into()];
        // Inherited from somewhere: replaced, never doubled.
        spec.env.push((MCP_VAR.to_owned(), "stale".to_owned()));
        let path = Path::new("/fixture/pi-extension/codeg-0123.ts");
        apply(&mut spec, path, &[codeg_mcp()]);
        let at = spec.args.iter().position(|arg| arg == EXTENSION_FLAG).unwrap();
        assert_eq!(spec.args[at + 1], path.to_string_lossy());
        assert!(!spec.args.iter().any(|arg| arg == "--no-mcp"));
        let values: Vec<&String> = spec
            .env
            .iter()
            .filter(|(name, _)| name == MCP_VAR)
            .map(|(_, value)| value)
            .collect();
        assert_eq!(values.len(), 1);
        assert!(values[0].contains("\"codeg\""));

        // No servers: the extension still loads; the variable is removed.
        let mut plain = LaunchSpec::new("pi");
        apply(&mut plain, path, &[]);
        assert!(plain.args.iter().any(|arg| arg == EXTENSION_FLAG));
        assert_eq!(plain.env, [(MCP_VAR.to_owned(), String::new())]);
    }
}
