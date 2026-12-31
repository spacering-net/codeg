//! History transcripts (task A24; DESIGN §5B "Segments", §2.3, §16.8,
//! `_API.md` "Live transcript → History"): a conversation with no live
//! connection, read as normalized items in the shapes a live one loads
//! (`TranscriptSnapshot`, `TranscriptPage`, `TranscriptItems`). The frontend
//! calls them through `src/lib/api/history-transcript.ts`; the web handlers
//! are `web::handlers::history_transcript`.
//!
//! # A conversation's transcript
//!
//! A conversation that moved between instances is read as its segments
//! (`codeg_history::segments`), each through its own kind's parser
//! (`AgentParser::read_events`), into one fresh [`Transcript`]. Of a session it
//! left and came back to every item is shown once, in the segment it belongs
//! to, and the session is parsed once ([`SegmentReader`]):
//!
//! 1. Segment by segment, in order: the `segment_boundary` of the move that
//!    opened it (`MoveMethod::opens_segment`), then its events. A message the one
//!    before ended on without an answer, and that the new one starts with
//!    again, shows there only ([`moves::said_again`]). An inner boundary
//!    (a native resume inside the segment) goes right after the
//!    `turn.completed` of the turn holding the move's `anchor_item`. When the
//!    segment doesn't hold the anchor (nobody had the conversation open, an
//!    item the parser keys differently, a fork's session, a message that was
//!    edited since), it goes before the first message written after the move
//!    began; without one, after the segment's last event.
//! 2. A turn id an earlier segment already used (kinds whose turn ids are
//!    ordinals, `t0`, `t1`…) becomes `<label>:<turn id>`, so the reducer keeps
//!    the two turns apart. The first segment to use an id keeps it.
//! 3. Two post-passes, best effort as in the conversation detail
//!    (`commands::conversation_ops`; a failed read costs the chips, never the
//!    load): a Codeg delegation's tool call matched to one of the
//!    conversation's child rows gets a `delegation` item nested under it
//!    (`<call id>:delegation`, the converter's id) carrying the child
//!    conversation, unless the transcript already has one; a tool call with a
//!    kept approval record gets `approval`. A tool call is matched to a
//!    native call id (`parent_tool_use_id`, the record's `tool_call_id`) by
//!    the one the history converter recorded on it
//!    (`history_events::native_call_id`), never by its item id: a scheme
//!    keys a call however its store does (Cline by its message).
//! 4. A closing `session.patch` names the conversation's current session and
//!    instance.
//!
//! A message that says it is one between agents (`UserMessageSource::Collab`,
//! by the frame in it) is shown as that when the database knows of its
//! delivery, else as the user's ([`doubt_deliveries`]).
//!
//! # Where each segment is read
//!
//! A segment with a recorded store (`SegmentStore`, written by the move
//! engine) is read with that store's env, whatever became of its instance.
//! One with none (the last segment of a conversation, or rows from before
//! stores were recorded) is read where its instance's launch would put its
//! home ([`resolve_history_store`], the same conversion a move records). Where
//! that fails (an instance deleted with no tombstone, a home the launch can't
//! name), the default instance is read with its kind's settings env, and an
//! added one can't be read: the default account's folder holds another
//! account's sessions.
//!
//! The conversation detail (`commands::conversation_ops`: the usage report,
//! the assistant's search, exports, extensions) reads the same segments,
//! through [`StoredSegments`].
//!
//! For the current segment this keeps what the conversation detail does
//! around the parse: the OpenClaw/Cline/Gemini fallback to the session that
//! ran in the folder when the segment began (`SessionFallback`), and persisting
//! an id the store holds the session under (a Claude `/clear` rollover, an
//! alias; `adopt_resolved_external_id`), unless the conversation went on
//! elsewhere by then.
//!
//! # Errors
//!
//! A segment whose store is missing or whose session isn't found contributes
//! nothing, and the others still load (logged with the store's location
//! variables). A notice stands where one the conversation has left would be
//! (`gap`); the conversation detail says so too (`incomplete`). Any other parse
//! error fails the call when it is the current segment's (its fallback
//! session's included), and skips the segment otherwise. A page asked with a
//! cursor the transcript has outgrown fails with [`STALE_CURSOR_I18N_KEY`] (the
//! key the live transcript's pages use): the client reloads the snapshot.
//!
//! No cache: every call parses in full and cuts the window at the end. Local
//! parsing is fast; what hurts is transferring (`commands::turn_window`).
//!
//! # A live connection
//!
//! A hosted connection's transcript starts with the same history:
//! [`ConversationHistory`] reads it for the host (`driver::shell`), the
//! current segment being the session the connection is on, in the store of
//! the launch it runs under. A move opens its session before it commits, with
//! the conversation's next message: for the connection it opened it counts
//! already. It writes nothing: which session the row names is the connection's
//! own events' and this view's to say.
//!
//! # The search
//!
//! [`saved_transcript`] is what `conversation_search` reads: the same items
//! under the same ids, but only from the session the row names. A session the
//! fallback takes for it is a guess, which would put another conversation's
//! words under this one; once this view has written an id down, it is the
//! row's. A segment that can't be read, the current one too, is left out and
//! told of. Children and approvals are left out: they say nothing.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use codeg_history::history_events::native_call_id;
use codeg_history::reply_stats::{counted_replies, reply_stats, shown_replies, ReplyStats};
use codeg_history::segments::{
    opening_seq, segment_label, segments_of, Boundary, Segment, SegmentAt, SegmentReader,
    SegmentStore, Stretch,
};
use codeg_protocol::agent::{
    AgentEvent, AgentInstanceId, AnswerOrigin, IntentAction, IntentScope, Item, ItemBody, ItemId,
    ItemStatus, NoticeCode, NoticeSeverity, OlderCursor, OptionIntent, RequestId, ResolvedLaunch,
    SessionPatch, ToolApproval, TranscriptItems, TranscriptPage, TranscriptSnapshot, TurnId,
    UserMessageSource, TRANSCRIPT_TAIL_TURNS,
};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};

