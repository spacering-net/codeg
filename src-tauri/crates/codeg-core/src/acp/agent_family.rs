//! Which built-in agent a user-registered agent is a copy of.
//!
//! A custom agent is just a launch recipe: a command, its arguments and an
//! environment. Some of the variables in that environment are read by the CLI
//! itself (they work for any agent, unchanged), but the ones the Codeg settings
//! panels write are **codeg-side knobs**: the CLI reads no such variable, and
//! codeg turns it into a launch flag or a launch policy
//! (`AGY_DANGEROUSLY_SKIP_PERMISSIONS` → `--dangerously-skip-permissions`,
//! `KIRO_TRUST_ALL_TOOLS` → `--trust-all-tools`, `CURSOR_MODEL` → `--model`,
//! `CURSOR_FORCE` → `--force`, `CODEX_CONFIG` → the merged codex config, …).
//!
//! Every one of those was keyed on `AgentType`, and a custom agent is
//! `AgentType::Custom(_)`, which matched none of the arms — so its knobs were
//! handed to a process that ignores them and nothing happened. This module
//! recovers the identity a custom agent lost: which built-in CLI it launches.
//!
//! The answer comes from the registered launch recipe's command name, never
//! from the registry id, the display name or the user's description: a custom
//! agent called `antigravity-b` running `agy acp` IS the Antigravity CLI, and
//! one called `antigravity` running something else is not. Names of the
//! built-in CLIs are the identity, so a custom agent pinned to any version of
//! an official adapter (including a fork that keeps the console-script name)
//! gets the same treatment as the built-in entry, and one codeg has never seen
//! gets none of it.
//!
//! This is deliberately NOT a re-typing of the agent: `AgentType` stays
//! `Custom(id)` everywhere the *identity* matters — the binary cache directory,
//! the scratch directory, the settings row, the metadata ([`super::registry`]),
//! transcripts, and everything the frontend keys on the registry id.

use crate::acp::registry::AgentDistribution;
use crate::models::agent::AgentType;

/// The built-in agent whose launch recipe `agent_type` shares.
///
/// Built-ins answer with themselves, so callers can ask unconditionally. An
/// agent with no registered recipe (a deleted custom agent) or a command codeg
/// does not recognize answers with `agent_type`, keeping every knob off — the
/// same fail-closed answer custom agents got before, for the ones codeg cannot
/// identify.
pub fn builtin_family(agent_type: AgentType) -> AgentType {
    let AgentType::Custom(id) = agent_type else {
        return agent_type;
    };
    let Some(meta) = crate::acp::custom_registry::get(id) else {
        return agent_type;
    };
    family_of_distribution(&meta.distribution).unwrap_or(agent_type)
}

fn family_of_distribution(distribution: &AgentDistribution) -> Option<AgentType> {
    match distribution {
        AgentDistribution::Npx { cmd, .. }
        | AgentDistribution::Binary { cmd, .. }
        | AgentDistribution::System { cmd, .. } => family_of_command(cmd),
        // No built-in ships through `uvx` today, so this only ever answers for
        // a custom Python agent that installs the same console script as a
        // built-in CLI (and, being a `uvx` recipe, the very same name on PATH
        // as its fallback launcher).
        AgentDistribution::Uvx {
            cmd, system_cmd, ..
        } => family_of_command(cmd)
            .or_else(|| system_cmd.and_then(|(system, _)| family_of_command(system))),
    }
}

/// Console-script / executable names of the built-in CLIs, as each built-in
/// registry entry launches them (see `registry::builtin_acp_agents`).
///
/// `qodercli` is the name `commands::acp::npx_command_name` resolves Qoder to
/// outside Windows; `agy` is the Antigravity CLI's own name.
///
/// The retired standalone Antigravity server (`agy_acp_server`) is deliberately
/// absent: it is a different adapter that reads `GEMINI_HOME` and takes none of
/// `agy acp`'s flags, so the native CLI's launch policy (which strips
/// `GEMINI_HOME` and appends `acp` flags) would break it.
const COMMAND_FAMILIES: &[(&str, AgentType)] = &[
    ("claude-agent-acp", AgentType::ClaudeCode),
    ("codex-acp", AgentType::Codex),
    ("gemini", AgentType::Gemini),
    ("openclaw", AgentType::OpenClaw),
    ("cline", AgentType::Cline),
    ("opencode", AgentType::OpenCode),
    ("hermes", AgentType::Hermes),
    ("codebuddy", AgentType::CodeBuddy),
    ("kimi", AgentType::KimiCode),
    ("pi-acp", AgentType::Pi),
    ("grok", AgentType::Grok),
    ("cursor-agent", AgentType::Cursor),
    ("zcode-acp-server", AgentType::ZCode),
    ("deepseek-acp", AgentType::DeepSeek),
    ("qoder", AgentType::Qoder),
    ("qodercli", AgentType::Qoder),
    ("antigravity", AgentType::Antigravity),
    ("agy", AgentType::Antigravity),
    ("kiro-cli", AgentType::Kiro),
    ("traecli", AgentType::Trae),
    ("traex", AgentType::Trae),
    ("mcode", AgentType::MiniMaxCode),
    ("command-code", AgentType::CommandCode),
];

