//! The owner's assistants as the companion lists them: the roster line that
//! crosses the companion socket (`ListAssistants`) and the text the tool's
//! schema and refusals quote it in. Resolving an assistant is the app's
//! `acp::delegation::assistants`.

use serde::{Deserialize, Serialize};

use crate::models::AgentType;

/// One roster line as it crosses the companion socket (`ListAssistants`).
/// Carries what the delegating agent needs to pick an assistant — nothing of
/// its options or instructions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantRosterEntry {
    /// What a companion from before uids names it by — `assistant_id`, which
    /// resolves through `legacy_assistant_id`: the collaboration settings'
    /// assistant it was converted from; 0 for one that was none (such a
    /// companion is not sent it, see [`roster_for_companion`]). Never its
    /// row: that would name another assistant there.
    pub id: i32,
    /// What a call names it by (`bot`).
    #[serde(default)]
    pub uid: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub agent_type: AgentType,
}

/// The roster as a companion is sent it: whole to one that names
/// assistants by uid (`bots`); to one from before uids, only those it can
/// name — the ones converted from the collaboration settings, by that id.
pub fn roster_for_companion(
    roster: Vec<AssistantRosterEntry>,
    bots: bool,
) -> Vec<AssistantRosterEntry> {
    if bots {
        return roster;
    }
    roster.into_iter().filter(|e| e.id > 0).collect()
}

/// Longest description quoted per roster line in the tool schema, in
/// characters: the list rides every session's tool description.
pub const ROSTER_DESCRIPTION_CAP: usize = 160;

pub fn capped(text: &str, cap: usize) -> String {
    let mut out: String = text.chars().take(cap).collect();
    if text.chars().count() > cap {
        out.push('…');
    }
    out
}

/// `9f2c…: Reviewer [Codex CLI] — reviews diffs` — one roster line (by its
/// uid), as both the schema roster and the not-found refusal quote it.
pub fn roster_line(entry: &AssistantRosterEntry, with_description: bool) -> String {
    let key = if entry.uid.is_empty() {
        entry.id.to_string()
    } else {
        entry.uid.clone()
    };
    let mut line = format!("{key}: {} [{}]", entry.name, entry.agent_type);
    let description = entry.description.trim();
    if with_description && !description.is_empty() {
        line.push_str(" — ");
        line.push_str(&capped(description, ROSTER_DESCRIPTION_CAP));
    }
    line
}

/// The sentence appended to `bot`'s schema description: who could be
/// delegated to when the session started. A hint only — see the module docs.
pub fn roster_for_schema(roster: &[AssistantRosterEntry]) -> String {
    if roster.is_empty() {
        return " No assistants could be delegated to when this session started; use this \
                only with a uid taken from a `codeg://bot/<uid>` link in the user's message."
            .to_string();
    }
    let lines: Vec<String> = roster.iter().map(|e| roster_line(e, true)).collect();
    format!(
        " Assistants when this session started (uid: name [agent] — what it is for): {}. \
         An assistant made later can still be used by its uid.",
        lines.join("; ")
    )
}

/// The refusal a call naming an unusable assistant gets. It names the
/// assistants that ARE usable and tells the agent not to fall back to an agent
/// of its choosing: that would drop the assistant's options and instructions
/// without the user ever knowing.
pub fn assistant_not_found_message(asked: &str, roster: &[AssistantRosterEntry]) -> String {
    let available = if roster.is_empty() {
        "There are no usable assistants right now.".to_string()
    } else {
        let lines: Vec<String> = roster.iter().map(|e| roster_line(e, false)).collect();
        format!("Usable assistants: {}.", lines.join("; "))
    };
    format!(
        "No usable assistant {asked}: it does not exist, was deleted or hidden, or the agent \
         its work runs on is turned off. {available} Do not delegate this to another agent \
         instead — tell the user."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: i32, name: &str, description: &str) -> AssistantRosterEntry {
        AssistantRosterEntry {
            id,
            uid: format!("u{id}"),
            name: name.to_string(),
            description: description.to_string(),
            agent_type: AgentType::Codex,
        }
    }

    #[test]
    fn the_schema_roster_lists_each_assistant_with_a_capped_description() {
        let long = "x".repeat(ROSTER_DESCRIPTION_CAP + 20);
        let text = roster_for_schema(&[
            entry(3, "Reviewer", "Reviews diffs"),
            entry(5, "Writer", &long),
        ]);
        assert!(text.contains("u3: Reviewer [Codex CLI] — Reviews diffs; u5: Writer [Codex CLI] — "));
        assert!(text.contains(&format!("{}…", "x".repeat(ROSTER_DESCRIPTION_CAP))));
        assert!(!text.contains(&"x".repeat(ROSTER_DESCRIPTION_CAP + 1)));
        assert!(text.ends_with("An assistant made later can still be used by its uid."));

        let empty = roster_for_schema(&[]);
        assert!(empty.contains("No assistants could be delegated to"));
    }

    #[test]
    fn the_refusal_names_the_usable_assistants_and_forbids_a_fallback() {
        let text = assistant_not_found_message("9", &[entry(3, "Reviewer", "ignored here")]);
        assert!(text.starts_with("No usable assistant 9:"));
        assert!(text.contains("Usable assistants: u3: Reviewer [Codex CLI]."));
        assert!(!text.contains("ignored here"));
        assert!(text.contains("Do not delegate this to another agent instead"));
        assert!(assistant_not_found_message("9", &[]).contains("no usable assistants"));
    }
}