use crate::acp::delegation_shape::is_delegation_invocation;
use crate::acp::manager::ConnectionManager;
use crate::acp::session_state::{StaleCursor, Transcript};
use crate::acp::types::ToolApprovalInfo;
use crate::app_error::AppCommandError;
use crate::commands::acp::resolve_history_store;
use crate::commands::conversation_ops::{
    adopt_resolved_external_id, parse_delegate_task_id, parse_error_to_app_error,
    parse_resume_task_id, ConversationSegments, HistorySegment, HistorySegments, SessionFallback,
};
use crate::db::entities::conversation_instance_move::{self, MoveStatus};
use crate::db::error::DbError;
use crate::db::service::{
    agent_setting_service, collab_service, conversation_service, tool_approval_service,
};
use crate::db::AppDatabase;
use crate::driver::shell::{HistoryAt, HistorySource, LiveSession};
use crate::models::agent::AgentType;
use crate::models::{DbConversationSummary, MessageTurn};
use crate::moves;
use crate::parsers::{build_agent_parser, carried_on_in, AgentEnv, ParseError};

/// The most turns one older page carries, whatever a client asks for.
pub const MAX_PAGE_TURNS: u32 = 500;

/// The i18n key of a page asked with a stale cursor; the live transcript's
/// pages (`commands::transcript`) fail with the same one.
pub const STALE_CURSOR_I18N_KEY: &str = "transcript.staleCursor";

/// A conversation's history as a client first loads it: the most recent
/// turns of all its segments (module docs).
#[codeg_macros::boxed_async]
pub async fn conversation_history_transcript_core(
    db: &AppDatabase,
    data_dir: &Path,
    conversation_id: i32,
) -> Result<TranscriptSnapshot, AppCommandError> {
    from_conversation(db, data_dir, conversation_id, |transcript| {
        transcript.snapshot()
    })
    .await
}

/// The turns of a conversation's history before `cursor`: `limit` of them (at
/// most [`MAX_PAGE_TURNS`]), or as many as a first load has.
#[codeg_macros::boxed_async]
pub async fn conversation_history_transcript_page_core(
    db: &AppDatabase,
    data_dir: &Path,
    conversation_id: i32,
    cursor: OlderCursor,
    limit: Option<u32>,
) -> Result<TranscriptPage, AppCommandError> {
    from_conversation(db, data_dir, conversation_id, move |transcript| match limit {
        Some(limit) => transcript.older_page(&cursor, page_limit(limit)),
        None => transcript.previous_page(&cursor),
    })
    .await?
    .map_err(stale_cursor_error)
}

/// Every turn of a conversation's history before `cursor`, cut down to what
/// the message navigator lists ([`Transcript::outline`]).
#[codeg_macros::boxed_async]
pub async fn conversation_history_transcript_outline_core(
    db: &AppDatabase,
    data_dir: &Path,
    conversation_id: i32,
    cursor: OlderCursor,
) -> Result<TranscriptPage, AppCommandError> {
    from_conversation(db, data_dir, conversation_id, move |transcript| {
        transcript.outline(&cursor)
    })
    .await?
    .map_err(stale_cursor_error)
}

/// The items `item_ids` name of a conversation's history, whole: the calls a
/// snapshot or a page trimmed ([`Transcript::whole_items`]).
#[codeg_macros::boxed_async]
pub async fn conversation_history_transcript_items_core(
    db: &AppDatabase,
    data_dir: &Path,
    conversation_id: i32,
    item_ids: Vec<ItemId>,
) -> Result<TranscriptItems, AppCommandError> {
    from_conversation(db, data_dir, conversation_id, move |transcript| {
        transcript.whole_items(&item_ids)
    })
    .await
}

/// The history of one native session with no conversation row (the
/// read-only sub-agent viewer): one segment, `s0`, read where `instance`
/// (the kind's default instance when absent) keeps its history. Its viewer
/// can't ask for an older page: it gets every turn of the window, whatever they
/// hold.
#[codeg_macros::boxed_async]
pub async fn conversation_history_session_transcript_core(
    db: &AppDatabase,
    data_dir: &Path,
    agent_type: AgentType,
    session_id: String,
    instance: Option<AgentInstanceId>,
) -> Result<TranscriptSnapshot, AppCommandError> {
    from_session(db, data_dir, agent_type, session_id, instance, |transcript| {
        transcript.snapshot_with_tail(TRANSCRIPT_TAIL_TURNS)
    })
    .await
}

/// [`conversation_history_transcript_items_core`] of such a session.
#[codeg_macros::boxed_async]
pub async fn conversation_history_session_transcript_items_core(
    db: &AppDatabase,
    data_dir: &Path,
    agent_type: AgentType,
    session_id: String,
    instance: Option<AgentInstanceId>,
    item_ids: Vec<ItemId>,
) -> Result<TranscriptItems, AppCommandError> {
    from_session(db, data_dir, agent_type, session_id, instance, move |transcript| {
        transcript.whole_items(&item_ids)
    })
    .await
}

/// What each finished reply of a conversation cost and which models gave it,
/// oldest first. The parsers count them; they are named by items of the
/// transcript the client shows, that of `connection_id` or, with none, the
/// conversation's history (`codeg_history::reply_stats`).
#[codeg_macros::boxed_async]
pub async fn conversation_reply_stats_core(
    manager: &ConnectionManager,
    db: &AppDatabase,
    data_dir: &Path,
    conversation_id: i32,
    connection_id: Option<String>,
) -> Result<Vec<ReplyStats>, AppCommandError> {
    let turns = conversation_turns(db, data_dir, conversation_id).await?;
    let shown = match connection_id {
        Some(connection_id) => super::transcript::shell(manager, &connection_id)
            .await?
            .read_transcript(|transcript| {
                let running = transcript.current_turn().map(|turn| &turn.turn_id);
                shown_replies(transcript.items(), running)
            }),
        None => {
            let transcript = conversation_transcript(db, data_dir, conversation_id).await?;
            shown_replies(transcript.items(), None)
        }
    };
    Ok(reply_stats(&shown, counted_replies(&turns)))
}

fn page_limit(limit: u32) -> usize {
    limit.clamp(1, MAX_PAGE_TURNS) as usize
}

fn stale_cursor_error(stale: StaleCursor) -> AppCommandError {
    AppCommandError::invalid_input(stale.to_string())
        .with_i18n(STALE_CURSOR_I18N_KEY, BTreeMap::new())
}

