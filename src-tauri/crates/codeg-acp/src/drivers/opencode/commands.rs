//! opencode driver: `commands`. What a message that starts with `/name` does.
//!
//! - `/compact` is the API's `compact`, as the prompt's turn.
//! - One of the folder's commands runs through the API's `command`, with what
//!   follows it as its arguments. Most send a message, whose execution is the
//!   prompt's turn. One that sends none, or fails, is answered with a message of
//!   Codeg's, what it said if anything, and the dispatch is `Handled`.
//! - A skill's name is no command: the message goes as it is, with the skill
//!   attached.
//! - Any other `/word` is text for the model.

use codeg_protocol::agent::SlashCommand;

use super::types::{CommandInfo, SkillAttachment, SkillInfo};

/// OpenCode has no command for it: it is a call of its own.
pub const COMPACT: &str = "compact";

/// The name after the slash a message starts with, and what follows it.
pub fn slash(text: &str) -> Option<(&str, &str)> {
    let text = text.trim().strip_prefix('/')?;
    let (name, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    (!name.is_empty()).then(|| (name, rest.trim()))
}

/// What a message asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    Compact,
    Command {
        name: String,
        arguments: String,
    },
    /// The model reads it.
    Message {
        skills: Vec<SkillAttachment>,
    },
}

/// What the message `text` asks for, in a folder with these commands and
/// skills.
pub fn asked(text: &str, commands: &[CommandInfo], skills: &[SkillInfo]) -> Asked {
    let Some((name, arguments)) = slash(text) else {
        return Asked::Message { skills: Vec::new() };
    };
    if name == COMPACT {
        return Asked::Compact;
    }
    if commands.iter().any(|command| command.name == name) {
        return Asked::Command {
            name: name.to_owned(),
            arguments: arguments.to_owned(),
        };
    }
    let named = skills.iter().find(|skill| skill.id == name);
    let skills = named.map(|skill| SkillAttachment {
        id: skill.id.clone(),
    });
    Asked::Message {
        skills: skills.into_iter().collect(),
    }
}

/// What there is to type: the folder's commands, `/compact`, and the skills no
/// command has the name of.
pub fn menu(commands: &[CommandInfo], skills: &[SkillInfo]) -> Vec<SlashCommand> {
    let entry = |name: &str, description: Option<&str>| SlashCommand {
        name: name.to_owned(),
        description: description.map(str::to_owned),
        input_hint: None,
    };
    let mut menu: Vec<SlashCommand> = commands
        .iter()
        .filter(|command| command.name != COMPACT)
        .map(|command| entry(&command.name, command.description.as_deref()))
        .collect();
    menu.push(entry(COMPACT, Some("Compact the session")));
    for skill in skills {
        if !menu.iter().any(|known| known.name == skill.id) {
            menu.push(entry(&skill.id, skill.description.as_deref()));
        }
    }
    menu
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

    fn command(name: &str) -> CommandInfo {
        CommandInfo {
            name: name.to_owned(),
            description: None,
        }
    }

    fn skill(id: &str) -> SkillInfo {
        SkillInfo {
            id: id.to_owned(),
            name: id.to_owned(),
            description: Some("A skill".to_owned()),
        }
    }

    #[test]
    fn a_slash_word_nobody_knows_is_for_the_model() {
        let (commands, skills) = ([command("review")], [skill("review"), skill("deploy")]);
        let asked = |text: &str| asked(text, &commands, &skills);
        assert_eq!(asked("/compact now"), Asked::Compact);
        let review = Asked::Command {
            name: "review".to_owned(),
            arguments: "the last commit".to_owned(),
        };
        assert_eq!(asked("/review the last commit"), review);
        let deploy = SkillAttachment {
            id: "deploy".to_owned(),
        };
        assert_eq!(asked("/deploy"), Asked::Message { skills: vec![deploy] });
        for text in ["/tmp/x is full", "see /review", "hello"] {
            assert_eq!(asked(text), Asked::Message { skills: Vec::new() });
        }
    }

    #[test]
    fn a_name_is_offered_once() {
        let menu = menu(
            &[command("review"), command("compact")],
            &[skill("review"), skill("deploy")],
        );
        let names: Vec<&str> = menu.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["review", "compact", "deploy"]);
        assert_eq!(menu[2].description.as_deref(), Some("A skill"));
    }
}
