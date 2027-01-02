//! ZCode's conversations, from the database its app and its CLI share.
//!
//! [`db`] reads it, [`stored`] makes the [`rows`] of a conversation of its messages,
//! and the items and the turns are made of those. A sub-agent has a session of its
//! own, which is shown at the call that launched it.
//!
//! What Codeg says to ZCode over the bridge is in the same database as what the
//! user says to it in its app: [`bridged_sessions`] tells the one from the other.

pub mod db;
pub mod errors;
pub mod recorded;
pub mod rows;
pub mod stored;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use codeg_protocol::agent::{AgentEvent, Item, ItemBody, ItemId, ItemStatus, TurnId};
use serde_json::Value;

use self::db::{Db, Session};
use self::rows::{closing_status, events_of, items_in, with_goal_cards, Row, Shows, TurnEnds};
use self::stored::{active, at, replies, Conversation, Message, Part, Reply};
use super::{
    add_usage_to_turn_current_at, backfill_turn_durations, compute_session_stats,
    folder_name_from_path, infer_context_window_max_tokens, latest_turn_prompt_usage_tokens,
    merge_context_window_stats, resolve_patch_line_numbers, structurize_read_tool_output,
    title_from_user_text, truncate_str, AgentEnv, AgentParser, ParseError,
};
use crate::models::{
    AgentExecutionStats, AgentTimelineEntry, AgentToolCall, AgentType, ContentBlock,
    ConversationDetail, ConversationSummary, MessageTurn, TurnRole,
};

/// As much of what a sub-agent said or did as its card shows.
const CARD_TEXT_CHARS: usize = 4_000;

pub struct ZCodeParser {
    /// Where the database is, if anywhere.
    database: Option<PathBuf>,
    /// Where the texts are that a message only has the address of.
    artifacts: Option<PathBuf>,
}

/// The database of the ZCode whose environment is `var`. It is always in the
/// user's home: `ZCODE_STORAGE_DIR`, `ZCODE_DATA_BASE_DIR` and `ZCODE_HOME` move
/// other files of ZCode's.
pub fn database(var: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    Some(database_in(&folder(var)?))
}

/// Where that ZCode has the texts that are too long for its database.
pub fn artifacts(var: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let moved = var("ZCODE_STORAGE_DIR").map(|dir| PathBuf::from(dir.trim()));
    let moved = moved.filter(|dir| !dir.as_os_str().is_empty());
    Some(artifacts_in(&moved.or_else(|| folder(var))?))
}

fn database_in(folder: &Path) -> PathBuf {
    folder.join("cli/db/db.sqlite")
}

fn artifacts_in(folder: &Path) -> PathBuf {
    folder.join("cli/artifacts")
}

