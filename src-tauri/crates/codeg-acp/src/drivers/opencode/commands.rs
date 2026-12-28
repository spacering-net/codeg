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

use super::types::{CommandInfo, SkillInfo};

/// OpenCode has no command for it: it is a call of its own.
pub const COMPACT: &str = "compact";

/// The name after the slash a message starts with, and what follows it.
pub fn slash(text: &str) -> Option<(&str, &str)> {
    let text = text.trim().strip_prefix('/')?;
    let (name, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    (!name.is_empty()).then(|| (name, rest.trim()))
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

    #[test]
    fn a_name_is_offered_once() {
        let command = |name: &str| CommandInfo {
            name: name.to_owned(),
            description: None,
        };
        let skill = |id: &str| SkillInfo {
            id: id.to_owned(),
            name: id.to_owned(),
            description: Some("A skill".to_owned()),
        };
        let menu = menu(
            &[command("review"), command("compact")],
            &[skill("review"), skill("deploy")],
        );
        let names: Vec<&str> = menu.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["review", "compact", "deploy"]);
        assert_eq!(menu[2].description.as_deref(), Some("A skill"));
    }
}
