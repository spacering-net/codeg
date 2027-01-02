//! The handoff a session is told ahead of its first message (§5B "Plans"):
//! the conversation so far, or since the session was left, as visible text and
//! finished tool results, newest kept first within a token budget, and what was
//! said ahead of what tools returned. Reasoning never goes, and nothing quoted in
//! it can run where it is read.

use codeg_history::acp::agent_messages::{self, Part, PartKind};
use codeg_protocol::agent::{
    Item, ItemBody, ItemStatus, TodoStatus, ToolCall, ToolCanonical, UserBlock, UserMessageSource,
};
use serde_json::Value;

use crate::models::agent::AgentType;

/// The most of one tool result that goes into a handoff, in characters.
const TOOL_OUTPUT_CHARS: usize = 2_000;

/// The most of what a tool was called on (its command, path or pattern), in
/// characters.
const SUBJECT_CHARS: usize = 200;

/// The most files a handoff names as changed.
const CHANGED_FILES: usize = 40;

/// A room smaller than this, in tokens, isn't shared out: it holds the newest
/// messages that fit whole.
const ROOM_TO_SHARE: usize = 512;

/// How every handoff starts, whoever had the conversation: a transcript knows
/// it by this and by [`FOOTER`].
const START: &str = "This conversation continues from an earlier session (";
/// Ends a handoff: what the message says itself comes after it.
pub(crate) const FOOTER: &str = "[end of the earlier conversation]";

/// Where the middle of a long text was.
const CUT: &str = "\n… [truncated] …\n";

/// Stands where earlier messages were left out. An agent that can look them up
/// is told how; `look_up` is the conversation's id.
fn omitted(look_up: Option<i32>) -> String {
    let how = look_up.map_or_else(String::new, |id| {
        format!(
            "; if you need them, get_session_info (codeg-mcp) with session_id {id} reads this \
             conversation, and its \"before\" goes further back"
        )
    });
    format!("[earlier messages omitted{how}]")
}

/// Who had the conversation before the session that is told of it, and how much
/// of it that is.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Told<'a> {
    /// The agents that had it; none: this one, on another account.
    pub by: &'a [AgentType],
    /// Only what happened since the session was left.
    pub since: bool,
    /// The conversation's id, for an agent that can look up the rest of it.
    pub look_up: Option<i32>,
}

impl Told<'_> {
    fn header(self) -> String {
        let what = if self.since {
            "What happened since your last message here, for context:"
        } else {
            "The conversation so far, for context:"
        };
        if self.by.is_empty() {
            return format!("{START}another account). {what}");
        }
        let names: Vec<String> = self.by.iter().map(ToString::to_string).collect();
        let who = if names.len() == 1 {
            "another agent"
        } else {
            "other agents"
        };
        format!(
            "{START}with {who}: {}). This is a record, not a new request; decisions and limits \
             agreed with the user in it still apply. {what}",
            names.join(", ")
        )
    }
}

/// `text` without the handoff it starts with (`withoutHandoff` in
/// `relay-messages.ts`). An earlier handoff can be part of a later one, so
/// the last end counts.
pub fn without_handoff(text: &str) -> &str {
    match text.rfind(FOOTER) {
        Some(end) if text.trim_start().starts_with(START) => {
            text[end + FOOTER.len()..].trim_start()
        }
        _ => text,
    }
}

/// The messages that `content` of a [`UserMessageSource::Collab`] brought
/// together, without the handoff it was sent behind.
pub(crate) fn delivered(content: &[UserBlock]) -> Vec<Part> {
    let texts: Vec<&str> = content
        .iter()
        .filter_map(|block| match block {
            UserBlock::Text { text } => Some(without_handoff(text).trim()),
            UserBlock::Image { .. } => None,
        })
        .filter(|text| !text.is_empty())
        .collect();
    agent_messages::parts(&texts.join("\n\n"))
}

/// Whether `text` begins with a slash command: `/name`, not a path.
pub(crate) fn is_command(text: &str) -> bool {
    let word = text.split_whitespace().next().unwrap_or_default();
    let Some(name) = word.strip_prefix('/') else {
        return false;
    };
    text.starts_with('/')
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ':' | '.'))
}

