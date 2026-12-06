//! How an agent's published session title reads as codeg shows it — the part
//! of `codeg_lib`'s `acp::session_title` the history parsers share, so a title
//! read off disk is the string the live path writes.

use codeg_protocol::models::agent::AgentType;

/// Pull a usable session title out of ACP `session_info_update.title`.
///
/// `Undefined` (passed in as `None`) means the update did not touch the title
/// and is ignored. The schema also uses `Null` to mean "clear"; we treat that
/// the same as absent on purpose so an explicit clear cannot wipe the row
/// back to Untitled. Whitespace-only strings are ignored for the same reason.
///
/// The rest of the normalization is the transcript reader's
/// (`parsers::claude::displayed_session_title`, which also drops JetBrains
/// AIR's archive marker), so a title reads the same whichever producer
/// delivers it. For Claude that no longer keeps two live producers equal: its
/// wire title reaches the row only while no transcript reader titles the
/// session (`accept_wire_title`).
/// `parsers::codex::codex_thread_title` reads a codex thread name through
/// this function too, after collapsing it as codex-acp does, so a change here
/// moves both codex producers together.
pub fn native_title_from_session_info(title: Option<&str>) -> Option<String> {
    crate::parsers::claude::displayed_session_title(title?)
}

/// The title `agent_type` published in `session_info_update.title`, as codeg
/// shows it: [`native_title_from_session_info`], except for Kimi Code. Kimi's
/// history parser reads the same title off `state.json` and cuts off the
/// attachments Kimi wrote into it
/// (`parsers::kimi_code::displayed_session_title`). The wire copy has to be
/// cut the same way before it is shortened, or the row is renamed each time
/// one of the two writes it.
pub fn wire_title(agent_type: AgentType, title: Option<&str>) -> Option<String> {
    match agent_type {
        AgentType::KimiCode => crate::parsers::kimi_code::displayed_session_title(title?),
        _ => native_title_from_session_info(title),
    }
}