/// `work` on the blocking pool (the parsers read files and block on their
/// own stores).
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, AppCommandError> {
    tokio::task::spawn_blocking(work).await.map_err(|error| {
        AppCommandError::task_execution_failed("Failed to read the conversation history")
            .with_detail(error.to_string())
    })
}

/// A fresh reducer over `events`, in order. Each event goes once it is applied:
/// a long conversation's are hundreds of megabytes, which the reducer copies.
fn replay(events: Vec<AgentEvent>) -> Transcript {
    let now = Utc::now();
    let mut transcript = Transcript::new();
    for (seq, event) in (1u64..).zip(events) {
        transcript.apply_event(seq, &event, now);
    }
    transcript
}

/// The whole history of `conversation_id` in one reducer (module docs).
pub(crate) async fn conversation_transcript(
    db: &AppDatabase,
    data_dir: &Path,
    conversation_id: i32,
) -> Result<Transcript, AppCommandError> {
    from_conversation(db, data_dir, conversation_id, |transcript| transcript).await
}

/// What `take` makes of the whole history of a native session
/// ([`conversation_history_session_transcript_core`]).
async fn from_session<T: Send + 'static>(
    db: &AppDatabase,
    data_dir: &Path,
    agent_type: AgentType,
    session_id: String,
    instance: Option<AgentInstanceId>,
    take: impl FnOnce(Transcript) -> T + Send + 'static,
) -> Result<T, AppCommandError> {
    let instance = instance.unwrap_or_else(|| AgentInstanceId::default_for(agent_type));
    if instance.kind() != agent_type {
        return Err(AppCommandError::invalid_input(format!(
            "{instance} is not an instance of {}",
            agent_type.as_wire()
        )));
    }
    let Some(env) = instance_env(db, data_dir, &instance).await else {
        return Err(parse_error_to_app_error(ParseError::ConversationNotFound(
            session_id,
        )));
    };
    let mut events =
        blocking(move || read_session(agent_type, &env, &session_id, instance)).await??;
    doubt_deliveries(&db.conn, None, events.iter_mut().collect()).await;
    blocking(move || take(replay(events))).await
}

/// What `take` makes of the whole history of `conversation_id`. Putting a long
/// one together, cutting from it and letting go of it take long enough to hold
/// up an async worker.
async fn from_conversation<T: Send + 'static>(
    db: &AppDatabase,
    data_dir: &Path,
    conversation_id: i32,
    take: impl FnOnce(Transcript) -> T + Send + 'static,
) -> Result<T, AppCommandError> {
    let conn = &db.conn;
    let (mut summary, moves) = conversation_service::get_with_moves(conn, conversation_id)
        .await
        .map_err(AppCommandError::from)?;
    let current = CurrentSegment::of_row(&summary);
    let instance = current.instance.clone();
    let read = conversation_events(db, data_dir, &summary, &moves, current).await?;
    if let Some(resolved) = read.resolved_external_id {
        adopt_resolved_external_id(conn, &mut summary, read.current, resolved).await;
    }
    let mut events = read.events;
    events.push(session_patch(summary.external_id.clone(), instance));
    blocking(move || take(replay(events))).await
}

/// The history of a conversation as the search reads it.
pub(crate) struct Saved {
    pub transcript: Transcript,
    /// The items a later segment has again.
    pub taken_back: Vec<ItemId>,
    /// A segment is there, and couldn't be read.
    pub in_part: bool,
}

/// The history of `conversation_id` as the search reads it (module docs, "The
/// search"): empty when nothing of it can be found.
pub(crate) async fn saved_transcript(
    db: &AppDatabase,
    data_dir: &Path,
    conversation_id: i32,
) -> Result<Saved, AppCommandError> {
    let (summary, moves) = conversation_service::get_with_moves(&db.conn, conversation_id)
        .await
        .map_err(AppCommandError::from)?;
    let reads = segment_reads(db, data_dir, &moves, CurrentSegment::of_row(&summary)).await;
    let mut read = blocking(move || read_segments(reads, None)).await??;
    let events = read.segments.iter_mut().flat_map(|(_, events)| events).collect();
    doubt_deliveries(&db.conn, Some(conversation_id), events).await;
    let in_part = read.unreadable;
    blocking(move || {
        let events = stitch(read.segments);
        let taken_back = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ItemClose {
                    item_id,
                    status: ItemStatus::Retracted,
                } => Some(item_id.clone()),
                _ => None,
            })
            .collect();
        Saved {
            transcript: replay(events),
            taken_back,
            in_part,
        }
    })
    .await
}

/// The history a hosted connection's transcript starts with (module docs,
/// "A live connection").
pub struct ConversationHistory {
    db: AppDatabase,
    data_dir: PathBuf,
    conversation_id: Option<i32>,
}

impl ConversationHistory {
    /// The history of `conversation_id`, or of the conversation the
    /// connection's first prompt links while none is known (`None`: a new
    /// chat, which may be forked or reloaded later).
    pub fn new(
        conn: DatabaseConnection,
        data_dir: impl Into<PathBuf>,
        conversation_id: Option<i32>,
    ) -> Self {
        Self {
            db: AppDatabase { conn },
            data_dir: data_dir.into(),
            conversation_id,
        }
    }
}

#[async_trait]
impl HistorySource for ConversationHistory {
    async fn read(&self, at: HistoryAt) -> Result<Transcript, AppCommandError> {
        let Some(conversation_id) = at.conversation_id.or(self.conversation_id) else {
            return Ok(Transcript::new());
        };
        let conn = &self.db.conn;
        let (summary, mut moves) = conversation_service::get_with_moves(conn, conversation_id)
            .await
            .map_err(AppCommandError::from)?;
        let current = match at.session.map(CurrentSegment::live) {
            Some(live) => {
                count_opening_move(&mut moves, &live);
                live
            }
            None => CurrentSegment::of_row(&summary),
        };
        let read = conversation_events(&self.db, &self.data_dir, &summary, &moves, current).await?;
        blocking(move || replay(read.events)).await
    }

    async fn current_stretch(
        &self,
        conversation_id: Option<i32>,
        segment: &str,
    ) -> Result<Stretch, AppCommandError> {
        use conversation_instance_move::{Column, Entity};

        let Some(conversation_id) = conversation_id.or(self.conversation_id) else {
            return Ok(Stretch::default());
        };
        let opening = Entity::find()
            .filter(Column::ConversationId.eq(conversation_id))
            .filter(Column::Seq.eq(opening_seq(segment)))
            .one(&self.db.conn)
            .await
            .map_err(|error| AppCommandError::from(DbError::from(error)))?;
        Ok(Stretch::since(
            opening.as_ref().and_then(|row| row.to_start.as_deref()),
        ))
    }
}

