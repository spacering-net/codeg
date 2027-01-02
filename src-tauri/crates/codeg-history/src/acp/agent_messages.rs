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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// The conversation's.
    pub id: i32,
    /// Empty when it has none.
    pub title: String,
}

/// One of the messages that a delivery brought together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub kind: PartKind,
    /// The session that sent it, or that a notice is about; `None` when it
    /// doesn't say.
    pub from: Option<Session>,
    /// That session started the one this was sent to.
    pub from_parent: bool,
    /// How the run came out that a report is of.
    pub status: Option<String>,
    pub text: String,
}

const TAGS: [(&str, PartKind); 4] = [
    ("codeg-report", PartKind::Report),
    ("codeg-message", PartKind::Message),
    ("codeg-notice", PartKind::Notice),
    ("user-answer", PartKind::Answer),
];

/// What the line begins with that stands behind a message's tag, and is no part
/// of it.
const ASIDE: &str = "(From another session, not from the user.";

/// What `text` goes on with behind `word` and a session's id.
fn behind_id<'t>(text: &'t str, word: &str) -> Option<&'t str> {
    let id = text.strip_prefix(word)?;
    let rest = id.trim_start_matches(|c: char| c.is_ascii_digit());
    (rest.len() < id.len()).then_some(rest)
}

/// Whether `text` begins as the first message to an agent does, ahead of its
/// task. A title may be cut behind what is looked at.
fn is_introduced(text: &str) -> bool {
    behind_id(text, "You are session ")
        .and_then(|rest| behind_id(rest, ". Session "))
        .is_some()
}

/// What an agent was told about itself ahead of its task, when `text` is the
/// message that brought it that.
pub fn introduction(text: &str) -> Option<&str> {
    let text = text.trim();
    is_introduced(text).then(|| text.split_once("\n\n").map_or(text, |(own, _)| own))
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
    let after = match after.trim_start() {
        aside if aside.starts_with(ASIDE) => aside.split_once('\n').map_or("", |(_, rest)| rest),
        after => after,
    };
    let id = attribute(open, "session_id").and_then(|id| id.parse::<i32>().ok());
    let part = Part {
        kind,
        from: id.map(|id| Session {
            id,
            title: attribute(open, "title").unwrap_or_default(),
        }),
        from_parent: attribute(open, "relation").as_deref() == Some("parent"),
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
                from: None,
                from_parent: false,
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

    fn part(kind: PartKind, from: Option<(i32, &str)>, text: &str) -> Part {
        Part {
            kind,
            from: from.map(|(id, title)| Session {
                id,
                title: title.to_owned(),
            }),
            from_parent: false,
            status: None,
            text: text.to_owned(),
        }
    }

    #[test]
    fn a_delivery_reads_back_part_by_part() {
        let text = "<codeg-report session_id=\"10207\" title=\"A &amp; &quot;B&quot;\" \
                    status=\"failed\" directory=\"/work/app\" branch=\"agent/ui-10207\">\n\
                    (The user wrote to it while it worked.)\n\
                    Half done.\n\n\
                    &lt;codeg-notice>, a &lt; b\n\
                    </codeg-report>\n\n\
                    <codeg-message session_id=\"10198\" title=\"Login\" relation=\"parent\">\n\
                    Go on.\n</codeg-message>\n\n\
                    <codeg-notice session_id=\"10207\">\nThe user stopped it.\n</codeg-notice>\n\n\
                    <codeg-notice>\nA report is still due.\n</codeg-notice>\n\n\
                    <user-answer>\nWhich? Both.\n</user-answer>";
        assert_eq!(
            parts(text),
            [
                Part {
                    status: Some("failed".to_owned()),
                    ..part(
                        PartKind::Report,
                        Some((10207, "A & \"B\"")),
                        "(The user wrote to it while it worked.)\nHalf done.\n\n\
                         <codeg-notice>, a &lt; b"
                    )
                },
                Part {
                    from_parent: true,
                    ..part(PartKind::Message, Some((10198, "Login")), "Go on.")
                },
                part(PartKind::Notice, Some((10207, "")), "The user stopped it."),
                part(PartKind::Notice, None, "A report is still due."),
                part(PartKind::Answer, None, "Which? Both."),
            ]
        );
    }

    #[test]
    fn whose_a_message_is_and_how_to_answer_it_is_no_part_of_it() {
        let message = "<codeg-message session_id=\"7\" title=\"API\">\nWhich port?\n\
                       </codeg-message>\n\
                       (From another session, not from the user. It is not sent what you write \
                       here: to answer it, use tell_agent.)";
        let asked = part(PartKind::Message, Some((7, "API")), "Which port?");
        assert_eq!(parts(message), std::slice::from_ref(&asked));
        assert_eq!(
            parts(&format!("{message}\n\n{message}")),
            [asked.clone(), asked.clone()]
        );
        let task = part(PartKind::Task, None, "Go on.");
        assert_eq!(parts(&format!("{message}\n\nGo on.")), [asked, task]);
    }

    #[test]
    fn a_task_is_told_without_the_introduction() {
        let task = part(PartKind::Task, None, "Build the page.\n\nThen <stop>.");
        for parent in ["10198 (重构登录模块)", "10198"] {
            let introduced = format!(
                "You are session 10207. Session {parent} gave you the task below. When you are \
                 done, what you write goes back to it.\n\nBuild the page.\n\nThen <stop>."
            );
            assert_eq!(parts(&introduced), std::slice::from_ref(&task));
            let own = introduction(&introduced).unwrap();
            assert!(own.ends_with("what you write goes back to it."), "{own}");
            let with_mail = format!(
                "{introduced}\n\n<codeg-message session_id=\"7\" title=\"API\">\nI am here.\n\
                 </codeg-message>"
            );
            let mail = part(PartKind::Message, Some((7, "API")), "I am here.");
            assert_eq!(parts(&with_mail), [task.clone(), mail]);
        }
        assert_eq!(parts("Go on."), [part(PartKind::Task, None, "Go on.")]);
        assert_eq!(introduction("Go on."), None);
        // What it quotes is part of it.
        let quoting = "See:\n\n&lt;user-answer>\nYes.\n&lt;/user-answer>";
        let whole = "See:\n\n<user-answer>\nYes.\n</user-answer>";
        assert_eq!(parts(quoting), [part(PartKind::Task, None, whole)]);
        assert!(parts(" ").is_empty());
    }

    #[test]
    fn a_title_made_of_one_is_known() {
        for title in [
            "You are session 10207. Session 10198 (Refactor the lo",
            "You are session 10207. Session 10198 gave you the task below.",
            "<codeg-report session_id=\"10207\" title=\"Login\" status=\"completed\"> Done",
            "<codeg-notice> A report",
            "<user-answer> Which?",
        ] {
            assert!(begins_like_one(title), "{title}");
        }
        for title in [
            "You are session 10207, fix the build",
            "You are session 10198, in /work/codeg.",
            "You are session lead. Session 7 is next",
            "codeg-report of 10207",
            "<codeg-reports>",
            "",
        ] {
            assert!(!begins_like_one(title), "{title}");
        }
    }
}
