//! zcode driver: `commands`. What a message that starts with `/name` does.
//!
//! ZCode's own app has its input field do these, so the server takes two of them
//! for text the model is to read. They are Codeg's to do:
//!
//! - `/compact` is [`Command::Compact`](super::types::Command::Compact), as the
//!   prompt's turn.
//! - `/goal` is what [`goal`](super::goal) says.
//!
//! `/init` and the user's own commands go as they are: the server puts the text
//! behind them. So does any other `/word`, which the model reads.
//!
//! A skill is called by `$name`. ZCode doesn't list those, so the menu has the
//! ones in the folders that it reads.

use std::path::Path;

use codeg_protocol::agent::SlashCommand;
use codeg_protocol::models::agent::AgentType;

use super::types::CommandInfo;
use crate::acp::types::{AgentSkillItem, AgentSkillScope};
use crate::commands::acp::{list_skills_from_dir, scoped_skill_dirs, SkillStorageKind};

/// What a message asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    Compact,
    Goal(GoalCommand),
    /// ZCode reads it.
    Message,
}

/// What `/goal` asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalCommand {
    /// A new goal, in place of the one there is.
    Set(String),
    Pause,
    Resume,
    Clear,
    /// Say what the goal is.
    Show,
}

/// The name after the slash a message starts with, and what follows it.
pub fn slash(text: &str) -> Option<(&str, &str)> {
    let text = text.trim().strip_prefix('/')?;
    let (name, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    (!name.is_empty()).then(|| (name, rest.trim()))
}

/// What the message `text` asks for.
pub fn asked(text: &str) -> Asked {
    match slash(text) {
        Some(("compact", _)) => Asked::Compact,
        Some(("goal", rest)) => Asked::Goal(goal(rest)),
        _ => Asked::Message,
    }
}

fn goal(rest: &str) -> GoalCommand {
    match rest.to_ascii_lowercase().as_str() {
        "" => GoalCommand::Show,
        "pause" => GoalCommand::Pause,
        "resume" => GoalCommand::Resume,
        "clear" => GoalCommand::Clear,
        _ => {
            let (word, objective) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            let is_replaced = word == "replace" && !objective.trim().is_empty();
            let objective = if is_replaced { objective } else { rest };
            GoalCommand::Set(objective.trim().to_owned())
        }
    }
}

/// Whether `text` starts with one of ZCode's `commands`: such a message can't
/// join a turn that runs.
pub fn is_command(text: &str, commands: &[CommandInfo]) -> bool {
    slash(text).is_some_and(|(name, _)| commands.iter().any(|command| command.name == name))
}

/// What there is to type: ZCode's commands and the skills.
pub fn menu(commands: &[CommandInfo], skills: &[AgentSkillItem]) -> Vec<SlashCommand> {
    let commands = commands.iter().map(|command| SlashCommand {
        name: command.name.clone(),
        description: some(&command.description),
        input_hint: command.input_hint.as_deref().and_then(|hint| hint_of(&command.name, hint)),
    });
    let skills = skills.iter().map(|skill| SlashCommand {
        name: format!("${}", skill.id),
        description: skill.description.as_deref().and_then(some).or_else(|| some(&skill.name)),
        input_hint: None,
    });
    commands.chain(skills).collect()
}

/// The hint for what follows the command `name`: ZCode writes the command in
/// front of it.
fn hint_of(name: &str, hint: &str) -> Option<String> {
    let after = hint.trim().strip_prefix('/').and_then(|hint| hint.strip_prefix(name));
    some(after.unwrap_or(hint))
}

/// `text`, unless there is none.
fn some(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// The skills a session in `cwd` can use, each once, in the order ZCode looks for
/// them: those of the user, then those of the folder. What can't be read has none.
pub fn skills(cwd: &Path) -> Vec<AgentSkillItem> {
    skills_of(cwd, &[AgentSkillScope::Global, AgentSkillScope::Project])
}

fn skills_of(cwd: &Path, scopes: &[AgentSkillScope]) -> Vec<AgentSkillItem> {
    let cwd = cwd.to_string_lossy();
    let mut skills: Vec<AgentSkillItem> = Vec::new();
    for &scope in scopes {
        let dirs = scoped_skill_dirs(AgentType::ZCode, scope, Some(&cwd)).unwrap_or_default();
        for dir in dirs {
            let kind = SkillStorageKind::SkillDirectoryOnly;
            let listed = list_skills_from_dir(scope, &dir, kind).unwrap_or_default();
            for skill in listed {
                if !skills.iter().any(|known| known.id == skill.id) {
                    skills.push(skill);
                }
            }
        }
    }
    skills
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slash_word_is_split_from_what_follows_it() {
        assert_eq!(slash("/goal ship it\nsoon "), Some(("goal", "ship it\nsoon")));
        assert_eq!(slash(" /compact"), Some(("compact", "")));
        assert_eq!(slash("/ review"), None);
        assert_eq!(slash("see /goal"), None);
    }

    #[test]
    fn a_message_asks_for_a_goal_a_compaction_or_an_answer() {
        let set = |objective: &str| Asked::Goal(GoalCommand::Set(objective.to_owned()));
        for (text, expected) in [
            ("/compact", Asked::Compact),
            ("/goal", Asked::Goal(GoalCommand::Show)),
            ("/goal Pause", Asked::Goal(GoalCommand::Pause)),
            ("/goal resume", Asked::Goal(GoalCommand::Resume)),
            ("/goal clear ", Asked::Goal(GoalCommand::Clear)),
            ("/goal\nShip it\nsoon", set("Ship it\nsoon")),
            ("/goal replace Ship it", set("Ship it")),
            ("/goal replace", set("replace")),
            ("/goal resume the download", set("resume the download")),
            ("/goals", Asked::Message),
            ("/init", Asked::Message),
            ("$deploy", Asked::Message),
            ("see /goal", Asked::Message),
        ] {
            assert_eq!(asked(text), expected, "{text}");
        }
    }

    fn command(name: &str, hint: Option<&str>) -> CommandInfo {
        CommandInfo {
            name: name.to_owned(),
            description: String::new(),
            input_hint: hint.map(str::to_owned),
        }
    }

    #[test]
    fn a_command_is_known_by_its_name() {
        let commands = [command("review", None)];
        assert!(is_command("/review the last commit", &commands));
        assert!(!is_command("/reviews", &commands));
        assert!(!is_command("review", &commands));
    }

    #[test]
    fn the_menu_has_the_commands_and_what_follows_them() {
        let menu = menu(
            &[
                command("goal", Some("/goal <objective>")),
                command("compact", Some("/compact")),
                command("review", Some("[path]")),
            ],
            &[],
        );
        let hints: Vec<_> = menu.iter().map(|entry| entry.input_hint.as_deref()).collect();
        assert_eq!(hints, [Some("<objective>"), None, Some("[path]")]);
        assert_eq!(menu[0].description, None);
    }

    #[test]
    fn a_skill_is_listed_once_and_called_by_its_name() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir(folder.path().join(".git")).unwrap();
        for (root, about) in [(".zcode", "For ZCode"), (".agents", "For all")] {
            let skill = folder.path().join(root).join("skills/only-in-this-test");
            std::fs::create_dir_all(&skill).unwrap();
            let text = format!("---\nname: Only here\ndescription: {about}\n---\n");
            std::fs::write(skill.join("SKILL.md"), text).unwrap();
        }
        let skills = skills_of(folder.path(), &[AgentSkillScope::Project]);
        let menu = menu(&[], &skills);
        assert_eq!(menu.len(), 1);
        assert_eq!(menu[0].name, "$only-in-this-test");
        assert_eq!(menu[0].description.as_deref(), Some("For ZCode"));
    }
}