/// ZCode's folder in the user's home.
fn folder(var: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let home = var(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let home = home.filter(|home| !home.is_empty()).map(PathBuf::from);
    Some(home.or_else(dirs::home_dir)?.join(".zcode"))
}

/// ZCode's ids of the sessions that its bridge (`zcode-acp`) has other ones for, by
/// those: the list the bridge keeps in `home`, where the app has its accounts.
pub fn bridged_sessions(home: &Path) -> HashMap<String, String> {
    let list = std::fs::read(home.join("v2/acp-lazy-sessions.json")).ok();
    let list = list.and_then(|list| serde_json::from_slice(&list).ok());
    let Some(Value::Object(list)) = list else {
        return HashMap::new();
    };
    let known = list.into_iter().filter_map(|(id, entry)| {
        let known = entry["zcodeSid"].as_str().filter(|known| !known.is_empty())?;
        Some((id, known.to_owned()))
    });
    known.collect()
}

/// What the turn `turn` of `session` failed with, for a client that missed it: as
/// history shows it, by the names ZCode's protocol has for it. All is in `database`
/// but the provider's own words.
pub fn error_of_turn(
    database: &Path,
    session: &str,
    turn: &str,
) -> rusqlite::Result<Option<Value>> {
    let messages = Db::open(database)?.outline(session)?;
    Ok(stored::error_of_turn(&messages, turn))
}

/// Whether the message `message` of `session` is no part of it any more, after a
/// rewind: ZCode keeps it all the same.
pub fn is_rewound(database: &Path, session: &str, message: &str) -> rusqlite::Result<bool> {
    let db = Db::open(database)?;
    let session = db.session(session)?.filter(|session| !session.revert.is_null());
    let Some(session) = session else {
        return Ok(false);
    };
    let messages = db.outline(&session.id)?;
    let is_it = |other: &Message| other.id == message;
    Ok(messages.iter().any(is_it) && !active(messages, &session.revert).iter().any(is_it))
}

fn unreadable(error: rusqlite::Error) -> ParseError {
    ParseError::InvalidData(format!("ZCode's database: {error}"))
}

impl ZCodeParser {
    pub fn for_env(env: &AgentEnv) -> Self {
        let var = |name: &str| env.var(name);
        Self {
            database: database(var),
            artifacts: artifacts(var),
        }
    }

    #[cfg(any(test, feature = "test-utils"))]
    pub fn with_base_dir(folder: PathBuf) -> Self {
        Self {
            database: Some(database_in(&folder)),
            artifacts: Some(artifacts_in(&folder)),
        }
    }

    /// The database, if ZCode has made one.
    fn db(&self) -> Result<Option<Db>, ParseError> {
        match self.database.as_ref().filter(|path| path.is_file()) {
            Some(path) => Db::open(path).map(Some).map_err(unreadable),
            None => Ok(None),
        }
    }

    fn session(&self, id: &str) -> Result<(Db, Session), ParseError> {
        let not_found = || ParseError::ConversationNotFound(id.to_owned());
        let db = self.db()?.ok_or_else(not_found)?;
        let session = db.session(id).map_err(unreadable)?;
        Ok((db, session.ok_or_else(not_found)?))
    }

    /// The conversation in `session` and all replies it paid for or was given, also
    /// those that were taken back.
    fn read(&self, db: &Db, session: &Session) -> rusqlite::Result<(Conversation, Vec<Reply>)> {
        let messages = db.messages(&session.id)?;
        let replies = replies(&messages).collect();
        let checks = db.checks(&session.id)?;
        let file = |address: &str| self.kept_file(address);
        let mut read = stored::read(&active(messages, &session.revert), &checks, &file);
        let goal = db.goal_status(&session.id)?;
        let over = goal.as_deref().map_or(Some("complete"), closing_status);
        read.rows = with_goal_cards(read.rows, over);
        Ok((read, replies))
    }

    /// The text ZCode keeps under `zcode-artifact://<session>/<id>`.
    fn kept_file(&self, address: &str) -> Option<String> {
        let (session, id) = address.strip_prefix("zcode-artifact://")?.split_once('/')?;
        let is_plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
        let folder: String = session
            .chars()
            .map(|c| if is_plain(c) { c } else { '_' })
            .take(120)
            .collect();
        let folder = self.artifacts.as_ref()?.join(folder);
        // The name has more than the id.
        let is_it = |file: &std::fs::DirEntry| file.file_name().to_string_lossy().contains(id);
        let file = std::fs::read_dir(folder).ok()?.flatten().find(is_it)?;
        std::fs::read_to_string(file.path()).ok()
    }

    /// `events` with what the sub-agents launched in them did, however deep, each
    /// behind the item that links to it. `seen` are the sessions that are shown
    /// already.
    fn with_sub_agents(
        &self,
        db: &Db,
        segment: &str,
        events: Vec<AgentEvent>,
        seen: &mut HashSet<String>,
    ) -> rusqlite::Result<Vec<AgentEvent>> {
        let mut all = Vec::with_capacity(events.len());
        for event in events {
            let launch = match &event {
                AgentEvent::ItemUpsert { item } => Launch::of(item),
                _ => None,
            };
            all.push(event);
            let Some(launch) = launch.filter(|launch| seen.insert(launch.session.clone())) else {
                continue;
            };
            let Some(session) = db.session(&launch.session)? else {
                continue;
            };
            let (read, _) = self.read(db, &session)?;
            let events = sub_agent_events(segment, &session.id, read.rows, &launch);
            all.extend(self.with_sub_agents(db, segment, events, seen)?);
        }
        Ok(all)
    }

    /// What the sub-agents launched in `rows` did, by their sessions, but for those
    /// that `stats` has: a fork's are those of the conversation it is of.
    fn add_sub_agents(
        &self,
        db: &Db,
        rows: &[Row],
        stats: &mut HashMap<String, AgentExecutionStats>,
    ) -> rusqlite::Result<()> {
        for row in rows {
            let Shows::Call(call) = &row.shows else {
                continue;
            };
            let session = call.agent.as_ref().and_then(|child| child.session.as_deref());
            let Some(session) = session.filter(|session| !stats.contains_key(*session)) else {
                continue;
            };
            if let Some(session) = db.session(session)? {
                let (read, _) = self.read(db, &session)?;
                stats.insert(session.id, stats_of(&read.rows));
            }
        }
        Ok(())
    }

    fn detail(&self, db: &Db, session: &Session) -> rusqlite::Result<ConversationDetail> {
        let summary = summary_of(db, session)?;
        let (read, replies) = self.read(db, session)?;
        let (mut turns, shown) = turns_of(&read.rows, &replies);
        // What a fork was given fills its context too, but was paid for elsewhere.
        let context_tokens = latest_turn_prompt_usage_tokens(&turns);
        for (turn, reply) in turns.iter_mut().zip(&shown) {
            if reply.is_some_and(|reply| reply.copied) {
                turn.usage = None;
            }
        }
        let shown: HashSet<&str> = shown
            .into_iter()
            .flatten()
            .map(|reply| reply.message_id.as_str())
            .collect();
        let mut others: Vec<Reply> = Vec::new();
        let mut sub_agents = HashMap::new();
        for child in db.descendants(&session.id)? {
            let (read, replies) = self.read(db, &child)?;
            others.extend(replies);
            sub_agents.insert(child.id, stats_of(&read.rows));
        }
        let is_untold =
            |reply: &&Reply| !reply.copied && !shown.contains(reply.message_id.as_str());
        for reply in replies.iter().chain(&others).filter(is_untold) {
            if let Some(usage) = &reply.usage {
                add_usage_to_turn_current_at(&mut turns, Some(reply.at), usage);
            }
        }

        self.add_sub_agents(db, &read.rows, &mut sub_agents)?;
        for block in turns.iter_mut().flat_map(|turn| &mut turn.blocks) {
            let ContentBlock::ToolResult {
                agent_stats: Some(stats),
                ..
            } = block
            else {
                continue;
            };
            let session = stats.child_session_id.as_deref();
            if let Some(known) = session.and_then(|session| sub_agents.get(session)) {
                *stats = AgentExecutionStats {
                    status: stats.status.take(),
                    child_session_id: stats.child_session_id.take(),
                    ..known.clone()
                };
            }
        }
        structurize_read_tool_output(&mut turns);
        resolve_patch_line_numbers(&mut turns, summary.folder_path.as_deref());
        backfill_turn_durations(&mut turns, &[]);
        let session_stats = merge_context_window_stats(
            compute_session_stats(&turns),
            context_tokens,
            infer_context_window_max_tokens(summary.model.as_deref()),
        );
        Ok(ConversationDetail {
            summary,
            turns,
            session_stats,
            transcript_watermark: None,
        })
    }
}

/// A sub-agent, as the item that links to it says.
struct Launch {
    session: String,
    /// The call that launched it, and its turn.
    call: Option<ItemId>,
    turn: Option<TurnId>,
}

impl Launch {
    fn of(item: &Item) -> Option<Self> {
        let ItemBody::Subagent {
            child_session_id, ..
        } = &item.body
        else {
            return None;
        };
        Some(Self {
            session: child_session_id.clone()?,
            call: item.parent_id.clone(),
            turn: item.turn_id.clone(),
        })
    }
}

/// What the sub-agent `launch` did in `session`, whose rows are `rows`. What it
/// was told is in the call.
fn sub_agent_events(
    segment: &str,
    session: &str,
    mut rows: Vec<Row>,
    launch: &Launch,
) -> Vec<AgentEvent> {
    rows.retain(|row| !matches!(row.shows, Shows::User(_)));
    items_in(events_of(segment, session, &rows, &TurnEnds::default()))
        .map(|item| AgentEvent::ItemUpsert {
            item: Item {
                turn_id: launch.turn.clone(),
                parent_id: item.parent_id.or_else(|| launch.call.clone()),
                ..item
            },
        })
        .collect()
}

/// What a sub-agent did, whose rows are `rows`, for the card of its launch.
fn stats_of(rows: &[Row]) -> AgentExecutionStats {
    let mut stats = AgentExecutionStats::default();
    for row in rows {
        let (entry_type, text) = match &row.shows {
            Shows::Text { text, .. } => ("text", Some(text)),
            Shows::Reasoning { text, .. } => ("thinking", Some(text)),
            Shows::Call(_) => ("tool_call", None),
            _ => continue,
        };
        stats.timeline.push(AgentTimelineEntry {
            entry_type: entry_type.to_owned(),
            text: text.map(|text| truncate_str(text, CARD_TEXT_CHARS)),
            child_index: text.is_none().then_some(stats.tool_calls.len()),
        });
        if let Shows::Call(call) = &row.shows {
            let shorten = |text: &str| truncate_str(text, CARD_TEXT_CHARS);
            stats.tool_calls.push(AgentToolCall {
                tool_name: call.name.clone(),
                input_preview: call.input.as_ref().map(|input| shorten(&input.to_string())),
                output_preview: call.output.as_deref().map(shorten),
                is_error: call.status == ItemStatus::Failed,
            });
        }
    }
    stats.total_tool_use_count = u32::try_from(stats.tool_calls.len())
        .ok()
        .filter(|calls| *calls > 0);
    stats
}

/// The turns that show `rows`, one for each message, and the one of `replies` each
/// is.
fn turns_of<'a>(rows: &[Row], replies: &'a [Reply]) -> (Vec<MessageTurn>, Vec<Option<&'a Reply>>) {
    let mut replies: HashMap<&str, &Reply> = replies
        .iter()
        .map(|reply| (reply.message_id.as_str(), reply))
        .collect();
    let mut turns: Vec<MessageTurn> = Vec::new();
    let mut shown = Vec::new();
    // The message of the last turn, which its next rows belong to as well.
    let mut goes_on: Option<&str> = None;
    for row in rows {
        let role = match &row.shows {
            Shows::Begins(_) | Shows::Check(_) => continue,
            Shows::User(_) => TurnRole::User,
            Shows::Error(_) => TurnRole::System,
            _ => TurnRole::Assistant,
        };
        let message = row.message();
        let is_reply = matches!(role, TurnRole::Assistant);
        if let Some(turn) = turns.last_mut() {
            if is_reply && goes_on == Some(row.message_id.as_str()) {
                turn.blocks.extend(message.content);
                continue;
            }
        }
        goes_on = is_reply.then_some(row.message_id.as_str());
        let reply = goes_on.and_then(|id| replies.remove(id));
        let completed_at = reply
            .and_then(|reply| reply.completed_at)
            .filter(|completed| *completed > row.at);
        let duration = completed_at.map(|completed| (completed - row.at).num_milliseconds());
        turns.push(MessageTurn {
            send_id: None,
            extension_appended: Vec::new(),
            id: format!("turn-{}", turns.len()),
            role,
            blocks: message.content,
            timestamp: row.at,
            usage: reply.and_then(|reply| reply.usage.clone()),
            duration_ms: duration.and_then(|ms| u64::try_from(ms).ok()),
            model: reply.and_then(|reply| reply.model.clone()),
            completed_at: completed_at.or(Some(row.at)),
            agent_message_id: None,
        });
        shown.push(reply);
    }
    (turns, shown)
}

