//! ACP dialect for Command Code (`command-code acp`; see
//! [`crate::acp::command_code`]).
//!
//! What it changes from plain ACP: the MCP servers. `command-code acp` loads
//! the ones in its own `~/.commandcode/mcp.json`, which codeg's MCP settings
//! UI manages, so codeg forwards none of the file's on the wire.

use super::{AcpDialect, HandshakeFlag, InitInfo};
use crate::models::agent::AgentType;

pub struct CommandCode;

impl AcpDialect for CommandCode {
    fn handshake_flag(
        &self,
        flag: HandshakeFlag,
        _agent: AgentType,
        _init: Option<&InitInfo<'_>>,
    ) -> bool {
        // `command-code acp` loads `~/.commandcode/mcp.json` and starts what
        // `session/new` carries as well (verified against 1.84.0, 1.86.3,
        // 1.88.0, 1.88.1, 1.88.2 and 1.88.4, a server from each source in one
        // session's tool list), and a name on both sides keeps the file's
        // copy, so forwarding the file's servers would only send them twice.
        // The codeg-mcp companion still goes on the wire. A custom agent of
        // the family has no file codeg manages for it, so it was sent none
        // either way.
        flag == HandshakeFlag::ReadsOwnMcpConfig
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::dialect::dialect_for;

    #[test]
    fn a_command_code_agent_speaks_this_dialect() {
        assert_eq!(
            dialect_for(AgentType::CommandCode).name(),
            std::any::type_name::<CommandCode>()
        );
    }

    #[test]
    fn command_code_reads_its_own_mcp_file_and_takes_the_wire() {
        for agent in [AgentType::CommandCode, AgentType::Custom("my-cmd")] {
            assert!(CommandCode.handshake_flag(HandshakeFlag::ReadsOwnMcpConfig, agent, None));
            assert!(!CommandCode.handshake_flag(HandshakeFlag::NoWireMcp, agent, None));
            assert!(!CommandCode.handshake_flag(HandshakeFlag::EagerCodegMcp, agent, None));
        }
    }
}