/// Every item of a conversation's saved history, oldest first, whatever became
/// of the account it is on; none when it can't be read.
pub(crate) async fn conversation_items(
    db: &AppDatabase,
    data_dir: &Path,
    conversation_id: i32,
) -> Vec<Item> {
    let history = ConversationHistory::new(db.conn.clone(), data_dir, Some(conversation_id));
    let saved = HistoryAt {
        conversation_id: None,
        session: None,
    };
    match history.read(saved).await {
        Ok(transcript) => transcript.items().cloned().collect(),
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::commands::history_transcript",
                conversation_id,
                %error,
                "the conversation's saved history can't be read"
            );
            Vec::new()
        }
    }
}

/// The session a conversation's last segment is on.
struct CurrentSegment {
    instance: AgentInstanceId,
    external_id: Option<String>,
    /// Where it is read; `None`: where the segment or its instance says.
    env: Option<AgentEnv>,
}

impl CurrentSegment {
    /// As the conversation's row has it: on its instance, or its kind's
    /// default one.
    fn of_row(summary: &DbConversationSummary) -> Self {
        Self {
            instance: summary
                .agent_instance
                .clone()
                .unwrap_or_else(|| AgentInstanceId::default_for(summary.agent_type)),
            external_id: summary.external_id.clone(),
            env: None,
        }
    }

    /// The one a live connection is on, whatever the row says yet.
    fn live(session: LiveSession) -> Self {
        Self {
            env: launch_env(&session.launch),
            instance: session.launch.instance,
            external_id: Some(session.session_id),
        }
    }
}

/// The last of `moves`, when it waits for the conversation's next message to
/// commit and opened the session `live` is on, counts as one that did.
fn count_opening_move(moves: &mut [conversation_instance_move::Model], live: &CurrentSegment) {
    let Some(row) = moves.last_mut().filter(|row| row.status == MoveStatus::Pending) else {
        return;
    };
    let opened = row.to_instance == live.instance.to_string()
        && match &row.to_external_id {
            Some(_) => row.to_external_id == live.external_id,
            None => row.to_instance != row.from_instance,
        };
    if opened {
        row.status = MoveStatus::Committed;
    }
}

/// A conversation's history, read.
struct ConversationEvents {
    /// Every segment's, stitched, with the post-passes (module docs, 1 to 3).
    events: Vec<AgentEvent>,
    /// The move that opened the current segment; 0: the original one.
    current: i32,
    /// As [`SegmentsRead::resolved_external_id`].
    resolved_external_id: Option<String>,
}

/// Read every segment of `summary`'s conversation, which made `moves`, the
/// last one being `current`.
async fn conversation_events(
    db: &AppDatabase,
    data_dir: &Path,
    summary: &DbConversationSummary,
    moves: &[conversation_instance_move::Model],
    current: CurrentSegment,
) -> Result<ConversationEvents, AppCommandError> {
    let conn = &db.conn;
    let conversation_id = summary.id;
    let reads = segment_reads(db, data_dir, moves, current).await;
    let fallback = SessionFallback::for_summary(conn, summary).await;
    let read = blocking(move || read_segments(reads, Some(&fallback))).await??;
    let current = read
        .segments
        .last()
        .map_or(0, |(segment, _)| opening_seq(&segment.label));

    let mut events = stitch(read.segments);
    doubt_deliveries(conn, Some(conversation_id), events.iter_mut().collect()).await;
    let children = conversation_service::list_children(conn, conversation_id)
        .await
        .unwrap_or_default();
    attach_delegations(&mut events, &children);
    let approvals = tool_approval_service::list_by_conversation(conn, conversation_id)
        .await
        .unwrap_or_default();
    attach_approvals(&mut events, &approvals);
    Ok(ConversationEvents {
        events,
        current,
        resolved_external_id: read.resolved_external_id,
    })
}

/// Of the messages between agents in `events`, make those the user's that name
/// a delivery which never was: whoever wrote one only copied the frame. When
/// that can't be asked, all of them stay what they say.
async fn doubt_deliveries(
    conn: &DatabaseConnection,
    conversation_id: Option<i32>,
    events: Vec<&mut AgentEvent>,
) {
    let mut told: Vec<(String, &mut ItemBody)> = Vec::new();
    for event in events {
        let AgentEvent::ItemUpsert { item } = event else {
            continue;
        };
        let named = match &item.body {
            ItemBody::UserMessage {
                source: UserMessageSource::Collab,
                op_id: Some(delivery_id),
                ..
            } => delivery_id.clone(),
            _ => continue,
        };
        told.push((named, &mut item.body));
    }
    let ids: Vec<String> = told.iter().map(|(id, _)| id.clone()).collect();
    let known = match collab_service::known_deliveries(conn, &ids).await {
        Ok(known) => known,
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::commands::history_transcript",
                conversation_id,
                %error,
                "whether its messages came from agents was not looked up"
            );
            return;
        }
    };
    for (id, body) in told {
        let ItemBody::UserMessage { source, op_id, .. } = body else {
            continue;
        };
        if !known.contains(&id) {
            *source = UserMessageSource::Prompt;
            *op_id = None;
        }
    }
}

/// The parsed turns of `conversation_id`, segment after segment, which hold
/// the token counts and models its items don't.
async fn conversation_turns(
    db: &AppDatabase,
    data_dir: &Path,
    conversation_id: i32,
) -> Result<Vec<MessageTurn>, AppCommandError> {
    let (summary, moves) = conversation_service::get_with_moves(&db.conn, conversation_id)
        .await
        .map_err(AppCommandError::from)?;
    let reads = segment_reads(db, data_dir, &moves, CurrentSegment::of_row(&summary)).await;
    let fallback = SessionFallback::for_summary(&db.conn, &summary).await;
    blocking(move || {
        let mut reader = SegmentReader::default();
        reads
            .iter()
            .flat_map(|read| segment_turns(&mut reader, read, &fallback))
            .collect()
    })
    .await
}