/// The family of a launch command: its file name without directory or an
/// executable suffix (`.exe`, `.cmd`, `.bat`), compared case-insensitively
/// (Windows and macOS installs both ship the same binary under different
/// casings, and a custom agent may carry a full path). Any other suffix is part
/// of the name — `qoder.dev` or `agy.backup` is not the CLI codeg knows.
fn family_of_command(cmd: &str) -> Option<AgentType> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Split on both separators: a recipe written on Windows keeps its
    // backslashes even when the registry is hydrated on another platform.
    let leaf = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let name = [".exe", ".cmd", ".bat"]
        .iter()
        .find_map(|suffix| {
            let cut = leaf.len().checked_sub(suffix.len())?;
            (leaf.is_char_boundary(cut) && leaf[cut..].eq_ignore_ascii_case(suffix))
                .then(|| &leaf[..cut])
        })
        .unwrap_or(leaf);
    COMMAND_FAMILIES
        .iter()
        .find(|(command, _)| name.eq_ignore_ascii_case(command))
        .map(|(_, family)| *family)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::custom_registry::{
        build_meta, hydrate, hydrate_test_guard, CustomAgentDef, CustomAgentSpec,
        CustomDistributionKind, NpxSpec,
    };

    /// A definition that launches `package` through npx, the way the settings
    /// form stores one.
    fn npx_def(registry_id: &str, package: &str) -> CustomAgentDef {
        CustomAgentDef {
            registry_id: registry_id.to_string(),
            name: registry_id.to_string(),
            description: String::new(),
            version: String::new(),
            distribution_kind: CustomDistributionKind::Npx,
            spec: CustomAgentSpec {
                npx: Some(NpxSpec {
                    package: package.to_string(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            icon_url: None,
            skills_shared_store: false,
            skills_dir: None,
            source: Default::default(),
            version_probe: None,
            supports_mcp: true,
        }
    }

    #[test]
    fn built_in_agents_are_their_own_family() {
        for agent in crate::acp::registry::builtin_acp_agents() {
            assert_eq!(builtin_family(agent), agent);
        }
    }

    #[test]
    fn a_registered_agent_joins_the_family_of_the_cli_it_launches() {
        let _guard = hydrate_test_guard();
        let defs = vec![
            // A user's own copy of an official adapter: the id and display name
            // say nothing (`antigravity-b` here), only the command does.
            npx_def(
                "antigravity-b",
                "@agentclientprotocol/claude-agent-acp@0.117.1",
            ),
            npx_def("my-codex", "@agentclientprotocol/codex-acp@2.15.0"),
            // A newer (or forked) build of an official adapter keeps the
            // console-script name and with it the same relaunch knobs.
            npx_def("codex-next", "@agentclientprotocol/codex-acp@9.0.0"),
        ];
        let errors = hydrate(&defs);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(
            builtin_family(AgentType::custom("antigravity-b").unwrap()),
            AgentType::ClaudeCode
        );
        assert_eq!(
            builtin_family(AgentType::custom("my-codex").unwrap()),
            AgentType::Codex
        );
        assert_eq!(
            builtin_family(AgentType::custom("codex-next").unwrap()),
            AgentType::Codex
        );
        hydrate(&[]);
    }

    #[test]
    fn an_unknown_or_unregistered_agent_keeps_nothing() {
        let _guard = hydrate_test_guard();
        // Unregistered (never added, or deleted while conversations point at it).
        let unregistered = AgentType::custom("ghost").unwrap();
        assert_eq!(builtin_family(unregistered), unregistered);

        let errors = hydrate(&[npx_def("mystery", "left-pad@1.3.0")]);
        assert!(errors.is_empty(), "{errors:?}");
        let mystery = AgentType::custom("mystery").unwrap();
        assert_eq!(builtin_family(mystery), mystery);
        hydrate(&[]);
    }

    /// The family is read off the saved recipe, so the metadata's own
    /// distribution is what decides — the identity (`agent_type`) stays the
    /// custom one, which is what cache directories, transcripts and settings
    /// rows are keyed on.
    #[test]
    fn the_recipe_decides_and_the_identity_is_untouched() {
        let meta = build_meta(&npx_def(
            "work-claude",
            "@agentclientprotocol/claude-agent-acp@0.117.1",
        ))
        .unwrap();
        assert_eq!(
            family_of_distribution(&meta.distribution),
            Some(AgentType::ClaudeCode)
        );
        assert!(meta.agent_type.is_custom());
    }

    #[test]
    fn command_names_are_matched_by_file_name_not_by_the_whole_recipe() {
        // A Windows install path, a `.exe` suffix and a casing difference all
        // name the same CLI.
        assert_eq!(
            family_of_command(r"C:\Users\u\AppData\Local\agy\bin\AGY.EXE"),
            Some(AgentType::Antigravity)
        );
        assert_eq!(
            family_of_command("/usr/local/bin/kiro-cli"),
            Some(AgentType::Kiro)
        );
        assert_eq!(family_of_command("traex"), Some(AgentType::Trae));
        assert_eq!(family_of_command("qodercli"), Some(AgentType::Qoder));
        assert_eq!(family_of_command("qoder.cmd"), Some(AgentType::Qoder));
        // Not a name codeg knows, and not a substring match either.
        assert_eq!(family_of_command("agy-cli"), None);
        // Only executable suffixes are stripped: anything else names another
        // program.
        assert_eq!(family_of_command("qoder.dev"), None);
        assert_eq!(family_of_command("/opt/agy.backup"), None);
        // The retired standalone server is a different adapter.
        assert_eq!(family_of_command("agy_acp_server.exe"), None);
        assert_eq!(family_of_command(""), None);
    }

    /// Every built-in has to be reachable by the name its own registry entry
    /// launches, or a custom agent wrapping it would silently keep its knobs
    /// dead. Built-ins that ship through npx, binary or system all go through
    /// [`family_of_command`]; none ships through `uvx`.
    #[test]
    fn every_built_in_launch_command_resolves_back_to_itself() {
        for agent in crate::acp::registry::builtin_acp_agents() {
            let meta = crate::acp::registry::get_agent_meta(agent);
            assert_eq!(
                family_of_distribution(&meta.distribution),
                Some(agent),
                "{agent} is not reachable from its own launch recipe"
            );
        }
    }
}