fn summary_of(db: &Db, session: &Session) -> rusqlite::Result<ConversationSummary> {
    let messages = active(db.outline(&session.id)?, &session.revert);
    let shown = messages.iter().filter(|message| message.is_shown());
    let shown: Vec<&Message> = shown.collect();
    let title = match session.title.trim() {
        "" | "New session" | "Untitled session" => {
            let words = first_words(db, &shown)?;
            let words = words.map(|words| title_from_user_text(words.trim()));
            words.filter(|words| !words.is_empty())
        }
        title => Some(title.to_owned()),
    };
    let directory = (!session.directory.is_empty()).then(|| session.directory.clone());
    Ok(ConversationSummary {
        id: session.id.clone(),
        agent_type: AgentType::ZCode,
        folder_name: directory.as_deref().map(folder_name_from_path),
        folder_path: directory,
        title,
        started_at: at(session.created_ms),
        ended_at: Some(at(session.updated_ms)),
        message_count: u32::try_from(shown.len()).unwrap_or(u32::MAX),
        model: replies(&messages).filter_map(|reply| reply.model).last(),
        git_branch: None,
        // A fork is a conversation like any other.
        parent_id: if session.is_child() {
            session.parent.clone()
        } else {
            None
        },
        parent_tool_use_id: None,
        delegation_call_id: None,
    })
}