/// One segment's parsed turns; none when it can't be read. Blocking.
fn segment_turns(
    reader: &mut SegmentReader,
    read: &SegmentRead,
    fallback: &SessionFallback,
) -> Vec<MessageTurn> {
    let Some(at) = read.at() else {
        return Vec::new();
    };
    let parsed = match reader.turns(at) {
        Err(error) if read.current && is_missing(&error) => {
            match fallback.find(&*at.parser(), at.kind, read.segment.opened_at) {
                Some(found) => reader.turns(SegmentAt {
                    external_id: &found,
                    ..at
                }),
                None => Err(error),
            }
        }
        parsed => parsed,
    };
    match parsed {
        Ok(turns) => turns,
        Err(error) => {
            skipped(&read.segment, &error);
            Vec::new()
        }
    }
}

/// The segments of a conversation that made `moves`, the last one being
/// `current`, each with where it is read.
async fn segment_reads(
    db: &AppDatabase,
    data_dir: &Path,
    moves: &[conversation_instance_move::Model],
    current: CurrentSegment,
) -> Vec<SegmentRead> {
    let CurrentSegment {
        instance,
        external_id,
        env: mut current_env,
    } = current;
    let segments = segments_of(instance, external_id, moves);
    let last = segments.len().saturating_sub(1);
    let mut reads = Vec::with_capacity(segments.len());
    for (index, segment) in segments.into_iter().enumerate() {
        let own_env = if index == last { current_env.take() } else { None };
        let env = match (own_env, &segment.store) {
            (Some(env), _) => Some(env),
            (None, Some(store)) => Some(store.to_agent_env()),
            (None, None) => instance_env(db, data_dir, &segment.instance).await,
        };
        reads.push(SegmentRead {
            segment,
            env,
            current: index == last,
        });
    }
    reads
}

/// Where the conversation detail finds a conversation's segments
/// (`conversation_ops::install_history_source`): the ones this view reads.
pub struct StoredSegments {
    data_dir: PathBuf,
}

impl StoredSegments {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
        }
    }
}

#[async_trait]
impl HistorySegments for StoredSegments {
    async fn of(
        &self,
        conn: &DatabaseConnection,
        conversation_id: i32,
    ) -> Result<ConversationSegments, AppCommandError> {
        let (summary, moves) = conversation_service::get_with_moves(conn, conversation_id)
            .await
            .map_err(AppCommandError::from)?;
        let mut current = CurrentSegment::of_row(&summary);
        let moved = moves.iter().any(|row| row.status == MoveStatus::Committed);
        if !moved && current.instance.is_default() {
            // Never on another account: read with the agent's saved env alone,
            // as the detail always was. A usage report reads thousands of
            // these, and resolving a launch reads its credential files.
            let env = agent_setting_service::load_agent_env(conn, summary.agent_type).await;
            current.env = Some(env);
        }
        let db = AppDatabase { conn: conn.clone() };
        let segments = segment_reads(&db, &self.data_dir, &moves, current)
            .await
            .into_iter()
            .map(|read| HistorySegment {
                label: read.segment.label,
                kind: read.segment.kind,
                external_id: read.segment.external_id,
                env: read.env,
                stretch: read.segment.stretch,
                opened_at: read.segment.opened_at,
                is_current: read.current,
            })
            .collect();
        Ok(ConversationSegments { summary, segments })
    }
}

/// The history env of `instance` as it stands now: the store its launch
/// resolution effectively uses (what a move records). When it can't be
/// resolved or names no home the parser can read, the default instance's is
/// its kind's settings env, and an added one has none (module docs).
async fn instance_env(
    db: &AppDatabase,
    data_dir: &Path,
    instance: &AgentInstanceId,
) -> Option<AgentEnv> {
    let why = match resolve_history_store(db, instance, data_dir).await {
        Ok(Some(store)) => return Some(store.to_agent_env()),
        Ok(None) => "its launch names no home its history can be read from".to_owned(),
        Err(error) => format!("it can't be resolved: {error}"),
    };
    tracing::warn!(
        target: "codeg_lib::commands::history_transcript",
        %instance,
        reason = %why,
        "where the instance keeps its history can't be told from its launch"
    );
    if !instance.is_default() {
        return None;
    }
    Some(agent_setting_service::load_agent_env(&db.conn, instance.kind()).await)
}

/// The history env of the store `launch` runs on (what a move records);
/// `None` when it names no home the parser can read.
fn launch_env(launch: &ResolvedLaunch) -> Option<AgentEnv> {
    SegmentStore::from_home(
        launch.instance.kind(),
        &launch.home,
        &launch.env_set,
        &launch.env_remove,
    )
    .map(|store| store.to_agent_env())
}

/// One segment to read and the env its parser reads it with (`None`: where it
/// is can't be told, [`instance_env`]).
struct SegmentRead {
    segment: Segment,
    env: Option<AgentEnv>,
    /// The conversation's current (last) segment.
    current: bool,
}

impl SegmentRead {
    /// Where it is read; `None` when it can't be, or holds no session.
    fn at(&self) -> Option<SegmentAt<'_>> {
        self.segment.at(self.env.as_ref()?, self.current)
    }
}

/// What reading the segments gave.
struct SegmentsRead {
    segments: Vec<(Segment, Vec<AgentEvent>)>,
    /// The id the current segment's session was found under, when it isn't
    /// the row's.
    resolved_external_id: Option<String>,
    /// A segment was left out that is there.
    unreadable: bool,
}

/// Every segment's events (module docs, "Errors"). Without a `fallback`, only
/// what the segments name is read, and no other id is looked for. Blocking.
fn read_segments(
    reads: Vec<SegmentRead>,
    fallback: Option<&SessionFallback>,
) -> Result<SegmentsRead, AppCommandError> {
    let mut reader = SegmentReader::default();
    let mut out = SegmentsRead {
        segments: Vec::with_capacity(reads.len()),
        resolved_external_id: None,
        unreadable: false,
    };
    for read in reads {
        let events = match (read.at(), fallback) {
            (Some(at), Some(fallback)) => {
                let (events, resolved) = segment_events(&mut reader, &read, at, fallback)?;
                out.resolved_external_id = resolved;
                events
            }
            (Some(at), None) => reader.events(at).unwrap_or_else(|error| {
                // The search reads every conversation, and an agent's CLI
                // deletes old sessions.
                if !is_missing(&error) {
                    skipped(&read.segment, &error);
                    out.unreadable = true;
                }
                Vec::new()
            }),
            (None, Some(_)) => gap(&read),
            (None, None) => Vec::new(),
        };
        out.segments.push((read.segment, events));
    }
    Ok(out)
}

