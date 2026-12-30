//! Which built-in agent a user-registered agent is a copy of.
//!
//! A custom agent is just a launch recipe: a command, its arguments and an
//! environment. Some of the variables in that environment are read by the CLI
//! itself (they work for any agent, unchanged), but the ones the Codeg settings
//! panels write are **codeg-side knobs**: the CLI reads no such variable, and
//! codeg turns it into a launch flag or a launch policy
//! (`AGY_DANGEROUSLY_SKIP_PERMISSIONS` → `--dangerously-skip-permissions`,
//! `KIRO_TRUST_ALL_TOOLS` → `--trust-all-tools`, `CURSOR_MODEL` → `--model`,
//! `CURSOR_FORCE` → `--force`, …).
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
//! gets none of it. The exceptions are the retired ACP adapters of the CLIs
//! codeg now drives natively (see `COMMAND_FAMILIES`).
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

/// Whether `agent_type` is a custom agent whose recipe launches `command`, by
/// the rule [`builtin_family`] goes by. For a CLI that is no built-in of codeg's
/// and still has a dialect of its own.
pub fn custom_agent_runs(agent_type: AgentType, command: &str) -> bool {
    let AgentType::Custom(id) = agent_type else {
        return false;
    };
    let Some(meta) = crate::acp::custom_registry::get(id) else {
        return false;
    };
    match &meta.distribution {
        AgentDistribution::Npx { cmd, .. }
        | AgentDistribution::Binary { cmd, .. }
        | AgentDistribution::System { cmd, .. }
        | AgentDistribution::Uvx { cmd, .. } => command_name(cmd).eq_ignore_ascii_case(command),
        AgentDistribution::Native { .. } => false,
    }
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
        // Built-ins only, and never over ACP.
        AgentDistribution::Native { .. } => None,
    }
}

/// Console-script / executable names of the CLIs that speak ACP, as each
/// built-in registry entry launches them (see `registry::builtin_acp_agents`),
/// and `opencode`: Codeg drives its own OpenCode natively, but the same program
/// still speaks ACP as `opencode acp`, and a custom agent that launches it so
/// keeps that dialect.
///
/// `qodercli` is the name `commands::acp::npx_command_name` resolves Qoder to
/// outside Windows; `agy` is the Antigravity CLI's own name.
///
/// The retired standalone Antigravity server (`agy_acp_server`) is deliberately
/// absent: it is a different adapter that reads `GEMINI_HOME` and takes none of
/// `agy acp`'s flags, so the native CLI's launch policy (which strips
/// `GEMINI_HOME` and appends `acp` flags) would break it.
///
/// So are the retired ACP adapters of Claude Code, Codex, Pi and ZCode —
/// `claude-agent-acp`, `codex-acp`, `pi-acp` and `zcode-acp-server` (whose
/// package installs `zcode-acp`, too). Those four speak no ACP themselves, so
/// their kinds' codeg-side knobs (Claude's `_meta.claudeCode` session options
/// and model-picker settings, Codex's merged config and initial mode, Pi's
/// enabled-model patterns) belong to the native drivers. A custom recipe still
/// running one of those adapters launches and chats as a generic ACP agent; a
/// second Claude Code, Codex, Pi or ZCode with another provider, environment or
/// home is an instance of the built-in, not a custom agent.
const COMMAND_FAMILIES: &[(&str, AgentType)] = &[
    ("gemini", AgentType::Gemini),
    ("openclaw", AgentType::OpenClaw),
    ("cline", AgentType::Cline),
    ("opencode", AgentType::OpenCode),
    ("hermes", AgentType::Hermes),
    ("codebuddy", AgentType::CodeBuddy),
    ("kimi", AgentType::KimiCode),
    ("grok", AgentType::Grok),
    ("cursor-agent", AgentType::Cursor),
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
    ("copilot", AgentType::Copilot),
];

/// The family of a launch command, by its [`command_name`], compared
/// case-insensitively (Windows and macOS installs both ship the same binary
/// under different casings).
fn family_of_command(cmd: &str) -> Option<AgentType> {
    let name = command_name(cmd);
    COMMAND_FAMILIES
        .iter()
        .find(|(command, _)| name.eq_ignore_ascii_case(command))
        .map(|(_, family)| *family)
}