/// What the user said first in `messages`, which have no parts.
fn first_words(db: &Db, messages: &[&Message]) -> rusqlite::Result<Option<String>> {
    let of_the_user = messages.iter().filter(|it| it.data["role"] == "user");
    for message in of_the_user {
        let parts = db.parts(&message.id)?;
        if let Some(words) = parts.iter().find_map(Part::text) {
            return Ok(Some(words.to_owned()));
        }
    }
    Ok(None)
}

impl AgentParser for ZCodeParser {
    fn list_conversations(&self) -> Result<Vec<ConversationSummary>, ParseError> {
        let Some(db) = self.db()? else {
            return Ok(Vec::new());
        };
        let sessions = db.sessions().map_err(unreadable)?;
        let mut summaries = Vec::with_capacity(sessions.len());
        for session in &sessions {
            let summary = summary_of(&db, session).map_err(unreadable)?;
            if summary.message_count > 0 {
                summaries.push(summary);
            }
        }
        Ok(summaries)
    }

    fn get_conversation(&self, conversation_id: &str) -> Result<ConversationDetail, ParseError> {
        let (db, session) = self.session(conversation_id)?;
        self.detail(&db, &session).map_err(unreadable)
    }

    fn own_record_contains(&self, conversation_id: &str, needle: &str) -> Option<bool> {
        let (db, session) = self.session(conversation_id).ok()?;
        db.contains(&session.id, needle).ok()
    }

    fn read_events(
        &self,
        conversation_id: &str,
        segment: &str,
    ) -> Result<Vec<AgentEvent>, ParseError> {
        let (db, session) = self.session(conversation_id)?;
        let (read, _) = self.read(&db, &session).map_err(unreadable)?;
        let events = events_of(segment, &session.id, &read.rows, &read.ends);
        let mut seen = HashSet::from([session.id]);
        self.with_sub_agents(&db, segment, events, &mut seen)
            .map_err(unreadable)
    }
}

#[cfg(test)]
mod tests;