/// The events of `read`'s segment, which is read `at`, and the id the current
/// one's session was found under when that isn't its own.
fn segment_events(
    reader: &mut SegmentReader,
    read: &SegmentRead,
    at: SegmentAt<'_>,
    fallback: &SessionFallback,
) -> Result<(Vec<AgentEvent>, Option<String>), AppCommandError> {
    let error = match reader.events(at) {
        Ok(events) => {
            let carried_on = read
                .current
                .then(|| carried_on_in(at.kind, at.env, at.external_id))
                .flatten();
            return Ok((events, carried_on));
        }
        Err(error) => error,
    };
    if read.current {
        if !is_missing(&error) {
            return Err(parse_error_to_app_error(error));
        }
        let found = fallback.find(&*at.parser(), at.kind, read.segment.opened_at);
        let events = read_fallback(found.as_deref(), |external_id| {
            reader.events(SegmentAt { external_id, ..at })
        });
        if let Some(events) = events.map_err(parse_error_to_app_error)? {
            return Ok((events, found));
        }
    }
    skipped(&read.segment, &error);
    Ok((gap(read), None))
}

/// What is shown of a segment that can't be read: that it is missing. Nothing for
/// one that never had a session, nor for the one the conversation is in, whose
/// session may not have been written yet.
fn gap(read: &SegmentRead) -> Vec<AgentEvent> {
    if read.current || read.segment.external_id.is_none() {
        return Vec::new();
    }
    let item = Item {
        id: ItemId::new(format!("{}:gap", read.segment.label)),
        turn_id: None,
        parent_id: None,
        status: ItemStatus::Completed,
        at: None,
        body: ItemBody::Notice {
            severity: NoticeSeverity::Warning,
            text: "Part of this conversation can no longer be read from the agent's files."
                .to_owned(),
            detail: None,
            code: Some(NoticeCode::HistoryUnreadable),
            params: BTreeMap::new(),
        },
    };
    vec![AgentEvent::ItemUpsert { item }]
}

/// The current segment's session, `read` under the id the fallback found
/// (`SessionFallback`): `None` when there is none, or it is missing too; any
/// other error is the call's.
fn read_fallback(
    found: Option<&str>,
    read: impl FnOnce(&str) -> Result<Vec<AgentEvent>, ParseError>,
) -> Result<Option<Vec<AgentEvent>>, ParseError> {
    match found.map(read).transpose() {
        Err(error) if is_missing(&error) => Ok(None),
        events => events,
    }
}

/// The store isn't there, or holds no such session.
fn is_missing(error: &ParseError) -> bool {
    match error {
        ParseError::ConversationNotFound(_) => true,
        ParseError::Io(error) => error.kind() == std::io::ErrorKind::NotFound,
        _ => false,
    }
}

/// Logs a segment left out, with its store's location variables (all a store
/// holds, `SegmentStore::vars`).
fn skipped(segment: &Segment, error: &ParseError) {
    tracing::warn!(
        target: "codeg_lib::commands::history_transcript",
        segment = %segment.label,
        instance = %segment.instance,
        session = segment.external_id.as_deref().unwrap_or_default(),
        store = ?segment.store.as_ref().map(SegmentStore::env),
        %error,
        "a history segment can't be read; the others still load"
    );
}

/// One native session's events as segment `s0`, closed by the session patch.
fn read_session(
    kind: AgentType,
    env: &AgentEnv,
    session_id: &str,
    instance: AgentInstanceId,
) -> Result<Vec<AgentEvent>, AppCommandError> {
    let parser = build_agent_parser(kind, env);
    let mut events = parser
        .read_events(session_id, &segment_label(None))
        .map_err(parse_error_to_app_error)?;
    events.push(session_patch(Some(session_id.to_owned()), instance));
    Ok(events)
}

fn session_patch(session_id: Option<String>, instance: AgentInstanceId) -> AgentEvent {
    AgentEvent::SessionPatch {
        patch: Box::new(SessionPatch {
            session_id,
            instance: Some(instance),
            ..SessionPatch::default()
        }),
    }
}

/// The segments' events as one stream, with their boundaries (module docs,
/// steps 1 and 2).
fn stitch(segments: Vec<(Segment, Vec<AgentEvent>)>) -> Vec<AgentEvent> {
    let mut out = Vec::new();
    let mut used_turns: HashSet<TurnId> = HashSet::new();
    for (segment, mut events) in segments {
        if let Some(boundary) = &segment.boundary_before {
            let again = moves::said_again(items_of(&out), items_of(&events));
            out.push(AgentEvent::ItemUpsert {
                item: boundary.item(&segment.label),
            });
            out.extend(again.map(|item_id| AgentEvent::ItemClose {
                item_id,
                status: ItemStatus::Retracted,
            }));
        }
        keep_turns_apart(&mut events, &segment.label, &mut used_turns);
        let end = events.len();
        let places: Vec<usize> = segment
            .inner_boundaries
            .iter()
            .map(|boundary| place_of(boundary, &events).unwrap_or(end))
            .collect();
        let mut events = events.into_iter();
        for index in 0..=end {
            for (boundary, place) in segment.inner_boundaries.iter().zip(&places) {
                if *place == index {
                    out.push(AgentEvent::ItemUpsert {
                        item: boundary.item(&segment.label),
                    });
                }
            }
            out.extend(events.next());
        }
    }
    out
}

fn items_of(events: &[AgentEvent]) -> impl DoubleEndedIterator<Item = &Item> {
    events.iter().filter_map(|event| match event {
        AgentEvent::ItemUpsert { item } => Some(item),
        _ => None,
    })
}

/// Before which of its segment's `events` the inner `boundary` goes; `None`: after
/// all of them (module docs, step 1).
fn place_of(boundary: &Boundary, events: &[AgentEvent]) -> Option<usize> {
    boundary
        .anchor_item
        .as_deref()
        .and_then(|anchor| completion_of_anchor(events, anchor))
        .map(|completed| completed + 1)
        .or_else(|| first_said_after(events, boundary.began))
}

