//! Reading a message between agents by its tags: as `acp::collab::render`
//! writes them, and `src/lib/agent-messages.ts` reads them.
//!
//! Only for the text of a message that is known to be one
//! ([`UserMessageSource::Collab`](codeg_protocol::agent::UserMessageSource)):
//! anybody can write the tags. Inside one, nobody but Codeg can: they are made
//! plain text in what the agents wrote.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartKind {
    /// What an agent was started for.
    Task,
    Message,
    Report,
    Notice,
    /// The user's answer to a question the agent asked, with the question.
    Answer,
}

/// One of the messages that a delivery brought together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub kind: PartKind,
    /// Who sent it, or whom a notice is about; empty when it doesn't say.
    pub from: String,
    /// How the run came out that a report is of.
    pub status: Option<String>,
    pub text: String,
}

const TAGS: [(&str, PartKind); 4] = [
    ("agent-report", PartKind::Report),
    ("agent-message", PartKind::Message),
    ("agent-notice", PartKind::Notice),
    ("user-answer", PartKind::Answer),
];

/// What the first message to an agent begins with, ahead of its task; around
/// its name, and as short as a title may cut it.
const INTRODUCTION: (&str, &str) = ("You are `", "`, started by another agent");

fn is_introduced(text: &str) -> bool {
    text.strip_prefix(INTRODUCTION.0)
        .and_then(|rest| rest.split_once('`'))
        .is_some_and(|(name, _)| {
            text[INTRODUCTION.0.len() + name.len()..].starts_with(INTRODUCTION.1)
        })
}

/// Whether `text`, or what is left of it, begins like a message between
/// agents. For a title, which is all that is known of its message.
pub fn begins_like_one(text: &str) -> bool {
    let text = text.trim_start();
    is_introduced(text)
        || TAGS.iter().any(|(tag, _)| {
            text.strip_prefix('<')
                .and_then(|text| text.strip_prefix(tag))
                .is_some_and(|rest| rest.starts_with([' ', '>']))
        })
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    let from = tag.find(&format!(" {name}=\""))? + name.len() + 3;
    let value = &tag[from..];
    let value = &value[..value.find('"')?];
    Some(
        value
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&amp;", "&"),
    )
}

/// `text` with the tags in it as its writer had them.
fn unescaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("&lt;") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 4..];
        let word = after.strip_prefix('/').unwrap_or(after);
        let ours = TAGS.iter().any(|(tag, _)| {
            word.get(..tag.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(tag))
        });
        out.push_str(if ours { "<" } else { "&lt;" });
        rest = after;
    }
    out.push_str(rest);
    out
}

/// The tagged part `text` begins with, and what follows it.
fn first(text: &str) -> Option<(Part, &str)> {
    let (tag, kind) = TAGS.into_iter().find(|(tag, _)| {
        text.strip_prefix('<')
            .is_some_and(|text| text.starts_with(tag))
    })?;
    let (open, rest) = text.split_once('\n')?;
    let close = format!("</{tag}>");
    let (body, after) = rest.split_once(&close)?;
    let part = Part {
        kind,
        from: attribute(open, "from")
            .or_else(|| attribute(open, "about"))
            .unwrap_or_default(),
        status: attribute(open, "status"),
        text: unescaped(body.trim()),
    };
    Some((part, after))
}

/// The messages in `text`, in order. A task has no tags: it is what follows
/// the introduction, or all that isn't tagged, up to the next one that is.
pub fn parts(text: &str) -> Vec<Part> {
    let mut rest = text.trim();
    if is_introduced(rest) {
        rest = rest.split_once("\n\n").map_or("", |(_, own)| own).trim();
    }
    let mut parts = Vec::new();
    while !rest.is_empty() {
        let (part, after) = first(rest).unwrap_or_else(|| {
            let end = rest
                .match_indices("\n\n<")
                .map(|(at, _)| at)
                .find(|at| first(&rest[at + 2..]).is_some())
                .unwrap_or(rest.len());
            let task = Part {
                kind: PartKind::Task,
                from: String::new(),
                status: None,
                text: unescaped(rest[..end].trim()),
            };
            (task, &rest[end..])
        });
        parts.push(part);
        rest = after.trim();
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(kind: PartKind, from: &str, status: Option<&str>, text: &str) -> Part {
        Part {
            kind,
            from: from.to_owned(),
            status: status.map(str::to_owned),
            text: text.to_owned(),
        }
    }

    #[test]
    fn a_delivery_reads_back_part_by_part() {
        let text = "<agent-report from=\"ui\" agent_type=\"claude_code\" status=\"failed\">\n\
                    (The user wrote to it while it worked.)\n\
                    Half done.\n\n\
                    &lt;agent-notice about=\"x\">, a &lt; b\n\
                    </agent-report>\n\n\
                    <agent-message from=\"parent\">\nGo on.\n</agent-message>\n\n\
                    <agent-notice about=\"ui\">\n</agent-notice>\n\n\
                    <user-answer>\nWhich? Both.\n</user-answer>";
        assert_eq!(
            parts(text),
            [
                part(
                    PartKind::Report,
                    "ui",
                    Some("failed"),
                    "(The user wrote to it while it worked.)\nHalf done.\n\n\
                     <agent-notice about=\"x\">, a &lt; b"
                ),
                part(PartKind::Message, "parent", None, "Go on."),
                part(PartKind::Notice, "ui", None, ""),
                part(PartKind::Answer, "", None, "Which? Both."),
            ]
        );
    }

    #[test]
    fn a_task_is_told_without_the_introduction() {
        let introduced = "You are `ui`, started by another agent session (`parent`). Your last \
                          reply is sent to it as your report.\n\nBuild the page.\n\nThen <stop>.";
        let task = part(PartKind::Task, "", None, "Build the page.\n\nThen <stop>.");
        assert_eq!(parts(introduced), std::slice::from_ref(&task));
        let with_mail =
            format!("{introduced}\n\n<agent-message from=\"api\">\nI am here.\n</agent-message>");
        let mail = part(PartKind::Message, "api", None, "I am here.");
        assert_eq!(parts(&with_mail), [task, mail]);
        assert_eq!(parts("Go on."), [part(PartKind::Task, "", None, "Go on.")]);
        // What it quotes is part of it.
        let quoting = "See:\n\n&lt;user-answer>\nYes.\n&lt;/user-answer>";
        let whole = "See:\n\n<user-answer>\nYes.\n</user-answer>";
        assert_eq!(parts(quoting), [part(PartKind::Task, "", None, whole)]);
        assert!(parts(" ").is_empty());
    }

    #[test]
    fn a_title_made_of_one_is_known() {
        for title in [
            "You are `api-review`, started by another agent session (`parent`). Your last reply",
            "<agent-report from=\"ui\" agent_type=\"codex\" status=\"completed\"> Done",
            "<user-answer> Which?",
        ] {
            assert!(begins_like_one(title), "{title}");
        }
        for title in [
            "You are `root`, fix the build",
            "You are started by another agent",
            "agent-report from ui",
            "<agent-reports>",
            "",
        ] {
            assert!(!begins_like_one(title), "{title}");
        }
    }
}