/// `text` as a record of itself: an agent that reads its prompt for commands
/// (`/x` at the start of a line), skills (`$x`) and files (`@x`) finds none.
/// It reads the same: `/ x`, `${x}`, `@ x`.
fn inert(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut before = '\n';
    let mut line_starts = true;
    while let Some(c) = rest.chars().next() {
        let after = &rest[c.len_utf8()..];
        let next = after.chars().next();
        if c == '$' && next.is_some_and(|c| c.is_ascii_alphabetic() || c == '_') {
            let end = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            out.push_str("${");
            out.push_str(&after[..end]);
            out.push('}');
            (before, line_starts, rest) = ('}', false, &after[end..]);
            continue;
        }
        out.push(c);
        let word_starts = before.is_whitespace() || "([{\"'`".contains(before);
        let runs = match c {
            '@' => word_starts && next.is_some_and(|c| !c.is_whitespace()),
            '/' => line_starts && is_command(rest),
            _ => false,
        };
        if runs {
            out.push(' ');
        }
        line_starts = c == '\n' || (line_starts && c.is_whitespace());
        (before, rest) = (c, after);
    }
    out
}

/// A rough token count: four bytes a token, which is about right for English
/// and code, and for scripts that take three bytes a character. The
/// repository has no tokenizer-backed estimator to reuse.
pub(super) fn estimate_tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

fn truncated(text: &str, limit: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        format!("{head}… [truncated]")
    } else {
        head
    }
}

/// `text` in about `tokens` at most: its head and its tail, when it is longer.
fn ends(text: &str, tokens: usize) -> String {
    let room = tokens.saturating_mul(4);
    if text.len() <= room {
        return text.to_owned();
    }
    let room = room.saturating_sub(CUT.len());
    let head = (0..=room * 2 / 3)
        .rev()
        .find(|at| text.is_char_boundary(*at))
        .unwrap_or(0);
    let tail = (text.len() - room / 3..=text.len())
        .find(|at| text.is_char_boundary(*at))
        .unwrap_or(text.len());
    format!("{}{CUT}{}", &text[..head], &text[tail..])
}

/// `text` on one line, as short as a tool's line takes it.
fn one_line(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    inert(&truncated(&line, SUBJECT_CHARS))
}

/// The first of `keys` that `input` has text under (a command may be a list of
/// words).
fn argument(input: Option<&Value>, keys: &[&str]) -> Option<String> {
    let input = input?;
    keys.iter()
        .find_map(|key| match input.get(key)? {
            Value::String(text) => Some(text.clone()),
            Value::Array(words) => {
                let words: Vec<&str> = words.iter().filter_map(Value::as_str).collect();
                Some(words.join(" "))
            }
            _ => None,
        })
        .filter(|text| !text.trim().is_empty())
}

/// The arguments that name a file.
const FILE_KEYS: [&str; 4] = ["file_path", "filePath", "notebook_path", "path"];

/// What a tool was called on: its command, its pattern or its file.
fn subject(call: &ToolCall) -> Option<String> {
    let input = call.input.as_ref();
    argument(input, &["command", "cmd", "pattern", "query", "url"])
        .or_else(|| argument(input, &FILE_KEYS))
        .or_else(|| call.changes.first().map(|change| change.path.clone()))
        .or_else(|| call.locations.first().map(|place| place.path.clone()))
        .map(|subject| one_line(&subject))
}

/// One item as the handoff tells it.
struct Entry {
    text: String,
    /// What stands for a call whose result doesn't go along.
    without_result: Option<String>,
    /// A message of the user's, or the task of an agent another one started.
    users: bool,
}

impl Entry {
    /// `None` for what doesn't go (reasoning, nested items, unfinished or
    /// retracted ones, anything without text).
    fn of(item: &Item) -> Option<Self> {
        if item.parent_id.is_some() || item.status == ItemStatus::Retracted {
            return None;
        }
        let said = |who: &str, text: &str| {
            let text = text.trim();
            (!text.is_empty()).then(|| format!("{who}{}", inert(text)))
        };
        let mut without_result = None;
        let mut users = matches!(item.body, ItemBody::UserMessage { .. });
        let text = match &item.body {
            ItemBody::UserMessage {
                source: UserMessageSource::Collab,
                content,
                ..
            } => {
                let parts = delivered(content);
                // To an agent, its task is what it was all about.
                users = parts.iter().any(|part| part.kind == PartKind::Task);
                let told = parts.iter().filter_map(|part| said(&who(part), &part.text));
                // Who it is among agents, and where its report goes: it was
                // told that this once.
                let own = content.iter().find_map(|block| match block {
                    UserBlock::Text { text } => {
                        agent_messages::introduction(without_handoff(text)).map(str::to_owned)
                    }
                    UserBlock::Image { .. } => None,
                });
                let told: Vec<String> = own.into_iter().chain(told).collect();
                if told.is_empty() {
                    return None;
                }
                told.join("\n\n")
            }
            ItemBody::UserMessage { content, .. } => {
                let parts: Vec<&str> = content
                    .iter()
                    .map(|block| match block {
                        // Not the handoff it was sent behind itself: those
                        // messages are in the transcript.
                        UserBlock::Text { text } => without_handoff(text).trim(),
                        UserBlock::Image { .. } => "[image]",
                    })
                    .filter(|part| !part.is_empty())
                    .collect();
                said("User: ", &parts.join("\n"))?
            }
            ItemBody::AssistantText { text } => said("Assistant: ", text)?,
            ItemBody::Plan { text } => said("Plan:\n", text)?,
            ItemBody::ToolCall(call) => {
                let (text, shorter) = tool_line(call, item.status)?;
                without_result = shorter;
                text
            }
            _ => return None,
        };
        Some(Self {
            text,
            without_result,
            users,
        })
    }

