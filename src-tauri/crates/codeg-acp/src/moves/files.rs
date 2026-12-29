//! Reading what an agent saved of a session.

use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::Path;

use chrono::{DateTime, Utc};
use codeg_history::parsers::{build_agent_parser, AgentParser};
use codeg_history::segments::SegmentStore;
use codeg_protocol::agent::{AgentEvent, Item, ItemBody, UserBlock};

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
        let mut items = events.iter().filter_map(|event| match event {
            AgentEvent::ItemUpsert { item } => Some(item),
            _ => None,
        });
        if let Some(after) = &self.after {
            // The segment an item is read in is ahead of the first `:`.
            let of_session = |id: &str| id.split_once(':').map(|(_, item)| item.to_owned());
            let after = of_session(after);
            if !items.any(|item| of_session(item.id.as_str()) == after) {
                return false;
            }
        }
        items.any(|item| self.is(item, read_at))
    }

    /// `read_at`: when the reading began. A record without a time of its own is
    /// given the one it is read at.
    fn is(&self, item: &Item, read_at: DateTime<Utc>) -> bool {
        let ItemBody::UserMessage { content, .. } = &item.body else {
            return false;
        };
        let since = item.at.is_some_and(|at| self.sent_at <= at && at < read_at);
        if !since || item.parent_id.is_some() {
            return false;
        }
        let texts: Vec<&str> = content
            .iter()
            .filter_map(|block| match block {
                UserBlock::Text { text } if !text.trim().is_empty() => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let all = texts.join("\n");
        let own = without_handoff(&all);
        // What stands around a text is the agent's: how it puts the handoff and
        // the message together, and what it trims.
        own.len() < all.len() && own.trim() == self.text.trim()
    }
}
