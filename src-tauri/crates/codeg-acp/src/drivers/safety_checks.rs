//! What a CLI still asks in the mode that lets everything through: Claude
//! Code about a command that may delete too much or that it can't read, Codex
//! about a forced `rm` (on Windows, a few more). Neither can be told not to where Codeg runs it, so
//! the user may have Codeg say yes itself ([`skipped`]); each driver decides
//! which of its requests are such a check.

use codeg_protocol::agent::ResolvedLaunch;

/// The user's switch, in the agent's own environment: `true`, and Codeg
/// answers for them. No CLI reads it.
pub const SKIP_VAR: &str = "CODEG_SKIP_SAFETY_CHECKS";

/// Whether the user has Codeg answer these checks ([`SKIP_VAR`]). Only the
/// agent's settings say so: one Codeg that another one's agent starts doesn't
/// take the answer over from there.
pub fn skipped(launch: &ResolvedLaunch) -> bool {
    let value = launch.env_set.get(SKIP_VAR);
    value.is_some_and(|value| value.trim().eq_ignore_ascii_case("true"))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use codeg_protocol::agent::{AgentInstanceId, CredentialBinding};
    use codeg_protocol::models::agent::AgentType;

    use super::*;

    #[test]
    fn only_true_has_codeg_answer() {
        let mut launch = ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::Codex),
            program: PathBuf::from("codex"),
            args: Vec::new(),
            env_set: BTreeMap::new(),
            env_remove: Vec::new(),
            home: BTreeMap::new(),
            credential_binding: CredentialBinding::new("codex:checks"),
            provider_binding: None,
        };
        assert!(!skipped(&launch));
        for (value, on) in [
            ("true", true),
            (" True ", true),
            ("false", false),
            ("1", false),
            ("", false),
        ] {
            launch.env_set.insert(SKIP_VAR.to_owned(), value.to_owned());
            assert_eq!(skipped(&launch), on, "{value:?}");
        }
    }
}
