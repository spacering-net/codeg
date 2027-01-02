//! Reading what an agent saved of a session.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use codeg_history::parsers::{build_agent_parser, AgentParser};
use codeg_history::segments::{within_session, SegmentStore};
use codeg_protocol::agent::{AgentEvent, Item, ItemBody, ItemId, UserBlock};

use super::handoff::without_handoff;
use super::plan::returns_to_sessions;
use crate::models::agent::AgentType;

/// A file's bytes, a `.zst` file's decoded.
pub(super) fn open_decoded(path: &Path) -> io::Result<Box<dyn BufRead>> {
    let file = File::open(path)?;
    Ok(if path.extension().is_some_and(|ext| ext == "zst") {
        Box::new(BufReader::new(zstd::stream::read::Decoder::new(file)?))
    } else {
        Box::new(BufReader::with_capacity(64 * 1024, file))
    })
}

/// The first `limit` lines of a file, stopping at the first that isn't UTF-8; a
/// `.zst` file decoded. Reading a torn last line is fine: it fails to parse
/// later.
pub(super) fn read_lines(path: &Path, limit: usize) -> io::Result<Vec<String>> {
    let lines = open_decoded(path)?.lines().map_while(Result::ok);
    Ok(lines.take(limit).collect())
}

/// Every regular file under `dir`, however deep, in order (links aren't
/// followed); nothing when it doesn't exist.
pub(super) fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                found.push(entry.path());
            }
        }
    }
    found.sort();
    found
}

/// The items of `events` after the one with the id `after`, in whatever segment
/// that was read; `None`: it isn't there.
fn items_after<'a>(
    events: &'a [AgentEvent],
    after: Option<&str>,
) -> Option<impl Iterator<Item = &'a Item>> {
    let mut items = events.iter().filter_map(|event| match event {
        AgentEvent::ItemUpsert { item } => Some(item),
        _ => None,
    });
    if let Some(after) = after.map(ItemId::new) {
        items.find(|item| within_session(&item.id) == within_session(&after))?;
    }
    Some(items)
}

/// All that a message of the user's says.
fn text_of(item: &Item) -> Option<String> {
    let ItemBody::UserMessage { content, .. } = &item.body else {
        return None;
    };
    if item.parent_id.is_some() {
        return None;
    }
    let texts: Vec<&str> = content
        .iter()
        .filter_map(|block| match block {
            UserBlock::Text { text } if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
        .collect();
    Some(texts.join("\n"))
}

/// Whether a conversation that left the session `session_id` in `store` after the
/// item `end` can go on in it from there: the session has that item still, and was
/// told nothing since. One wound back in a terminal ends before it; and a handoff
/// after it came with a move that didn't get through, so the agent knows already
/// what it would be told again.
pub(super) fn is_as_left(
    kind: AgentType,
    store: &SegmentStore,
    session_id: &str,
    end: &str,
) -> bool {
    let parser: Box<dyn AgentParser> = build_agent_parser(kind, &store.to_agent_env());
    let Ok(events) = parser.read_events(session_id, "s0") else {
        return false;
    };
    items_after(&events, Some(end)).is_some_and(|mut since| {
        !since.any(|item| text_of(item).is_some_and(|text| has_handoff(&text)))
    })
}

fn has_handoff(text: &str) -> bool {
    without_handoff(text).len() < text.len()
}

/// A message another agent was sent behind a handoff, as its own saved session
/// would have it.
pub(super) struct SentMessage {
    /// All it says.
    pub text: String,
    /// The item of the session it came after, by its id in whatever segment;
    /// `None`: the session was new.
    pub after: Option<String>,
    /// When it went out. The agent's records go by the same clock.
    pub sent_at: DateTime<Utc>,
}

impl SentMessage {
    /// Whether the session `session_id` in `store`, the part of it read as
    /// `segment`, proves that the message arrived: it has a message with exactly
    /// this text, written down after it went out, behind a handoff: the same words
    /// may have been said there in a terminal, before or since. Whatever leaves a
    /// doubt proves nothing.
    ///
    /// Only for the kinds whose sessions say when each message was written.
    pub fn is_in(
        &self,
        kind: AgentType,
        store: &SegmentStore,
        session_id: &str,
        segment: &str,
    ) -> bool {
        if !returns_to_sessions(kind) || self.text.trim().is_empty() {
            return false;
        }
        let read_at = Utc::now();
        let parser: Box<dyn AgentParser> = build_agent_parser(kind, &store.to_agent_env());
        let Ok(events) = parser.read_events(session_id, segment) else {
            return false;
        };
        items_after(&events, self.after.as_deref())
            .is_some_and(|mut items| items.any(|item| self.is(item, read_at)))
    }

    /// `read_at`: when the reading began. A record without a time of its own is
    /// given the one it is read at.
    fn is(&self, item: &Item, read_at: DateTime<Utc>) -> bool {
        let since = item.at.is_some_and(|at| self.sent_at <= at && at < read_at);
        let Some(all) = text_of(item).filter(|_| since) else {
            return false;
        };
        // What stands around a text is the agent's: how it puts the handoff and
        // the message together, and what it trims.
        has_handoff(&all) && without_handoff(&all).trim() == self.text.trim()
    }
}
