//! ACP dialect for OpenClaw (`openclaw acp`, the bridge to an OpenClaw
//! gateway).

use std::collections::BTreeMap;

use super::{AcpDialect, Launch, LaunchChannel};

pub struct OpenClaw;

impl AcpDialect for OpenClaw {
    /// The gateway knobs as `openclaw acp` flags, after the recipe's own
    /// arguments. OpenClaw ships through npx, the one channel that ever took
    /// them.
    fn launch_args(&self, launch: &Launch<'_>, args: &mut Vec<String>) -> bool {
        if launch.channel != LaunchChannel::Npx {
            return false;
        }
        let flags = gateway_flags(args, launch.knob_env);
        args.extend(flags);
        true
    }
}

/// The flags OpenClaw's env knobs translate to. A flag the recipe already
/// passes (`--flag` or `--flag=value`) is left to the recipe.
fn gateway_flags(recipe: &[String], knobs: &BTreeMap<String, String>) -> Vec<String> {
    let recipe_has = |flag: &str| {
        let prefix = format!("{flag}=");
        recipe
            .iter()
            .any(|arg| arg == flag || arg.starts_with(prefix.as_str()))
    };
    let mut flags = Vec::new();
    if let Some(url) = knobs
        .get("OPENCLAW_GATEWAY_URL")
        .filter(|v| !v.is_empty() && !recipe_has("--url"))
    {
        flags.push("--url".to_string());
        flags.push(url.clone());
    }
    if let Some(key) = knobs
        .get("OPENCLAW_SESSION_KEY")
        .filter(|v| !v.is_empty() && !recipe_has("--session"))
    {
        flags.push("--session".to_string());
        flags.push(key.clone());
    }
    // When creating a new conversation (no session_id to resume), pass
    // --reset-session so OpenClaw mints a fresh transcript instead of
    // appending to the previous one. (Set by codeg for the built-in only —
    // `build_runtime_env_for_agent`; a custom agent gets it only from its own
    // env.)
    if knobs
        .get("OPENCLAW_RESET_SESSION")
        .is_some_and(|v| v == "1")
        && !recipe_has("--reset-session")
    {
        flags.push("--reset-session".to_string());
    }
    flags
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::dialect::dialect_for;
    use crate::models::agent::AgentType;
    use std::path::Path;

    fn knobs(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    /// `args` after the OpenClaw dialect saw an `openclaw` launch on
    /// `channel` with `knob_env`, or `None` when it left the launch alone.
    fn launched(
        channel: LaunchChannel,
        recipe: &[&str],
        knob_env: &BTreeMap<String, String>,
    ) -> Option<Vec<String>> {
        let launch = Launch {
            agent: AgentType::OpenClaw,
            family: AgentType::OpenClaw,
            channel,
            knob_env,
            runtime_env: knob_env,
            cwd: Path::new("/work/project"),
        };
        let mut args: Vec<String> = recipe.iter().map(|a| (*a).to_string()).collect();
        dialect_for(AgentType::OpenClaw)
            .launch_args(&launch, &mut args)
            .then_some(args)
    }

    #[test]
    fn the_gateway_knobs_ride_after_the_recipe() {
        let env = knobs(&[
            ("OPENCLAW_GATEWAY_URL", "ws://127.0.0.1:18789"),
            ("OPENCLAW_SESSION_KEY", "agent:main:main"),
            ("OPENCLAW_RESET_SESSION", "1"),
        ]);
        assert_eq!(
            launched(LaunchChannel::Npx, &["acp"], &env).unwrap(),
            [
                "acp",
                "--url",
                "ws://127.0.0.1:18789",
                "--session",
                "agent:main:main",
                "--reset-session",
            ]
        );
    }

    #[test]
    fn empty_or_unset_knobs_add_nothing() {
        let env = knobs(&[
            ("OPENCLAW_GATEWAY_URL", ""),
            ("OPENCLAW_SESSION_KEY", ""),
            ("OPENCLAW_RESET_SESSION", "0"),
        ]);
        assert_eq!(launched(LaunchChannel::Npx, &["acp"], &env).unwrap(), ["acp"]);
        assert_eq!(
            launched(LaunchChannel::Npx, &["acp"], &BTreeMap::new()).unwrap(),
            ["acp"]
        );
    }

    /// A recipe that pins a flag, in either spelling, keeps its own.
    #[test]
    fn a_flag_the_recipe_passes_is_left_to_it() {
        let env = knobs(&[
            ("OPENCLAW_GATEWAY_URL", "ws://gateway"),
            ("OPENCLAW_SESSION_KEY", "agent:main:main"),
            ("OPENCLAW_RESET_SESSION", "1"),
        ]);
        assert_eq!(
            launched(
                LaunchChannel::Npx,
                &["acp", "--url=ws://mine", "--session", "mine", "--reset-session"],
                &env
            )
            .unwrap(),
            ["acp", "--url=ws://mine", "--session", "mine", "--reset-session"]
        );
        // `--session-key` is not `--session`.
        assert_eq!(
            launched(LaunchChannel::Npx, &["acp", "--session-key", "k"], &env).unwrap(),
            [
                "acp",
                "--session-key",
                "k",
                "--url",
                "ws://gateway",
                "--session",
                "agent:main:main",
                "--reset-session",
            ]
        );
    }

    #[test]
    fn only_the_npx_launch_takes_the_knobs() {
        let env = knobs(&[("OPENCLAW_GATEWAY_URL", "ws://gateway")]);
        for channel in [
            LaunchChannel::Binary,
            LaunchChannel::Uvx,
            LaunchChannel::System,
        ] {
            assert_eq!(launched(channel, &["acp"], &env), None, "{channel:?}");
        }
    }
}