/// Where in `events` the first message written after `then` is: where the turn
/// it opens starts, or the message itself in a turn that was going on.
fn first_said_after(events: &[AgentEvent], then: DateTime<Utc>) -> Option<usize> {
    let mut opened = None;
    for (index, event) in events.iter().enumerate() {
        match event {
            AgentEvent::TurnStarted { .. } => opened = Some(index),
            AgentEvent::ItemUpsert { item } => {
                let turn = opened.take();
                let is_message = matches!(item.body, ItemBody::UserMessage { .. });
                if is_message && item.at.is_some_and(|at| at > then) {
                    return Some(turn.unwrap_or(index));
                }
            }
            _ => {}
        }
    }
    None
}

/// Where in `events` the turn holding item `anchor` completes.
fn completion_of_anchor(events: &[AgentEvent], anchor: &str) -> Option<usize> {
    let mut open: Option<&TurnId> = None;
    let mut anchor_turn: Option<TurnId> = None;
    for (index, event) in events.iter().enumerate() {
        match event {
            AgentEvent::TurnStarted { turn_id, .. } => open = Some(turn_id),
            AgentEvent::ItemUpsert { item }
                if anchor_turn.is_none() && item.id.as_str() == anchor =>
            {
                anchor_turn = Some(item.turn_id.clone().or_else(|| open.cloned())?);
            }
            AgentEvent::TurnCompleted { turn_id, .. }
                if anchor_turn.as_ref() == Some(turn_id) =>
            {
                return Some(index);
            }
            _ => {}
        }
    }
    None
}

/// Rename this segment's turn ids that an earlier segment already used to
/// `<label>:<id>` (module docs, step 2), then count them as used.
fn keep_turns_apart(events: &mut [AgentEvent], label: &str, used: &mut HashSet<TurnId>) {
    let renamed: HashMap<TurnId, TurnId> = events
        .iter()
        .filter_map(turn_of)
        .filter(|turn_id| used.contains(*turn_id))
        .map(|turn_id| (turn_id.clone(), TurnId::new(format!("{label}:{turn_id}"))))
        .collect();
    if !renamed.is_empty() {
        for event in events.iter_mut() {
            let slot = match event {
                AgentEvent::TurnStarted { turn_id, .. }
                | AgentEvent::TurnCompleted { turn_id, .. } => Some(turn_id),
                AgentEvent::ItemUpsert { item } => item.turn_id.as_mut(),
                _ => None,
            };
            if let Some(turn_id) = slot {
                if let Some(new_id) = renamed.get(&*turn_id) {
                    *turn_id = new_id.clone();
                }
            }
        }
    }
    used.extend(events.iter().filter_map(turn_of).cloned());
}

fn turn_of(event: &AgentEvent) -> Option<&TurnId> {
    match event {
        AgentEvent::TurnStarted { turn_id, .. } | AgentEvent::TurnCompleted { turn_id, .. } => {
            Some(turn_id)
        }
        _ => None,
    }
}

/// A tool call's input as the text the conversation detail matched on (its
/// `input_preview`): a string as is, structured input as JSON.
fn input_text(input: &serde_json::Value) -> String {
    match input {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Nest a `delegation` item carrying the child conversation under each Codeg
/// delegation's tool call matched to one of `children` (the conversation
/// detail's `inject_delegation_meta`, on items), right after the call.
fn attach_delegations(events: &mut Vec<AgentEvent>, children: &[DbConversationSummary]) {
    if children.is_empty() {
        return;
    }
    let by_tool_use: HashMap<&str, &DbConversationSummary> = children
        .iter()
        .filter_map(|child| Some((child.parent_tool_use_id.as_deref()?, child)))
        .collect();
    let by_task: HashMap<&str, &DbConversationSummary> = children
        .iter()
        .filter_map(|child| Some((child.delegation_call_id.as_deref()?, child)))
        .collect();
    let mut known: HashSet<ItemId> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ItemUpsert { item } => Some(item.id.clone()),
            _ => None,
        })
        .collect();
    let mut out = Vec::with_capacity(events.len());
    for event in events.drain(..) {
        let delegation = match &event {
            AgentEvent::ItemUpsert { item } => delegation_item(item, &by_tool_use, &by_task)
                .filter(|delegation| known.insert(delegation.id.clone())),
            _ => None,
        };
        out.push(event);
        if let Some(item) = delegation {
            out.push(AgentEvent::ItemUpsert { item });
        }
    }
    *events = out;
}

/// The `delegation` item for `item` when it is a Codeg delegation's tool call
/// matched to a child: `delegate_to_agent` (and any call the live path counts
/// as a delegation, e.g. OpenCode's code-mode `execute`) by its native call
/// id, else by the task id its result announces; `resume_delegation` by the task
/// id in its arguments.
fn delegation_item(
    item: &Item,
    by_tool_use: &HashMap<&str, &DbConversationSummary>,
    by_task: &HashMap<&str, &DbConversationSummary>,
) -> Option<Item> {
    let ItemBody::ToolCall(call) = &item.body else {
        return None;
    };
    let name = call.name.as_str();
    let input = call.input.as_ref().map(input_text);
    let by_call = || {
        native_call_id(call)
            .and_then(|native| by_tool_use.get(native))
            .or_else(|| {
                let task_id = call.output.as_deref().and_then(parse_delegate_task_id)?;
                by_task.get(task_id.as_str())
            })
            .copied()
    };
    let child = if name.contains("delegate_to_agent") {
        by_call()
    } else if name.contains("resume_delegation") {
        let task_id = input.as_deref().and_then(parse_resume_task_id);
        task_id.and_then(|task_id| by_task.get(task_id.as_str()).copied())
    } else if is_delegation_invocation(name, input.as_deref()) {
        by_call()
    } else {
        None
    };
    let child = child?;
    let task_id = child
        .delegation_call_id
        .clone()
        .filter(|task_id| !task_id.trim().is_empty())?;
    let preview = child
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned);
    let assistant_name = child
        .assistant_name
        .clone()
        .filter(|_| child.assistant_id.is_some() || child.bot_uid.is_some());
    Some(Item {
        id: ItemId::new(format!("{}:delegation", item.id)),
        turn_id: item.turn_id.clone(),
        parent_id: Some(item.id.clone()),
        status: delegation_status(&child.status),
        at: item.at,
        body: ItemBody::Delegation {
            task_id,
            child_conversation_id: Some(child.id),
            child_connection_id: None,
            agent: Some(AgentInstanceId::default_for(child.agent_type)),
            preview,
            assistant_id: child.assistant_id,
            assistant_name,
        },
    })
}

