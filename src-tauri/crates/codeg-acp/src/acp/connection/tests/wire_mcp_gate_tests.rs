//! Wire MCP delivery gate tests.

use super::*;

// Cline keeps the `mcpServers` it is sent and never connects them, so the
// codeg-mcp companion must not be injected: its delegation and feedback
// tools would be advertised to a model that never gets them. Its user
// servers travel through its own settings file instead.
#[test]
fn cline_takes_mcp_from_its_settings_file_not_the_wire() {
    assert!(!agent_delivers_wire_mcp(AgentType::Cline));
    assert!(agent_reads_own_mcp_config(AgentType::Cline));
    assert!(load_mcp_servers_for_agent(AgentType::Cline).is_empty());
}

#[test]
fn an_agent_without_its_own_channel_stays_on_the_wire() {
    for agent_type in [
        AgentType::OpenCode,
        AgentType::Hermes,
        AgentType::CodeBuddy,
        AgentType::Grok,
        AgentType::Cursor,
        AgentType::Qoder,
        AgentType::DeepSeek,
    ] {
        assert!(agent_delivers_wire_mcp(agent_type), "{agent_type}");
    }
    // DeepSeek reads no MCP file at all: the wire is its only channel.
    assert!(!agent_reads_own_mcp_config(AgentType::DeepSeek));
}

// GitHub Copilot starts the servers in its own `mcp-config.json` and the ones
// on `session/new`: the file's stay off the wire.
#[test]
fn copilot_takes_user_servers_from_its_config_and_the_companion_from_the_wire() {
    assert!(agent_delivers_wire_mcp(AgentType::Copilot));
    assert!(agent_reads_own_mcp_config(AgentType::Copilot));
    assert!(load_mcp_servers_for_agent(AgentType::Copilot).is_empty());
}

// TRAE CLI starts both the servers in its `traecli.toml` and the ones on
// `session/new`, so the file's servers stay off the wire (or each would be
// mounted twice) while the wire still carries the codeg-mcp companion.
#[test]
fn trae_takes_user_servers_from_its_config_and_the_companion_from_the_wire() {
    assert!(agent_delivers_wire_mcp(AgentType::Trae));
    assert!(agent_reads_own_mcp_config(AgentType::Trae));
    assert!(load_mcp_servers_for_agent(AgentType::Trae).is_empty());
}

#[test]
fn minimax_code_forwards_client_mcp_and_keeps_delegation_on_the_wire() {
    assert!(agent_delivers_wire_mcp(AgentType::MiniMaxCode));
    assert!(!agent_reads_own_mcp_config(AgentType::MiniMaxCode));
    let dir = tempfile::tempdir().unwrap();
    temp_env::with_var("CODEG_HOME", Some(dir.path()), || {
        let path = crate::acp::minimax_code::mcp_json_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            serde_json::json!({"mcpServers": {
                "stdio": {"command": "test-tool", "args": ["serve"]},
                "http": {"type": "http", "url": "https://example.test/mcp"},
                "sse": {"type": "sse", "url": "https://example.test/events"}
            }})
            .to_string(),
        )
        .unwrap();
        let servers =
            serde_json::to_value(load_mcp_servers_for_agent(AgentType::MiniMaxCode)).unwrap();
        let entries = servers.as_array().unwrap();
        assert_eq!(entries.len(), 3);
        assert!(entries
            .iter()
            .any(|server| server["name"] == "stdio" && server["command"] == "test-tool"));
        for transport in ["http", "sse"] {
            assert!(entries
                .iter()
                .any(|server| server["name"] == transport && server["type"] == transport));
        }
    });
    assert_eq!(
        transcript_dir_for(AgentType::MiniMaxCode),
        Some("codeg-minimax-code")
    );
    assert_ne!(
        transcript_dir_for(AgentType::MiniMaxCode),
        transcript_dir_for(AgentType::Custom("mcode"))
    );
}

/// An agent that keeps its conversations itself is read there: Codeg would list a
/// record of its own next to them.
#[test]
fn only_an_agent_without_a_record_of_its_own_is_recorded() {
    for agent in [AgentType::ClaudeCode, AgentType::DeepSeek, AgentType::ZCode] {
        assert_eq!(transcript_dir_for(agent), None, "{agent}");
    }
    assert_eq!(transcript_dir_for(AgentType::Trae), Some("codeg-trae-cli"));
    assert_eq!(
        transcript_dir_for(AgentType::Custom("zcode-acp")),
        Some("zcode-acp")
    );
}

// Command Code also starts both its `~/.commandcode/mcp.json` servers and
// the ones on `session/new`: the file's stay off the wire, the companion
// rides it.
#[test]
fn command_code_takes_user_servers_from_its_config_and_the_companion_from_the_wire() {
    assert!(agent_delivers_wire_mcp(AgentType::CommandCode));
    assert!(agent_reads_own_mcp_config(AgentType::CommandCode));
    assert!(load_mcp_servers_for_agent(AgentType::CommandCode).is_empty());
}

// OpenCode 2 loads its config's `mcp.servers` itself, and a server sent on
// `session/new` would replace the config entry of the same name with a
// copy missing its codemode, timeout and OAuth settings: the file's servers
// stay off the wire, the companion rides it.
#[test]
fn opencode_takes_user_servers_from_its_config_and_the_companion_from_the_wire() {
    assert!(agent_delivers_wire_mcp(AgentType::OpenCode));
    assert!(agent_reads_own_mcp_config(AgentType::OpenCode));
    assert!(load_mcp_servers_for_agent(AgentType::OpenCode).is_empty());
}

/// [`load_mcp_servers_for_agent_with_env`] with codeg's own environment.
#[cfg(test)]
fn load_mcp_servers_for_agent(agent_type: AgentType) -> Vec<McpServer> {
    load_mcp_servers_for_agent_with_env(agent_type, &crate::parsers::AgentEnv::inherited())
}