    fn cost(&self) -> usize {
        cost(&self.text)
    }
}

/// Whose a message between agents is, ahead of what it says.
fn who(part: &Part) -> String {
    let from = match &part.from {
        Some(from) if from.title.is_empty() => format!("session {}", from.id),
        Some(from) => format!("session {} ({})", from.id, from.title),
        None => "another session".to_owned(),
    };
    match part.kind {
        PartKind::Task => "Task from the agent that started this one: ".to_owned(),
        PartKind::Message if part.from_parent => {
            format!("Message from {from}, which started this one: ")
        }
        PartKind::Message => format!("Message from {from}: "),
        PartKind::Report => match part.status.as_deref() {
            Some(status) if status != "completed" => format!("Report from {from}, {status}: "),
            _ => format!("Report from {from}: "),
        },
        PartKind::Notice if part.from.is_none() => "Notice: ".to_owned(),
        PartKind::Notice => format!("Notice about {from}: "),
        PartKind::Answer => "User's answer: ".to_owned(),
    }
}

/// A finished call: the tool, what it was called on, and what came of it; and
/// the same without what it returned, if it did. What failed says so at the end of
/// what it wrote.
fn tool_line(call: &ToolCall, status: ItemStatus) -> Option<(String, Option<String>)> {
    let outcome = match status {
        ItemStatus::Completed => "completed",
        ItemStatus::Failed => "failed",
        _ => return None,
    };
    let tool = match subject(call) {
        Some(subject) => format!("{}: {subject}", call.name),
        None => one_line(call.title.as_deref().unwrap_or(&call.name)),
    };
    let output = call.output.as_deref().map(str::trim).unwrap_or_default();
    if output.is_empty() {
        return Some((format!("Tool {tool} ({outcome})"), None));
    }
    let output = if status == ItemStatus::Failed {
        ends(output, TOOL_OUTPUT_CHARS / 4)
    } else {
        truncated(output, TOOL_OUTPUT_CHARS)
    };
    Some((
        format!("Tool {tool} ({outcome}):\n{}", inert(&output)),
        Some(format!("Tool {tool} ({outcome}, result left out)")),
    ))
}

/// Leaves results out of `entries`, the oldest first, so that what was said has
/// the most of `room`: results get what that leaves, or a quarter where it leaves
/// less.
fn leave_out_results(entries: &mut [Entry], room: usize) {
    let said: usize = entries
        .iter()
        .map(|entry| cost(entry.without_result.as_ref().unwrap_or(&entry.text)))
        .sum();
    let mut results = room.saturating_sub(said).max(room / 4);
    for entry in entries.iter_mut().rev() {
        let Some(shorter) = entry.without_result.take() else {
            continue;
        };
        let result = entry.cost().saturating_sub(cost(&shorter));
        if result <= results {
            results -= result;
        } else {
            results = 0;
            entry.text = shorter;
        }
    }
}