/// A launch command's file name without directory or an executable suffix
/// (`.exe`, `.cmd`, `.bat`): a custom agent may carry a full path. Any other
/// suffix is part of the name — `qoder.dev` or `agy.backup` is not the CLI
/// codeg knows.
fn command_name(cmd: &str) -> &str {
    let trimmed = cmd.trim();
    // Split on both separators: a recipe written on Windows keeps its
    // backslashes even when the registry is hydrated on another platform.
    let leaf = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    [".exe", ".cmd", ".bat"]
        .iter()
        .find_map(|suffix| {
            let cut = leaf.len().checked_sub(suffix.len())?;
            (leaf.is_char_boundary(cut) && leaf[cut..].eq_ignore_ascii_case(suffix))
                .then(|| &leaf[..cut])
        })
        .unwrap_or(leaf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::custom_registry::{
        build_meta, hydrate, hydrate_test_guard, BinaryPlatformSpec, CustomAgentDef,
        CustomAgentSpec, CustomDistributionKind, NpxSpec,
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
            client_capabilities: Default::default(),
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
            // A user's own copy of an official CLI: the id and display name say
            // nothing (`antigravity-b` here), only the command does.
            npx_def("antigravity-b", "cline@3.0.77"),
            npx_def("my-qoder", "@qoder-ai/qodercli@1.2.1"),
            npx_def("my-deepseek", "deepseek-acp@0.14.0"),
            // A newer (or forked) build of an official adapter keeps the
            // console-script name and with it the same relaunch knobs.
            npx_def("deepseek-next", "deepseek-acp@9.0.0"),
        ];
        let errors = hydrate(&defs);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(
            builtin_family(AgentType::custom("antigravity-b").unwrap()),
            AgentType::Cline
        );
        assert_eq!(
            builtin_family(AgentType::custom("my-qoder").unwrap()),
            AgentType::Qoder
        );
        assert_eq!(
            builtin_family(AgentType::custom("my-deepseek").unwrap()),
            AgentType::DeepSeek
        );
        assert_eq!(
            builtin_family(AgentType::custom("deepseek-next").unwrap()),
            AgentType::DeepSeek
        );
        hydrate(&[]);
    }

    /// Claude Code, Codex, Pi and ZCode speak no ACP themselves, so a custom recipe
    /// still running one of their retired adapters belongs to no built-in family:
    /// it is generic ACP under its own id, whatever npm scope or version it
    /// installs the adapter from.
    #[test]
    fn a_registered_retired_adapter_is_generic_acp() {
        let _guard = hydrate_test_guard();
        let defs = vec![
            npx_def(
                "work-claude",
                "@agentclientprotocol/claude-agent-acp@0.118.1",
            ),
            // The adapter's earlier npm home installs the same console script.
            npx_def("zed-claude", "@zed-industries/claude-agent-acp@0.10.0"),
            npx_def("my-codex", "@agentclientprotocol/codex-acp@2.16.1"),
            npx_def("my-pi", "pi-acp@0.0.36"),
            npx_def("my-zcode", "zcode-acp-server@0.118.5"),
            // Registered alongside: a CLI that still speaks ACP keeps its family.
            npx_def("my-cline", "cline@3.0.77"),
        ];
        let errors = hydrate(&defs);
        assert!(errors.is_empty(), "{errors:?}");
        for id in ["work-claude", "zed-claude", "my-codex", "my-pi", "my-zcode"] {
            let agent = AgentType::custom(id).unwrap();
            assert_eq!(builtin_family(agent), agent, "{id}");
        }
        assert_eq!(
            builtin_family(AgentType::custom("my-cline").unwrap()),
            AgentType::Cline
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

    #[test]
    fn a_custom_agent_runs_the_command_its_recipe_names() {
        let _guard = hydrate_test_guard();
        let mut path = npx_def("droid-by-path", "some-build@1.0.0");
        if let Some(npx) = &mut path.spec.npx {
            npx.cmd = Some(r"C:\tools\DROID.exe".to_string());
        }
        // Called droid, running something else.
        let errors = hydrate(&[
            npx_def("factory-droid", "droid@1.42.0"),
            path,
            npx_def("droid", "left-pad@1.3.0"),
        ]);
        assert!(errors.is_empty(), "{errors:?}");
        for (id, runs) in [
            ("factory-droid", true),
            ("droid-by-path", true),
            ("droid", false),
            ("ghost", false),
        ] {
            let agent = AgentType::custom(id).unwrap();
            assert_eq!(custom_agent_runs(agent, "droid"), runs, "{id}");
        }
        assert!(!custom_agent_runs(AgentType::Cline, "cline"));
        hydrate(&[]);
    }

    /// The family is read off the saved recipe, so the metadata's own
    /// distribution is what decides — the identity (`agent_type`) stays the
    /// custom one, which is what cache directories, transcripts and settings
    /// rows are keyed on.
    #[test]
    fn the_recipe_decides_and_the_identity_is_untouched() {
        let def = npx_def("work-deepseek", "deepseek-acp@0.14.0");
        let meta = build_meta(&def).unwrap();
        assert_eq!(
            family_of_distribution(&meta.distribution),
            Some(AgentType::DeepSeek)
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

    /// The retired adapters name no family in any spelling the matcher
    /// normalizes: a full path, a Windows shim or executable, another casing.
    #[test]
    fn retired_adapter_commands_name_no_family_in_any_spelling() {
        for cmd in [
            "claude-agent-acp",
            "codex-acp",
            "pi-acp",
            "zcode-acp-server",
            "zcode-acp",
            "/usr/local/bin/claude-agent-acp",
            "/opt/homebrew/bin/codex-acp",
            "./node_modules/.bin/pi-acp",
            r"C:\Users\u\AppData\Roaming\npm\claude-agent-acp.cmd",
            r"C:\Users\u\AppData\Roaming\npm\codex-acp.exe",
            "PI-ACP.CMD",
            "Claude-Agent-ACP",
        ] {
            assert_eq!(family_of_command(cmd), None, "{cmd}");
        }
        // The same spellings of a CLI that still speaks ACP keep its family.
        assert_eq!(
            family_of_command("/usr/local/bin/deepseek-acp"),
            Some(AgentType::DeepSeek)
        );
        assert_eq!(
            family_of_command(r"C:\Users\u\AppData\Roaming\npm\CLINE.CMD"),
            Some(AgentType::Cline)
        );
    }

    /// The built-ins whose own program speaks no ACP: no launch command leads a
    /// custom agent back to them. OpenCode is driven natively too, but isn't one
    /// of them (`a_custom_opencode_keeps_its_dialect_beside_the_native_one`).
    const NATIVE_KINDS: [AgentType; 4] = [
        AgentType::ClaudeCode,
        AgentType::Codex,
        AgentType::Pi,
        AgentType::ZCode,
    ];

    /// Every built-in that speaks ACP has to be reachable by the name its own
    /// registry entry launches, or a custom agent wrapping it would silently
    /// keep its knobs dead. Built-ins that ship through npx, binary or system
    /// all go through [`family_of_command`]; none ships through `uvx`. A native
    /// built-in's entry launches nothing, so only its command name is asked for.
    #[test]
    fn every_built_in_launch_command_resolves_back_to_itself() {
        for agent in crate::acp::registry::builtin_acp_agents() {
            let distribution = crate::acp::registry::get_agent_meta(agent).distribution;
            let family = match &distribution {
                AgentDistribution::Native { cmd } => {
                    assert_eq!(family_of_distribution(&distribution), None, "{agent}");
                    family_of_command(cmd)
                }
                distribution => family_of_distribution(distribution),
            };
            let expected = (!NATIVE_KINDS.contains(&agent)).then_some(agent);
            assert_eq!(family, expected, "{agent} resolves to the wrong family");
        }
    }

    /// The built-in OpenCode is driven natively. A custom agent that launches
    /// `opencode acp`, however it was installed, still speaks ACP: its family is
    /// OpenCode's, whose dialect it keeps, and it stays an agent of its own.
    #[test]
    fn a_custom_opencode_keeps_its_dialect_beside_the_native_one() {
        use crate::agents::catalog::{record, Protocol};

        let _guard = hydrate_test_guard();
        let mut npm = npx_def("npm-opencode", "opencode-ai@2.5.1");
        if let Some(npx) = &mut npm.spec.npx {
            npx.cmd = Some("opencode".to_string());
        }
        let mut download = npx_def("downloaded-opencode", "");
        download.version = "2.5.1".to_string();
        download.distribution_kind = CustomDistributionKind::Binary;
        download.spec = CustomAgentSpec::default();
        download.spec.binary.insert(
            crate::acp::registry::current_platform().to_string(),
            BinaryPlatformSpec {
                archive: "https://example.invalid/2.5.1/opencode.zip".to_string(),
                cmd: "./opencode".to_string(),
                args: vec!["acp".to_string()],
                ..Default::default()
            },
        );
        let defs = vec![npm, download];
        let errors = hydrate(&defs);
        assert!(errors.is_empty(), "{errors:?}");
        for id in ["npm-opencode", "downloaded-opencode"] {
            let agent = AgentType::custom(id).unwrap();
            assert_eq!(builtin_family(agent), AgentType::OpenCode, "{id}");
            assert!(agent.is_custom() && record(agent).is_none(), "{id}");
        }
        let built_in = record(AgentType::OpenCode).expect("a catalog record");
        assert_eq!(built_in.protocol, Protocol::NativeOpenCode);
        hydrate(&[]);
    }

    /// The built-in ZCode is driven natively. A custom agent that starts the
    /// community's bridge to it is an ACP agent as any other, and one of its own.
    #[test]
    fn a_custom_zcode_bridge_is_generic_acp_beside_the_native_one() {
        use crate::agents::catalog::{record, Protocol};

        let _guard = hydrate_test_guard();
        let mut named = npx_def("named-bridge", "zcode-acp-server@0.118.5");
        if let Some(npx) = &mut named.spec.npx {
            npx.cmd = Some("zcode-acp".to_string());
        }
        let errors = hydrate(&[npx_def("bridge", "zcode-acp-server@0.118.5"), named]);
        assert!(errors.is_empty(), "{errors:?}");
        for id in ["bridge", "named-bridge"] {
            let agent = AgentType::custom(id).unwrap();
            assert_eq!(builtin_family(agent), agent, "{id}");
            assert!(agent.is_custom() && record(agent).is_none(), "{id}");
        }
        let built_in = record(AgentType::ZCode).expect("a catalog record");
        assert_eq!(built_in.protocol, Protocol::NativeZCode);
        hydrate(&[]);
    }
}