/// A child row's status as its delegation's: the mapping of
/// `build_historical_delegation_meta` (`cancelled` covers every failure the
/// row can't tell apart, so it reads as failed).
fn delegation_status(status: &str) -> ItemStatus {
    match status {
        "pending_review" | "completed" => ItemStatus::Completed,
        "cancelled" => ItemStatus::Failed,
        _ => ItemStatus::InProgress,
    }
}

/// Give each tool call with a kept approval record and no approval of its
/// own that approval (the conversation detail's `inject_tool_approvals`).
fn attach_approvals(events: &mut [AgentEvent], approvals: &[ToolApprovalInfo]) {
    if approvals.is_empty() {
        return;
    }
    let by_call: HashMap<&str, &ToolApprovalInfo> = approvals
        .iter()
        .map(|approval| (approval.tool_call_id.as_str(), approval))
        .collect();
    for event in events.iter_mut() {
        let AgentEvent::ItemUpsert { item } = event else {
            continue;
        };
        let ItemBody::ToolCall(call) = &mut item.body else {
            continue;
        };
        if call.approval.is_some() {
            continue;
        }
        let record = native_call_id(call).and_then(|native| by_call.get(native).copied());
        if let Some(record) = record {
            call.approval = Some(tool_approval(record));
        }
    }
}

/// An approval record as the call's answered approval. The record keeps no
/// request id or option id: the request id is `approval:<tool call id>`.
fn tool_approval(record: &ToolApprovalInfo) -> ToolApproval {
    ToolApproval {
        request_id: RequestId::new(format!("approval:{}", record.tool_call_id)),
        option_id: None,
        label: Some(record.option_name.clone()).filter(|label| !label.is_empty()),
        intent: option_intent(&record.option_kind),
        origin: Some(answer_origin(&record.origin)),
        at: Some(record.decided_at),
    }
}

/// An ACP option kind (`allow_once`, `reject_always`, …) as an intent.
fn option_intent(kind: &str) -> Option<OptionIntent> {
    let (action, scope) = match kind {
        "allow_once" => (IntentAction::Allow, IntentScope::Once),
        "allow_always" => (IntentAction::Allow, IntentScope::Always),
        "reject_once" => (IntentAction::Reject, IntentScope::Once),
        "reject_always" => (IntentAction::Reject, IntentScope::Always),
        _ => return None,
    };
    Some(OptionIntent { action, scope })
}

/// A record's origin kind as the contract's origin; one whose details the
/// record doesn't keep (a CLI run's id, an assistant's, an extension's) is
/// `other`.
fn answer_origin(kind: &str) -> AnswerOrigin {
    serde_json::from_value(serde_json::json!({ "type": kind })).unwrap_or(AnswerOrigin::Other)
}

#[cfg(feature = "tauri-runtime")]
fn app_data_dir(app_handle: &tauri::AppHandle) -> std::path::PathBuf {
    use tauri::Manager;
    app_handle
        .path()
        .app_data_dir()
        .map(|dir| crate::paths::resolve_effective_data_dir(&dir))
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn conversation_history_transcript(
    db: tauri::State<'_, AppDatabase>,
    app_handle: tauri::AppHandle,
    conversation_id: i32,
) -> Result<TranscriptSnapshot, AppCommandError> {
    conversation_history_transcript_core(&db, &app_data_dir(&app_handle), conversation_id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn conversation_history_transcript_page(
    db: tauri::State<'_, AppDatabase>,
    app_handle: tauri::AppHandle,
    conversation_id: i32,
    cursor: OlderCursor,
    limit: Option<u32>,
) -> Result<TranscriptPage, AppCommandError> {
    conversation_history_transcript_page_core(
        &db,
        &app_data_dir(&app_handle),
        conversation_id,
        cursor,
        limit,
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn conversation_history_transcript_outline(
    db: tauri::State<'_, AppDatabase>,
    app_handle: tauri::AppHandle,
    conversation_id: i32,
    cursor: OlderCursor,
) -> Result<TranscriptPage, AppCommandError> {
    conversation_history_transcript_outline_core(
        &db,
        &app_data_dir(&app_handle),
        conversation_id,
        cursor,
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn conversation_history_transcript_items(
    db: tauri::State<'_, AppDatabase>,
    app_handle: tauri::AppHandle,
    conversation_id: i32,
    item_ids: Vec<ItemId>,
) -> Result<TranscriptItems, AppCommandError> {
    conversation_history_transcript_items_core(
        &db,
        &app_data_dir(&app_handle),
        conversation_id,
        item_ids,
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn conversation_history_session_transcript(
    db: tauri::State<'_, AppDatabase>,
    app_handle: tauri::AppHandle,
    agent_type: AgentType,
    session_id: String,
    instance: Option<AgentInstanceId>,
) -> Result<TranscriptSnapshot, AppCommandError> {
    conversation_history_session_transcript_core(
        &db,
        &app_data_dir(&app_handle),
        agent_type,
        session_id,
        instance,
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn conversation_history_session_transcript_items(
    db: tauri::State<'_, AppDatabase>,
    app_handle: tauri::AppHandle,
    agent_type: AgentType,
    session_id: String,
    instance: Option<AgentInstanceId>,
    item_ids: Vec<ItemId>,
) -> Result<TranscriptItems, AppCommandError> {
    conversation_history_session_transcript_items_core(
        &db,
        &app_data_dir(&app_handle),
        agent_type,
        session_id,
        instance,
        item_ids,
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn conversation_reply_stats(
    manager: tauri::State<'_, ConnectionManager>,
    db: tauri::State<'_, AppDatabase>,
    app_handle: tauri::AppHandle,
    conversation_id: i32,
    connection_id: Option<String>,
) -> Result<Vec<ReplyStats>, AppCommandError> {
    conversation_reply_stats_core(
        &manager,
        &db,
        &app_data_dir(&app_handle),
        conversation_id,
        connection_id,
    )
    .await
}

#[cfg(test)]
pub(crate) mod tests;