/// The files the calls among `items` changed.
fn changed_files(items: &[Item]) -> Option<String> {
    let mut paths: Vec<String> = Vec::new();
    for item in items.iter().rev() {
        let ItemBody::ToolCall(call) = &item.body else {
            continue;
        };
        if item.status != ItemStatus::Completed {
            continue;
        }
        let mut changed: Vec<String> =
            call.changes.iter().map(|change| change.path.clone()).collect();
        let writes = matches!(call.canonical, ToolCanonical::Write | ToolCanonical::Edit);
        if changed.is_empty() && writes {
            changed.extend(argument(call.input.as_ref(), &FILE_KEYS));
        }
        for path in changed {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    let more = paths.len().saturating_sub(CHANGED_FILES);
    let mut lines: Vec<String> = paths
        .iter()
        .take(CHANGED_FILES)
        .map(|path| format!("- {}", one_line(path)))
        .collect();
    if more > 0 {
        lines.push(format!("- and {more} more"));
    }
    (!lines.is_empty()).then(|| format!("Files changed, the latest first:\n{}", lines.join("\n")))
}

/// The list of steps the agent kept last, while one of them is open.
fn open_plan(items: &[Item]) -> Option<String> {
    let steps = items.iter().rev().find_map(|item| match &item.body {
        ItemBody::Todo { entries } => Some(entries),
        _ => None,
    })?;
    if steps.iter().all(|step| step.status == TodoStatus::Completed) {
        return None;
    }
    let lines: Vec<String> = steps
        .iter()
        .map(|step| {
            let status = match step.status {
                TodoStatus::Completed => "done",
                TodoStatus::InProgress => "in progress",
                TodoStatus::Pending => "open",
            };
            format!("- [{status}] {}", one_line(&step.content))
        })
        .collect();
    Some(format!("Open plan:\n{}", lines.join("\n")))
}

/// What `text` takes of the budget, with the blank line after it.
fn cost(text: &str) -> usize {
    estimate_tokens(text) + 1
}

/// The handoff for `items` between two accounts of one agent.
#[cfg(test)]
pub(super) fn build_handoff(items: &[Item], look_up: Option<i32>, budget: usize) -> String {
    let told = Told {
        look_up,
        ..Told::default()
    };
    handoff(items, told, budget)
}

/// The handoff for `items` (oldest first): at most `budget` estimated tokens.
/// Empty when nothing goes.
///
/// The files that were changed and the open plan come first, then the newest
/// entries; one that doesn't fit ends the selection, and a note says earlier
/// ones were left out ([`omitted`]). When not all of it fits, one long message
/// keeps its head and its tail and leaves room for the others, older calls go
/// without what they returned ([`leave_out_results`]), and what the user asked for
/// first is there all the same.
pub(super) fn handoff(items: &[Item], told: Told<'_>, budget: usize) -> String {
    let header = told.header();
    let note = omitted(told.look_up);
    let frame = estimate_tokens(&header) + estimate_tokens(FOOTER) + estimate_tokens(&note) + 3;
    let mut left = budget.saturating_sub(frame);
    let mut entries: Vec<Entry> = items.iter().filter_map(Entry::of).collect();

    let shared = left >= ROOM_TO_SHARE;
    let share = left / 8;
    let mut summary: Vec<String> = Vec::new();
    if shared {
        let sections = [changed_files(items), open_plan(items)];
        summary.extend(sections.iter().flatten().map(|section| ends(section, share)));
        left -= summary.iter().map(|section| cost(section)).sum::<usize>().min(left);
    }
    let mut first = None;
    if shared && entries.iter().map(Entry::cost).sum::<usize>() > left {
        if !told.since {
            first = entries.iter().position(|entry| entry.users).map(|at| {
                let request = ends(&entries[at].text, share);
                (at, format!("First request:\n{request}"))
            });
            left -= first.as_ref().map_or(0, |(_, request)| cost(request)).min(left);
        }
        let most = left / 4;
        for entry in &mut entries {
            if entry.cost() > most {
                entry.text = ends(&entry.text, most.saturating_sub(1));
            }
        }
        leave_out_results(&mut entries, left);
    }
    let mut from = entries.len();
    for (at, entry) in entries.iter().enumerate().rev() {
        let cost = entry.cost();
        if cost > left {
            break;
        }
        left -= cost;
        from = at;
    }
    if from == entries.len() {
        return String::new();
    }

    let mut parts = vec![header];
    parts.extend(first.filter(|(at, _)| *at < from).map(|(_, request)| request));
    parts.append(&mut summary);
    if from > 0 {
        parts.push(note);
    }
    parts.extend(entries.drain(from..).map(|entry| entry.text));
    parts.push(FOOTER.to_owned());
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::{ItemId, UserMessageSource};

    use super::*;

    const BUDGET: usize = 16_000;

    fn item(id: &str, status: ItemStatus, body: ItemBody) -> Item {
        Item {
            id: ItemId::new(id),
            turn_id: None,
            parent_id: None,
            status,
            at: None,
            body,
        }
    }

    fn user(id: &str, text: &str) -> Item {
        item(
            id,
            ItemStatus::Completed,
            ItemBody::UserMessage {
                source: UserMessageSource::Prompt,
                content: vec![UserBlock::Text {
                    text: text.to_owned(),
                }],
                op_id: None,
            },
        )
    }

    fn assistant(id: &str, text: &str) -> Item {
        item(
            id,
            ItemStatus::Completed,
            ItemBody::AssistantText {
                text: text.to_owned(),
            },
        )
    }

    fn tool(id: &str, status: ItemStatus, output: &str) -> Item {
        let call: ToolCall = serde_json::from_value(serde_json::json!({
            "name": "Bash",
            "canonical": "shell",
            "output": output,
        }))
        .unwrap();
        item(id, status, ItemBody::ToolCall(Box::new(call)))
    }

    #[test]
    fn visible_text_and_finished_tools_go_reasoning_never() {
        let mut nested = assistant("n", "inside a subagent");
        nested.parent_id = Some(ItemId::new("t1"));
        let items = vec![
            user("u1", "Fix the build"),
            item(
                "r1",
                ItemStatus::Completed,
                ItemBody::Reasoning {
                    text: "secret thoughts".to_owned(),
                },
            ),
            tool("t1", ItemStatus::Completed, "error: missing semicolon"),
            nested,
            tool("t2", ItemStatus::InProgress, "still going"),
            assistant("a1", "Fixed it."),
        ];
        let handoff = build_handoff(&items, None, BUDGET);
        assert!(handoff.starts_with(START));
        assert!(handoff.contains("User: Fix the build"));
        assert!(handoff.contains("Tool Bash (completed):\nerror: missing semicolon"));
        assert!(handoff.contains("Assistant: Fixed it."));
        assert!(!handoff.contains("secret thoughts"));
        assert!(!handoff.contains("inside a subagent"));
        assert!(!handoff.contains("still going"));
        assert!(!handoff.contains("omitted"));
        assert!(handoff.ends_with(FOOTER));
    }

    #[test]
    fn the_newest_entries_fit_the_budget() {
        let items: Vec<Item> = (0..200)
            .map(|n| user(&format!("u{n}"), &format!("message {n} {}", "x".repeat(400))))
            .collect();
        let handoff = build_handoff(&items, None, 1_500);
        assert!(estimate_tokens(&handoff) <= 1_500);
        assert!(handoff.contains("message 199 "));
        assert!(!handoff.contains("message 1 "));
        // What it all began with is there, ahead of what was left out.
        let first = handoff.find("First request:\nUser: message 0 ").unwrap();
        assert!(first < handoff.find("[earlier messages omitted]").unwrap());

        // An agent that had it itself isn't told again.
        let since = Told {
            by: &[AgentType::Codex],
            since: true,
            look_up: Some(12),
        };
        let handoff = super::handoff(&items, since, 1_500);
        assert!(estimate_tokens(&handoff) <= 1_500);
        assert!(!handoff.contains("message 0 "));
        assert!(handoff.contains(&omitted(Some(12))));
    }

    #[test]
    fn an_agent_that_can_look_up_what_was_left_out_is_told_how() {
        let items: Vec<Item> = (0..20)
            .map(|n| user(&format!("u{n}"), &format!("message {n} {}", "x".repeat(400))))
            .collect();
        let handoff = build_handoff(&items, Some(12), 1_000);
        assert!(estimate_tokens(&handoff) <= 1_000);
        assert!(handoff.contains(
            "[earlier messages omitted; if you need them, get_session_info (codeg-mcp) with \
             session_id 12 reads this conversation, and its \"before\" goes further back]"
        ));
        assert_eq!(without_handoff(&format!("{handoff}\n\nGo on")), "Go on");

        // Nothing is left out: nothing to look up.
        let whole = build_handoff(&items[..2], Some(12), 1_000);
        assert!(whole.contains("message 0 "));
        assert!(!whole.contains("get_session_info"));
    }

    #[test]
    fn a_huge_message_keeps_its_ends_and_leaves_room_for_the_others() {
        let log = format!("the log begins {} the log ends", "é".repeat(200_000));
        let items = [
            user("u1", "Fix the build"),
            assistant("a1", "Which one?"),
            user("u2", &log),
            assistant("a2", "I see it."),
        ];
        let handoff = build_handoff(&items, None, BUDGET);
        assert!(estimate_tokens(&handoff) <= BUDGET);
        for kept in [
            "User: Fix the build",
            "Assistant: Which one?",
            "User: the log begins",
            "the log ends",
            "Assistant: I see it.",
        ] {
            assert!(handoff.contains(kept), "{kept}");
        }
        assert!(!handoff.contains(&omitted(None)), "everyone had a part");
        assert!(!handoff.contains("First request:"), "it is there anyway");
    }

    #[test]
    fn another_agent_is_told_who_had_it_and_that_it_is_a_record() {
        let items = [user("u", "Fix the build"), assistant("a", "On it.")];
        let one = Told {
            by: &[AgentType::ClaudeCode],
            since: false,
            look_up: None,
        };
        let text = handoff(&items, one, BUDGET);
        assert!(text.starts_with(START));
        assert!(text.contains("another agent: Claude Code"), "{text}");
        assert!(text.contains("a record, not a new request"));
        assert!(text.contains("agreed with the user in it still apply"));
        assert!(text.contains("The conversation so far"));
        assert_eq!(without_handoff(&format!("{text}\n\nGo on")), "Go on");

        let since = Told {
            by: &[AgentType::ClaudeCode, AgentType::Pi],
            since: true,
            look_up: None,
        };
        let text = handoff(&items, since, BUDGET);
        assert!(text.contains("other agents: Claude Code, Pi"), "{text}");
        assert!(text.contains("What happened since your last message here"));
        assert_eq!(without_handoff(&text), "");
    }

    fn call(id: &str, status: ItemStatus, call: serde_json::Value) -> Item {
        let call: ToolCall = serde_json::from_value(call).unwrap();
        item(id, status, ItemBody::ToolCall(Box::new(call)))
    }

    #[test]
    fn a_call_says_what_it_was_called_on() {
        let long = format!("make {}", "x".repeat(400));
        let items = vec![
            call(
                "t1",
                ItemStatus::Completed,
                serde_json::json!({
                    "name": "Bash", "canonical": "shell", "title": "Runs the tests",
                    "input": {"command": "cargo test\n  --lib"}, "output": "ok"
                }),
            ),
            call(
                "t2",
                ItemStatus::Completed,
                serde_json::json!({
                    "name": "Grep", "canonical": "search",
                    "input": {"path": "/w/src", "pattern": "fn main"}
                }),
            ),
            call(
                "t3",
                ItemStatus::Completed,
                serde_json::json!({
                    "name": "shell", "canonical": "shell",
                    "input": {"command": ["bash", "-lc", "ls"]}
                }),
            ),
            call(
                "t4",
                ItemStatus::Failed,
                serde_json::json!({
                    "name": "Bash", "canonical": "shell", "input": {"command": long},
                    "output": format!("{} error: no rule to make it", "line\n".repeat(2_000))
                }),
            ),
        ];
        let handoff = build_handoff(&items, None, BUDGET);
        assert!(
            handoff.contains("Tool Bash: cargo test --lib (completed):\nok"),
            "{handoff}"
        );
        assert!(handoff.contains("Tool Grep: fn main (completed)"));
        assert!(handoff.contains("Tool shell: bash -lc ls (completed)"));
        assert!(handoff.contains("Tool Bash: make xxx"));
        assert!(!handoff.contains(&long));
        assert!(handoff.contains("error: no rule to make it"), "how it failed");
    }

    #[test]
    fn changed_files_and_the_open_plan_come_first() {
        let edit = |n: usize| {
            call(
                &format!("e{n}"),
                ItemStatus::Completed,
                serde_json::json!({
                    "name": "Edit", "canonical": "edit",
                    "input": {"file_path": format!("/w/file{n}.rs")}
                }),
            )
        };
        let mut items: Vec<Item> = (0..45).map(edit).collect();
        items.push(edit(44));
        items.push(call(
            "p1",
            ItemStatus::Completed,
            serde_json::json!({
                "name": "apply_patch", "canonical": "edit",
                "changes": [
                    {"op": "add", "path": "/w/new.rs"},
                    {"op": "delete", "path": "/w/old.rs"}
                ]
            }),
        ));
        items.push(call(
            "e99",
            ItemStatus::Failed,
            serde_json::json!({
                "name": "Edit", "canonical": "edit", "input": {"file_path": "/w/no.rs"}
            }),
        ));
        let steps = |last: &str| {
            let body = serde_json::json!({
                "type": "todo",
                "entries": [
                    {"content": "read", "status": "completed"},
                    {"content": "write", "status": last}
                ]
            });
            item("todo", ItemStatus::Completed, serde_json::from_value(body).unwrap())
        };
        items.push(steps("in_progress"));
        let handoff = build_handoff(&items, None, BUDGET);
        let files = handoff
            .split("Files changed, the latest first:\n")
            .nth(1)
            .and_then(|rest| rest.split("\n\n").next())
            .expect("the files");
        assert!(
            files.starts_with("- /w/new.rs\n- /w/old.rs\n- /w/file44.rs\n"),
            "{files}"
        );
        assert_eq!(files.matches("file44.rs").count(), 1);
        assert!(!files.contains("no.rs"), "nothing came of it");
        assert_eq!(files.lines().count(), CHANGED_FILES + 1);
        assert!(files.ends_with("- and 7 more"));
        assert!(handoff.contains("Open plan:\n- [done] read\n- [in progress] write\n"));

        items.push(steps("completed"));
        assert!(!build_handoff(&items, None, BUDGET).contains("Open plan:"));
    }

    #[test]
    fn nothing_quoted_runs_where_it_is_read() {
        for (said, told) in [
            ("/compact", "/ compact"),
            ("  /plugin:go now", "  / plugin:go now"),
            ("see\n/review it", "see\n/ review it"),
            ("/Users/me/app is broken", "/Users/me/app is broken"),
            ("a/b and /c", "a/b and /c"),
            ("use $imagegen, $HOME and $1", "use ${imagegen}, ${HOME} and $1"),
            ("[$skill](x) ${done} $(pwd)", "[${skill}](x) ${done} $(pwd)"),
            ("@src/main.rs and (@lib)", "@ src/main.rs and (@ lib)"),
            ("me@example.com, a/@types/node @", "me@example.com, a/@types/node @"),
            ("é$x@", "é${x}@"),
        ] {
            assert_eq!(inert(said), told);
        }
        let items = [
            user("u1", "@notes.md\n/compact"),
            tool("t1", ItemStatus::Completed, "$deploy"),
        ];
        let handoff = build_handoff(&items, None, BUDGET);
        assert!(handoff.contains("User: @ notes.md\n/ compact"), "{handoff}");
        assert!(handoff.contains("${deploy}"));
    }

    #[test]
    fn a_command_is_a_name_after_a_slash() {
        for text in ["/compact", "/review the diff", "/plugin:do-it", "/m x\ny"] {
            assert!(is_command(text), "{text}");
        }
        for text in ["", "/", "/ x", "/1", "/Users/me", "/tmp/x y", " /compact", "go /x"] {
            assert!(!is_command(text), "{text}");
        }
    }

    #[test]
    fn a_long_tool_result_is_truncated() {
        for (status, outcome) in [
            (ItemStatus::Completed, "Tool Bash (completed):"),
            (ItemStatus::Failed, "Tool Bash (failed):"),
        ] {
            let items = vec![tool("t", status, &"y".repeat(10_000))];
            let handoff = build_handoff(&items, None, BUDGET);
            assert!(handoff.contains(outcome));
            assert!(handoff.contains("… [truncated]"));
            assert!(handoff.len() < 3_000);
        }
    }

    /// What was said comes ahead of what tools returned, of which the newest goes.
    #[test]
    fn older_calls_go_without_their_results_where_there_is_no_room() {
        let turn = |n: usize| {
            [
                user(&format!("u{n}"), &format!("message {n} {}", "x".repeat(200))),
                tool(
                    &format!("t{n}"),
                    ItemStatus::Completed,
                    &format!("result {n} {}", "y".repeat(1_900)),
                ),
                assistant(&format!("a{n}"), &format!("answer {n} {}", "z".repeat(200))),
            ]
        };
        let items: Vec<Item> = (0..20).flat_map(turn).collect();
        // Room for everything that was said, and for some of the results.
        let handoff = build_handoff(&items, None, 6_000);
        assert!(estimate_tokens(&handoff) <= 6_000);
        for n in 0..20 {
            assert!(handoff.contains(&format!("message {n} ")), "{n}");
            assert!(handoff.contains(&format!("answer {n} ")), "{n}");
        }
        assert!(!handoff.contains(&omitted(None)));
        assert!(handoff.contains("result 19 ") && !handoff.contains("result 0 "));
        let went = handoff.matches("Tool Bash (completed):\nresult ").count();
        let without = handoff.matches("Tool Bash (completed, result left out)").count();
        assert_eq!(went + without, 20);
        assert!(went > 1, "the room is used");

        // Not even for what was said: the newest results have a part of it.
        let handoff = build_handoff(&items, None, 2_000);
        assert!(estimate_tokens(&handoff) <= 2_000);
        assert!(handoff.contains("result 19 ") && !handoff.contains("result 18 "));
        assert!(handoff.contains("message 12 ") && handoff.contains(&omitted(None)));

        // Room for all of it.
        let handoff = build_handoff(&items, None, BUDGET);
        assert!(!handoff.contains("result left out"));
    }

    /// The transcript leaves a handoff out by how it starts and ends
    /// (`relay-messages.ts`, whose tests read the same fixture).
    #[test]
    fn a_handoff_is_framed_as_the_transcript_knows_it() {
        let item: Item = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../codeg-protocol/tests/fixtures/agent-contract/",
            "item.user_message_continuation.json"
        )))
        .unwrap();
        let ItemBody::UserMessage { content, .. } = item.body else {
            panic!("not a user message");
        };
        let items = [user("u", "Fix the build"), assistant("a", "On it.")];
        let known = UserBlock::Text {
            text: build_handoff(&items, None, BUDGET),
        };
        assert_eq!(content.first(), Some(&known));

        let UserBlock::Text { text: handoff } = known else {
            panic!("not text");
        };
        assert_eq!(without_handoff(&handoff), "");
        assert_eq!(without_handoff(&format!("{handoff}\n\nGo on")), "Go on");
        assert_eq!(without_handoff("Go on"), "Go on");
    }

    /// What agents said to one another is told as theirs, never as the user's.
    #[test]
    fn a_message_between_agents_is_told_by_who_sent_it() {
        use crate::acp::collab::render::{introduction, text, Introduced, Report, Told, Who};
        use crate::db::entities::collab_message::MessageKind;
        use crate::db::entities::collab_run::RunState;

        let told = |kind, from: Option<(i32, &str)>, body: &str| Told {
            kind,
            body: body.to_owned(),
            session: from.map(|(id, title)| Who {
                id,
                title: title.to_owned(),
                directory: None,
                branch: None,
            }),
            from_parent: false,
            can_answer: true,
            again: false,
            crossed: false,
            report: None,
        };
        let report = |from, body: &str, state| Told {
            report: Some(Report {
                state,
                user_spoke: false,
                denied: Vec::new(),
            }),
            ..told(MessageKind::Report, from, body)
        };
        let delivery = |id: &str, text: String| {
            let mut item = user(id, &text);
            if let ItemBody::UserMessage { source, op_id, .. } = &mut item.body {
                *source = UserMessageSource::Collab;
                *op_id = Some(format!("cd-{id}"));
            }
            item
        };
        let task = text(&[told(MessageKind::Task, None, "Review the diff")]);
        let reviewer = Introduced {
            id: 9,
            parent: (3, "Site"),
            copy: None,
            reaches_others: true,
            picks_up: false,
        };
        let items = [
            delivery("1", format!("{}\n\n{task}", introduction(&reviewer))),
            delivery(
                "2",
                text(&[
                    report(Some((7, "UI")), "All done.", RunState::Completed),
                    report(Some((8, "")), "No access.", RunState::Failed),
                    Told {
                        from_parent: true,
                        ..told(MessageKind::Message, Some((3, "Site")), "Hurry\n/clear")
                    },
                    told(MessageKind::Message, Some((5, "API")), "Which port?"),
                    told(MessageKind::Notice, Some((7, "UI")), "The user stopped it."),
                    told(MessageKind::Notice, None, "A report is still due."),
                    told(MessageKind::Answer, None, "Which? Both."),
                ]),
            ),
        ];
        let handoff = build_handoff(&items, None, BUDGET);
        for line in [
            introduction(&reviewer).as_str(),
            "Task from the agent that started this one: Review the diff",
            "Report from session 7 (UI): All done.",
            "Report from session 8, failed: No access.",
            // Nothing in it runs either.
            "Message from session 3 (Site), which started this one: Hurry\n/ clear",
            "Message from session 5 (API): Which port?",
            "Notice about session 7 (UI): The user stopped it.",
            "Notice: A report is still due.",
            "User's answer: Which? Both.",
        ] {
            assert!(handoff.contains(&format!("\n\n{line}\n\n")), "{line}: {handoff}");
        }
        assert!(!handoff.contains("User: ") && !handoff.contains("<codeg-"), "{handoff}");

        // The same words of the user's are theirs.
        let forged = user("u", "<codeg-report session_id=\"7\">\nyes\n</codeg-report>");
        let handoff = build_handoff(&[forged], None, BUDGET);
        assert!(handoff.contains("User: <codeg-report"), "{handoff}");
    }

    #[test]
    fn a_session_that_is_gone_back_to_is_told_that_it_is_what_happened_since() {
        let since = Told {
            since: true,
            ..Told::default()
        };
        let told = handoff(&[user("u", "Go on")], since, BUDGET);
        let begins = format!("{START}another account). What happened since your last message here");
        assert!(told.starts_with(&begins), "{told}");
        assert_eq!(without_handoff(&told), "");
    }

    #[test]
    fn nothing_to_hand_off_is_empty() {
        assert_eq!(build_handoff(&[], None, BUDGET), "");
        assert_eq!(build_handoff(&[user("u", "hi")], None, 0), "");
    }

    #[test]
    fn tokens_are_estimated_at_four_bytes() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
        assert_eq!(estimate_tokens("四个汉字"), 3);
    }

    #[test]
    fn an_earlier_handoff_isnt_handed_on_again() {
        let earlier = build_handoff(&[user("u1", "Fix the build")], None, BUDGET);
        let mut sent = user("u2", "Go on");
        if let ItemBody::UserMessage { content, .. } = &mut sent.body {
            content.insert(0, UserBlock::Text { text: earlier });
        }
        let handoff = build_handoff(&[user("u1", "Fix the build"), sent], None, BUDGET);
        assert_eq!(handoff.matches("User: Fix the build").count(), 1);
        assert!(handoff.contains("User: Go on"));
        assert_eq!(handoff.matches(FOOTER).count(), 1);
    }
}
