//! Conversations and permission answers (plan §6.2 `conversations:*`, `permissions:respond`; deltas D3, D4, D62).
//!
//! Owner after wave 0: M1. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.
//!
//! Reads go through the conversation service's read-only queries and the
//! light history parse, sliced into pages (with a short-lived cache of the
//! parse for paging), never through
//! the frontend command wrappers, which sync titles and edit IM messages
//! (plan §6.2). Writes that must not stop half-way — creating a conversation
//! with its origin row, starting a connection and sending a prompt, cancelling
//! a turn — run on a task of their own that the handler awaits: the gateway's
//! request timeout, a `$/cancelRequest` or a revocation only drop the wait
//! (the pattern of `cli_run::automations`, code map root.md §4.2).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use codeg_acp::sources::before::before_open;
use codeg_acp::sources::picker::{PickFor, PickRequest};
use codeg_acp::sources::start::{self, Start};
use codeg_extension::api::conversations::{
    truncate_utf8, CancelConversationParams, CancelConversationResult, Conversation,
    ConversationKind, ConversationList, ConversationMessage, ConversationStatus,
    CreateConversationParams, CreateConversationResult, GetConversationParams,
    ListConversationsParams, ListMessagesParams, MessageBlock, MessageList, MessageRole,
    SendPromptAttachment, SendPromptParams, SendPromptResult, MAX_MESSAGE_PREVIEW_BYTES,
};
use codeg_extension::api::permissions::{RespondPermissionParams, RespondPermissionResult};
use codeg_extension::api::TokenUsage;
use codeg_extension::gate::RevocationGate;
use codeg_extension::hooks::{
    select_option, PermissionDecision, PermissionOption, PermissionOptionKind,
};
use codeg_extension::ids::{ActivationRef, InstanceId};
use codeg_extension::protocol::MAX_MESSAGE_BYTES;
use codeg_extension::{ExtError, ExtResult};
use codeg_protocol::agent::AgentInstanceId;
use sea_orm::{ActiveEnum, ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

use crate::acp::error::AcpError;
use crate::acp::ext_permission::PermissionSettlement;
use crate::acp::manager::ConnectionManager;
use crate::acp::prompt_admission::PromptSource;
use crate::acp::types::{
    PermissionAnswerOrigin, PermissionOptionInfo, PromptInputBlock, PromptSendOutcome,
};
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::commands::acp::{
    instance_of_conversation, resolve_for_spawn, spawn_with_conversation_selection,
    verify_agent_installed,
};
use crate::commands::conversation_ops::get_folder_conversation_core;
use crate::commands::conversation_ops::{create_conversation_core_on, emit_conversation_upsert};
use crate::commands::turn_window::resolve_page_bounds;
use crate::db::entities::{conversation, extension_conversation_origin};
use crate::db::error::DbError;
use crate::db::service::{conversation_service, conversation_source_service, folder_service};
use crate::extensions::gateway::MethodContext;
use crate::extensions::HostServices;
use crate::models::folder::FolderDetail;
use crate::models::message::{ContentBlock, ImageData, MessageTurn, TurnRole};
use crate::models::{AgentType, ConversationSelection, DbConversationSummary};
use crate::moves::without_handoff;

/// Page size when the call gives none (K0a-2 assumption 4).
const DEFAULT_PAGE_SIZE: u32 = 50;

/// Largest page; a larger `limit` is cut to it, not refused.
const MAX_PAGE_SIZE: u32 = 200;

/// The `owner_window_label` of a connection an extension's prompt started
/// (deltas D3): not a window, so nothing window-scoped ever claims it.
const OWNER_LABEL_PREFIX: &str = "ext:";

/// The session config option a conversation's model is stored under in its
/// selection (the key the delegation spawns use too).
const MODEL_CONFIG_ID: &str = "model";

/// What one `conversations/messages` page may take of the protocol's message
/// limit; the rest is headroom for the JSON-RPC envelope.
const MESSAGES_BUDGET_BYTES: usize = MAX_MESSAGE_BYTES - 256 * 1024;

/// Tags inside the opaque cursors, so a cursor of one method is refused by
/// the other.
const LIST_CURSOR_TAG: &str = "c1";
const MESSAGES_CURSOR_TAG: &str = "m1";

/// Most text one `conversations/messages` message carries, in JSON-escaped
/// bytes: its text, thinking and error blocks and its tool previews together,
/// and separately its joined `text`. Keeps the largest message well under the
/// protocol's 4 MB message limit; a message cut to it says `truncated: true`.
const MAX_MESSAGE_TEXT_BYTES: usize = 1024 * 1024;

/// One lock per conversation for "find its connection or start one", so two
/// `sendPrompt`s racing on a conversation with no connection start one
/// connection, not two. Entries are weak: a lock lives while a send holds or
/// waits for it, and the map drops dead entries as it goes.
static LAUNCH_LOCKS: LazyLock<Mutex<HashMap<i32, Weak<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// How long a parsed history serves the older pages of
/// `conversations/messages`. Every page needs the whole session file parsed
/// (the parsers have no partial read), so paging back through a long history
/// parsed it once per page; the newest page (no cursor) always parses afresh
/// and the pages behind it reuse that parse for a while. A cursor is an
/// absolute turn index and transcripts only grow at the end, so the older
/// turns a reused parse shows are the ones a fresh parse would.
const PARSED_HISTORY_TTL: Duration = Duration::from_secs(30);

/// How many parsed histories [`PARSED_HISTORIES`] keeps (least recently used
/// go first): a few extensions paging a few conversations at once.
const PARSED_HISTORY_CACHE_LEN: usize = 4;

/// Recently parsed histories for `conversations/messages`, shared by every
/// extension (the turns do not depend on who reads them).
static PARSED_HISTORIES: LazyLock<Mutex<ParsedHistories>> =
    LazyLock::new(|| Mutex::new(ParsedHistories::default()));

/// A small LRU of parsed (and rewrite-paired) histories, most recent last.
#[derive(Default)]
struct ParsedHistories {
    entries: VecDeque<(i32, Instant, Arc<Vec<MessageTurn>>)>,
}

impl ParsedHistories {
    /// `conversation`'s turns when parsed less than [`PARSED_HISTORY_TTL`]
    /// before `now`; a hit becomes the most recent entry.
    fn get(&mut self, conversation: i32, now: Instant) -> Option<Arc<Vec<MessageTurn>>> {
        let index = self.entries.iter().position(|(id, parsed_at, _)| {
            *id == conversation && now.saturating_duration_since(*parsed_at) < PARSED_HISTORY_TTL
        })?;
        let entry = self.entries.remove(index)?;
        let turns = Arc::clone(&entry.2);
        self.entries.push_back(entry);
        Some(turns)
    }

    /// Keeps `turns`, from a parse that started at `started`, in place of
    /// `conversation`'s entry from a parse that started earlier, dropping
    /// the least recently used past [`PARSED_HISTORY_CACHE_LEN`]. A parse
    /// that started before the kept one is not kept: two overlapping reads
    /// may finish out of order, and the newest page's cursor must keep
    /// pointing into the parse it came from (or a later one).
    fn put(&mut self, conversation: i32, started: Instant, turns: Arc<Vec<MessageTurn>>) {
        if self
            .entries
            .iter()
            .any(|(id, kept, _)| *id == conversation && *kept > started)
        {
            return;
        }
        self.entries.retain(|(id, _, _)| *id != conversation);
        self.entries.push_back((conversation, started, turns));
        while self.entries.len() > PARSED_HISTORY_CACHE_LEN {
            self.entries.pop_front();
        }
    }
}

// ---------------------------------------------------------------------------
// conversations:read
// ---------------------------------------------------------------------------

/// `conversations/list`. Lists conversations, newest first, a page at a time (plan deltas D62: the gateway pages the read-only query; `cursor` is opaque). Read-only queries only, never the frontend command wrappers (plan §6.2).
///
/// With `folderId`: every conversation of that folder
/// (`conversation_service::list_by_folder`: sub-sessions, ask, loop and
/// personal ones too). Without: the sidebar's set across folders
/// (`conversation_service::list_all` without children; loop and personal
/// sessions are left out). Ordered by `updatedAt` then id, both descending;
/// the cursor, the order and the page size are in the query
/// (`conversation_service::list_page_by_activity`). Errors: `invalid_params` (a bad id
/// or cursor), `not_found` (an unknown `folderId`).
pub async fn list(
    cx: &MethodContext<'_>,
    params: ListConversationsParams,
) -> ExtResult<ConversationList> {
    let conn = &cx.deps.services.db.conn;
    let limit = page_limit(params.limit);
    let after = match params.cursor.as_deref() {
        Some(cursor) => Some(decode_list_cursor(cursor)?),
        None => None,
    };
    let folder_id = match params.folder_id.as_deref() {
        Some(raw) => {
            let folder_id = parse_id("folderId", raw)?;
            ensure_folder(conn, folder_id).await?;
            Some(folder_id)
        }
        None => None,
    };
    // One row past the page says whether there is a next one.
    let rows =
        conversation_service::list_page_by_activity(conn, folder_id, after, limit as u64 + 1)
            .await
            .map_err(db_failure)?;
    let (page, next_cursor) = page_conversations(rows, after, limit);
    Ok(ConversationList {
        conversations: page.iter().map(to_conversation).collect(),
        next_cursor,
    })
}

/// `conversations/get`. Reads one conversation; an unknown id is `not_found` (deltas D62).
pub async fn get(cx: &MethodContext<'_>, params: GetConversationParams) -> ExtResult<Conversation> {
    let id = parse_id("id", &params.id)?;
    let summary = load_summary(&cx.deps.services.db.conn, id).await?;
    Ok(to_conversation(&summary))
}

/// `conversations/messages`. Reads a conversation's messages (deltas D62), at most `limit`.
///
/// Without a cursor: the newest page. Within a page the messages are oldest
/// first; `nextCursor` reaches further back. Tool inputs and outputs are cut
/// to [`MAX_MESSAGE_PREVIEW_BYTES`], a message's text to
/// [`MAX_MESSAGE_TEXT_BYTES`] (marked `truncated`), images carry no bytes, and
/// a page that would not fit the protocol's message limit holds fewer
/// messages. Errors:
/// `invalid_params`, `not_found` (an unknown conversation).
pub async fn messages(
    cx: &MethodContext<'_>,
    params: ListMessagesParams,
) -> ExtResult<MessageList> {
    let conn = &cx.deps.services.db.conn;
    let id = parse_id("id", &params.id)?;
    let limit = page_limit(params.limit);
    let before_index = match params.cursor.as_deref() {
        Some(cursor) => decode_messages_cursor(cursor)?,
        None => usize::MAX,
    };
    ensure_conversation(conn, id).await?;
    let older_page = params.cursor.is_some().then_some(before_index);
    let turns = history_turns(conn, id, older_page).await?;
    let (start, end) = resolve_page_bounds(&turns, before_index, limit);
    Ok(message_page(
        &turns[start..end],
        start,
        limit,
        MESSAGES_BUDGET_BYTES,
    ))
}

/// `id`'s whole history as the history page path reads it (full parse, then
/// the prompt-rewrite pairing). An older page (`older_page`: the turns
/// before that index) may reuse a recent parse (see [`PARSED_HISTORY_TTL`])
/// that reaches its cursor — a shorter one is older than the parse the
/// cursor came from, and would make the page skip turns; the newest page
/// parses afresh and leaves its parse for the pages behind it.
async fn history_turns(
    conn: &sea_orm::DatabaseConnection,
    id: i32,
    older_page: Option<usize>,
) -> ExtResult<Arc<Vec<MessageTurn>>> {
    if let Some(before_index) = older_page {
        let cached = PARSED_HISTORIES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(id, Instant::now());
        if let Some(turns) = cached.filter(|turns| turns.len() >= before_index) {
            return Ok(turns);
        }
    }
    let started = Instant::now();
    let (detail, _parsed_title) = get_folder_conversation_core(conn, id)
        .await
        .map_err(app_failure)?;
    let mut turns = detail.turns;
    crate::acp::prompt_admission::pair_prompt_rewrites(conn, id, &mut turns).await;
    let turns = Arc::new(turns);
    PARSED_HISTORIES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .put(id, started, Arc::clone(&turns));
    Ok(turns)
}

// ---------------------------------------------------------------------------
// conversations:write
// ---------------------------------------------------------------------------

/// `conversations/create`. Creates a saved conversation with `create_conversation_core_on`, origin `extension:<instance>` (deltas D4, D65).
///
/// The row, its locked title, its model and mode (stored as the
/// conversation's selection, which the first connection reads) and its
/// `extension_conversation_origin` row are written on a task of their own,
/// then the sidebar hears of it (`emit_conversation_upsert`). No agent is
/// started. Errors: `invalid_params` (a bad folder id, an unknown agent),
/// `not_found` (an unknown folder).
pub async fn create(
    cx: &MethodContext<'_>,
    params: CreateConversationParams,
) -> ExtResult<CreateConversationResult> {
    let folder_id = parse_id("folderId", &params.folder_id)?;
    let agent = AgentType::from_wire(&params.agent)
        .ok_or_else(|| ExtError::invalid_params(format!("unknown agent `{}`", params.agent)))?;
    let services = Arc::clone(&cx.deps.services);
    // `create_conversation_core_on` inserts a row for any folder id.
    ensure_folder(&services.db.conn, folder_id).await?;
    let instance = cx.instance().clone();
    let task = tokio::spawn(async move {
        create_conversation(&services, folder_id, agent, params, &instance).await
    });
    let id = joined(task.await)?;
    Ok(CreateConversationResult { id: id.to_string() })
}

/// `conversations/sendPrompt`. Sends a prompt: `resolve_for_spawn` on the conversation's instance → `verify_agent_installed` → `spawn_with_conversation_selection` (owner label `ext:<instance>`, no `note_owner_prompt`) → `send_prompt_linked_with_message_id` with the extension origin (plan deltas D3, D4). The prompt goes through every extension's `prompt.before`.
///
/// A connection already bound to the conversation is reused. A refusal by a
/// `prompt.before` hook is the result `denied`, not an error. Errors:
/// `invalid_params` (a bad id, an empty prompt, an unusable file path),
/// `not_found` (an unknown conversation or folder), `invalid_state` (a turn
/// is running, or the conversation moved folders under its connection),
/// `unavailable` (the agent cannot start, its connection is gone, or the
/// extension was disabled meanwhile).
pub async fn send_prompt(
    cx: &MethodContext<'_>,
    params: SendPromptParams,
) -> ExtResult<SendPromptResult> {
    let conversation_id = parse_id("id", &params.id)?;
    let services = Arc::clone(&cx.deps.services);
    let summary = load_summary(&services.db.conn, conversation_id).await?;
    let folder = ensure_folder(&services.db.conn, summary.folder_id).await?;
    let blocks = prompt_blocks(&params.text, params.attachments, Path::new(&folder.path))?;
    let launch = launch_request(&summary, &folder.path, cx.instance());
    let gate = Arc::clone(&cx.deps.gate);
    let activation = cx.activation().clone();
    let message_id = format!("ext-{}", uuid::Uuid::new_v4());
    let task = tokio::spawn(async move {
        deliver_prompt(&services, &gate, &activation, launch, blocks, message_id).await
    });
    joined(task.await)
}

/// `conversations/cancel`. Cancels the conversation's running turn, if any.
///
/// `cancelled: false` when no connection is bound to the conversation or no
/// turn is running on it. Errors: `invalid_params`, `not_found` (an unknown
/// conversation).
pub async fn cancel(
    cx: &MethodContext<'_>,
    params: CancelConversationParams,
) -> ExtResult<CancelConversationResult> {
    let conversation_id = parse_id("id", &params.id)?;
    let services = Arc::clone(&cx.deps.services);
    ensure_conversation(&services.db.conn, conversation_id).await?;
    let task = tokio::spawn(async move { cancel_turn(&services, conversation_id).await });
    let cancelled = joined(task.await)?;
    Ok(CancelConversationResult { cancelled })
}

// ---------------------------------------------------------------------------
// permissions:respond
// ---------------------------------------------------------------------------

/// `permissions/respond`. Answers a permission request through `respond_permission_from` with the extension origin: the same priority, option mapping and bookkeeping as the hook (plan §7.4); refused (`invalid_state`) when the instance's "answer permissions automatically" switch is off (`GatewayDeps::auto_answer`), under an explicit policy, while the hook chain still runs, or for an allow the chain marked "cannot allow".
///
/// This handler maps the decision onto the request's own options (strictly
/// by kind: `once` and `always` are told apart) and the settlement onto the
/// result; every refusal rule is judged by the one settle path
/// (`ext_permission::check_extension_answer`), at the moment of settling.
/// Errors: `invalid_params` (`ask`, a bad conversation id, an id pending on
/// more than one conversation), `not_found` (no such pending request),
/// `invalid_state` (no single option for the decision, or refused).
pub async fn respond_permission(
    cx: &MethodContext<'_>,
    params: RespondPermissionParams,
) -> ExtResult<RespondPermissionResult> {
    if matches!(params.decision, PermissionDecision::Ask) {
        return Err(ExtError::invalid_params(
            "`ask` answers nothing: leave the request to the user instead",
        ));
    }
    let conversation_id = match params.conversation_id.as_deref() {
        Some(raw) => Some(parse_id("conversationId", raw)?),
        None => None,
    };
    let manager = &cx.deps.services.connections;

    // CCR(M1-1): only the request on screen (`SessionState.pending_permission`)
    // is found here; one an extension chain is still deciding, or one queued
    // behind the card, is `not_found` until the manager can answer by decision.
    let (conn_id, offered) =
        find_pending_request(manager, conversation_id, &params.request_id).await?;

    // CCR(M1-1): mapped here against the card's options rather than under the
    // connection's queue lock.
    let options = extension_options(&offered);
    let option_id = select_option(params.decision, &options)
        .map(|option| option.option_id.clone())
        .ok_or_else(|| {
            ExtError::invalid_state(format!(
                "permission request {} offers no single option for `{}`",
                params.request_id,
                decision_name(params.decision)
            ))
        })?;

    let origin = PermissionAnswerOrigin::Extension {
        instance: cx.instance().clone(),
    };
    let settlement = manager
        .respond_permission_from(&conn_id, &params.request_id, &option_id, origin)
        .await;
    match settlement {
        Ok(PermissionSettlement::Settled) => Ok(RespondPermissionResult { option_id }),
        Ok(PermissionSettlement::InvalidState { reason }) => Err(ExtError::invalid_state(reason)),
        Ok(PermissionSettlement::NotFound)
        | Err(AcpError::ConnectionNotFound(_) | AcpError::ProcessExited) => {
            Err(request_not_found(&params.request_id))
        }
        Err(error) => Err(ExtError::internal(format!(
            "answering permission request {} failed: {error}",
            params.request_id
        ))),
    }
}

// ---------------------------------------------------------------------------
// Ids, cursors, pages
// ---------------------------------------------------------------------------

/// A row id from its decimal string form: positive, digits only.
fn parse_id(field: &str, raw: &str) -> ExtResult<i32> {
    let digits = !raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_digit());
    match raw.parse::<i32>() {
        Ok(id) if digits && id > 0 => Ok(id),
        _ => Err(ExtError::invalid_params(format!(
            "`{field}` must be a decimal id, got {raw:?}"
        ))),
    }
}

/// `limit` as a page size: 50 when absent, cut to 1..=200.
fn page_limit(limit: Option<u32>) -> usize {
    limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE) as usize
}

fn bad_cursor() -> ExtError {
    ExtError::invalid_params("`cursor` is not a cursor this method returned")
}

/// The fields of an opaque cursor, after its tag.
fn decode_cursor(cursor: &str, tag: &str) -> ExtResult<Vec<String>> {
    let bytes = URL_SAFE_NO_PAD.decode(cursor).map_err(|_| bad_cursor())?;
    let text = String::from_utf8(bytes).map_err(|_| bad_cursor())?;
    let mut parts = text.split(':');
    if parts.next() != Some(tag) {
        return Err(bad_cursor());
    }
    Ok(parts.map(str::to_owned).collect())
}

/// The list cursor after the row keyed `(updated_ms, id)`.
fn encode_list_cursor(updated_ms: i64, id: i32) -> String {
    URL_SAFE_NO_PAD.encode(format!("{LIST_CURSOR_TAG}:{updated_ms}:{id}"))
}

fn decode_list_cursor(cursor: &str) -> ExtResult<(i64, i32)> {
    match decode_cursor(cursor, LIST_CURSOR_TAG)?.as_slice() {
        [updated_ms, id] => Ok((
            updated_ms.parse().map_err(|_| bad_cursor())?,
            id.parse().map_err(|_| bad_cursor())?,
        )),
        _ => Err(bad_cursor()),
    }
}

/// The messages cursor: the history index the next (older) page ends before.
fn encode_messages_cursor(before_index: usize) -> String {
    URL_SAFE_NO_PAD.encode(format!("{MESSAGES_CURSOR_TAG}:{before_index}"))
}

fn decode_messages_cursor(cursor: &str) -> ExtResult<usize> {
    match decode_cursor(cursor, MESSAGES_CURSOR_TAG)?.as_slice() {
        [before_index] => before_index.parse().map_err(|_| bad_cursor()),
        _ => Err(bad_cursor()),
    }
}

/// The order of `conversations/list`: `(updatedAt in ms, id)`, descending.
fn list_key(summary: &DbConversationSummary) -> (i64, i32) {
    (summary.updated_at.timestamp_millis(), summary.id)
}

/// The page of `rows` after `after` (exclusive), at most `limit` long, and
/// the cursor of the page after it. `rows` comes from the query already in
/// this order and past the cursor (one row more than the page when there is
/// a next one); sorting and filtering it again keeps a page from ever
/// repeating a row should the database's key and chrono's ever disagree.
fn page_conversations(
    mut rows: Vec<DbConversationSummary>,
    after: Option<(i64, i32)>,
    limit: usize,
) -> (Vec<DbConversationSummary>, Option<String>) {
    rows.sort_by_key(|row| std::cmp::Reverse(list_key(row)));
    let mut page: Vec<DbConversationSummary> = rows
        .into_iter()
        .filter(|row| match after {
            Some(after) => list_key(row) < after,
            None => true,
        })
        .collect();
    if page.len() <= limit {
        return (page, None);
    }
    page.truncate(limit);
    let next = page.last().map(|row| {
        let (updated_ms, id) = list_key(row);
        encode_list_cursor(updated_ms, id)
    });
    (page, next)
}

/// One `conversations/messages` page out of a history page that starts at
/// history index `turns_offset`: the newest `limit` turns of it (the history
/// page may hold a few more, aligned back to a user turn), fewer when their
/// JSON would exceed `budget` bytes (never fewer than one).
fn message_page(
    turns: &[MessageTurn],
    turns_offset: usize,
    limit: usize,
    budget: usize,
) -> MessageList {
    let skipped = turns.len().saturating_sub(limit);
    let mut converted: Vec<ConversationMessage> = turns[skipped..].iter().map(to_message).collect();
    let mut kept = 0;
    let mut used = 0;
    for message in converted.iter_mut().rev() {
        let mut size = json_size(message) + 1;
        if kept == 0 && size > budget {
            // The newest message alone is too large even after its text was
            // cut (thousands of blocks): drop its last blocks until it fits.
            size = fit_message(message, budget.saturating_sub(1)) + 1;
        }
        if kept > 0 && used + size > budget {
            break;
        }
        used += size;
        kept += 1;
    }
    let dropped = converted.len() - kept;
    let start = turns_offset + skipped + dropped;
    MessageList {
        messages: converted.into_iter().skip(dropped).collect(),
        next_cursor: (start > 0).then(|| encode_messages_cursor(start)),
    }
}

fn json_size<T: serde::Serialize + ?Sized>(value: &T) -> usize {
    serde_json::to_vec(value).map_or(0, |bytes| bytes.len())
}

/// Drops `message`'s last blocks until its JSON takes at most `budget` bytes
/// (or it has none left), marking it `truncated`; its new size.
fn fit_message(message: &mut ConversationMessage, budget: usize) -> usize {
    if json_size(message) <= budget {
        return json_size(message);
    }
    // CCR(M1-2): set first, so the size below counts the marker.
    message.truncated = true;
    let mut size = json_size(message);
    while size > budget {
        let Some(block) = message.blocks.pop() else {
            break;
        };
        // The block and, unless it was the only one, its separating comma.
        let separator = usize::from(!message.blocks.is_empty());
        size = size.saturating_sub(json_size(&block) + separator);
    }
    json_size(message)
}

// ---------------------------------------------------------------------------
// Rows and their wire forms
// ---------------------------------------------------------------------------

fn db_failure(error: impl std::fmt::Display) -> ExtError {
    ExtError::internal(format!("database error: {error}"))
}

/// An `AppCommandError` of the conversation commands: `NotFound` stays
/// `not_found`, everything else is the host's own failure.
fn app_failure(error: AppCommandError) -> ExtError {
    match error.code {
        AppErrorCode::NotFound => ExtError::not_found(error.message),
        _ => ExtError::internal(error.message),
    }
}

fn conversation_not_found(id: i32) -> ExtError {
    ExtError::not_found(format!("conversation {id} not found"))
}

fn request_not_found(request_id: &str) -> ExtError {
    ExtError::not_found(format!("no pending permission request {request_id}"))
}

/// The folder `folder_id` (not deleted), or `not_found`.
async fn ensure_folder(
    conn: &sea_orm::DatabaseConnection,
    folder_id: i32,
) -> ExtResult<FolderDetail> {
    folder_service::get_folder_by_id(conn, folder_id)
        .await
        .map_err(db_failure)?
        .ok_or_else(|| ExtError::not_found(format!("folder {folder_id} not found")))
}

/// `not_found` unless conversation `id` exists and is not deleted.
async fn ensure_conversation(conn: &sea_orm::DatabaseConnection, id: i32) -> ExtResult<()> {
    let row = conversation::Entity::find_by_id(id)
        .filter(conversation::Column::DeletedAt.is_null())
        .one(conn)
        .await
        .map_err(db_failure)?;
    match row {
        Some(_) => Ok(()),
        None => Err(conversation_not_found(id)),
    }
}

/// Conversation `id`'s summary. `get_by_id` reports a missing row as a
/// `DbError::Migration` (a 500 in the command shells, deltas D62), so the row
/// is looked up first; a row deleted in between reads the same.
async fn load_summary(
    conn: &sea_orm::DatabaseConnection,
    id: i32,
) -> ExtResult<DbConversationSummary> {
    ensure_conversation(conn, id).await?;
    conversation_service::get_by_id(conn, id)
        .await
        .map_err(|error| match error {
            DbError::Migration(_) => conversation_not_found(id),
            other => db_failure(other),
        })
}

/// A conversation as extensions see it. A stored status this API does not
/// know reads as `completed`, a kind as `regular` (neither exists today).
fn to_conversation(summary: &DbConversationSummary) -> Conversation {
    Conversation {
        id: summary.id.to_string(),
        folder_id: summary.folder_id.to_string(),
        title: summary.title.clone(),
        agent: summary.agent_type.as_wire().into_owned(),
        status: ConversationStatus::from_internal(&summary.status)
            .unwrap_or(ConversationStatus::Completed),
        kind: ConversationKind::from_internal(&summary.kind.to_value())
            .unwrap_or(ConversationKind::Regular),
        model: summary.model.clone(),
        git_branch: summary.git_branch.clone(),
        message_count: summary.message_count,
        parent_id: summary.parent_id.map(|id| id.to_string()),
        created_at: summary.created_at.timestamp_millis(),
        updated_at: summary.updated_at.timestamp_millis(),
    }
}

/// A preview cut to [`MAX_MESSAGE_PREVIEW_BYTES`] (the contract's documented
/// cut, not a `truncated` one).
fn preview(text: &str) -> &str {
    truncate_utf8(text, MAX_MESSAGE_PREVIEW_BYTES).0
}

/// How many bytes `c` takes inside a JSON string (serde_json's escaping:
/// two-byte escapes for quotes, backslashes and the common control
/// characters, `\u00XX` for the other control characters).
fn json_char_len(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{08}' | '\u{0c}' => 2,
        c if (c as u32) < 0x20 => 6,
        c => c.len_utf8(),
    }
}

/// `text` cut on a character boundary so its JSON string form (quotes aside)
/// takes at most `max` bytes; with that size and whether it was cut.
fn cut_for_json(text: &str, max: usize) -> (&str, usize, bool) {
    let mut used = 0;
    for (index, c) in text.char_indices() {
        let cost = json_char_len(c);
        if used + cost > max {
            return (truncate_utf8(text, index).0, used, true);
        }
        used += cost;
    }
    (text, used, false)
}

/// What is left of one message's [`MAX_MESSAGE_TEXT_BYTES`] (counted as
/// JSON-escaped bytes, which is what the frame carries), spent block by
/// block in order; cut on UTF-8 boundaries.
struct TextBudget {
    left: usize,
    cut: bool,
}

impl TextBudget {
    fn new() -> Self {
        Self {
            left: MAX_MESSAGE_TEXT_BYTES,
            cut: false,
        }
    }

    /// `text`, cut to what is left of the budget.
    fn take(&mut self, text: &str) -> String {
        let (kept, used, cut) = cut_for_json(text, self.left);
        self.left -= used;
        self.cut |= cut;
        kept.to_owned()
    }
}

/// An image's URI, unless it is a `data:` URI: that would be the image's
/// bytes, which messages leave out.
fn image_uri(uri: Option<&str>) -> Option<String> {
    uri.filter(|uri| {
        !uri.get(..5)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
    })
    .map(str::to_owned)
}

fn image_block(image: &ImageData) -> MessageBlock {
    MessageBlock::Image {
        mime_type: image.mime_type.clone(),
        uri: image_uri(image.uri.as_deref()),
    }
}

/// One history turn as a message: text joined, tool input and output cut,
/// images without their bytes. What Codeg told a new session of the
/// conversation ahead of the user's message is left out: the messages it
/// retells are there themselves. The text of its blocks shares one
/// [`MAX_MESSAGE_TEXT_BYTES`] budget, its joined `text` another; a message cut
/// to either says `truncated`.
fn to_message(turn: &MessageTurn) -> ConversationMessage {
    let mut budget = TextBudget::new();
    let mut texts: Vec<&str> = Vec::new();
    let mut blocks = Vec::with_capacity(turn.blocks.len());
    for block in &turn.blocks {
        match block {
            ContentBlock::Text { text } => {
                let said = match turn.role {
                    TurnRole::User => without_handoff(text),
                    _ => text.as_str(),
                };
                if said.is_empty() && !text.is_empty() {
                    continue;
                }
                if !said.is_empty() {
                    texts.push(said);
                }
                blocks.push(MessageBlock::Text {
                    text: budget.take(said),
                });
            }
            ContentBlock::Thinking { text } => {
                blocks.push(MessageBlock::Thinking {
                    text: budget.take(text),
                });
            }
            ContentBlock::Image { mime_type, uri, .. } => blocks.push(MessageBlock::Image {
                mime_type: mime_type.clone(),
                uri: image_uri(uri.as_deref()),
            }),
            ContentBlock::ImageGeneration { image, .. } => {
                // Still generating: nothing to show yet.
                if let Some(image) = image {
                    blocks.push(image_block(image));
                }
            }
            ContentBlock::ToolUse {
                tool_use_id,
                tool_name,
                input_preview,
                status,
                ..
            } => blocks.push(MessageBlock::ToolUse {
                tool_use_id: tool_use_id.clone(),
                tool_name: tool_name.clone(),
                input_preview: input_preview
                    .as_deref()
                    .map(|input| budget.take(preview(input))),
                status: status.clone(),
            }),
            ContentBlock::ToolResult {
                tool_use_id,
                output_preview,
                is_error,
                images,
                exit_code,
                ..
            } => {
                blocks.push(MessageBlock::ToolResult {
                    tool_use_id: tool_use_id.clone(),
                    output_preview: output_preview
                        .as_deref()
                        .map(|output| budget.take(preview(output))),
                    is_error: *is_error,
                    exit_code: *exit_code,
                });
                blocks.extend(images.iter().map(image_block));
            }
            ContentBlock::TurnError { message } => blocks.push(MessageBlock::Error {
                message: budget.take(message),
            }),
        }
    }
    let joined = texts.join("\n\n");
    let (text, _, text_cut) = cut_for_json(&joined, MAX_MESSAGE_TEXT_BYTES);
    ConversationMessage {
        id: turn.id.clone(),
        role: match turn.role {
            TurnRole::User => MessageRole::User,
            TurnRole::Assistant => MessageRole::Assistant,
            TurnRole::System => MessageRole::System,
        },
        timestamp: turn.timestamp.timestamp_millis(),
        completed_at: turn.completed_at.map(|at| at.timestamp_millis()),
        model: turn.model.clone(),
        usage: turn.usage.as_ref().map(|usage| TokenUsage {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cache_creation_tokens: usage.cache_creation_input_tokens,
            cache_read_tokens: usage.cache_read_input_tokens,
        }),
        duration_ms: turn.duration_ms,
        text: text.to_owned(),
        blocks,
        // CCR(M1-2): the contract's marker for a message cut to the budget.
        truncated: budget.cut || text_cut,
    }
}

// ---------------------------------------------------------------------------
// create
// ---------------------------------------------------------------------------

/// The conversation's stored selection for `model` and `mode`, when either is
/// given: what `resolve_connect_selection` hands the first connection.
fn launch_selection(model: Option<String>, mode: Option<String>) -> Option<ConversationSelection> {
    let model = model.filter(|model| !model.trim().is_empty());
    let mode = mode.filter(|mode| !mode.trim().is_empty());
    if model.is_none() && mode.is_none() {
        return None;
    }
    let mut config_values = BTreeMap::new();
    if let Some(model) = model {
        config_values.insert(MODEL_CONFIG_ID.to_owned(), model);
    }
    Some(ConversationSelection {
        mode_id: mode,
        composer_mode_id: None,
        picked_mode: None,
        config_values,
        unchosen: BTreeMap::new(),
    })
}

/// The writes of `conversations/create`, in order: the row, its locked title,
/// its selection, its origin row; then the sidebar's upsert.
async fn create_conversation(
    services: &HostServices,
    folder_id: i32,
    agent: AgentType,
    params: CreateConversationParams,
    instance: &InstanceId,
) -> ExtResult<i32> {
    let conn = &services.db.conn;
    let title = params
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned);
    let picked = match source_for(services, folder_id, agent).await {
        Start::On(picked) => Some(picked),
        // The first prompt looks again, and says why.
        Start::Later { .. } | Start::Not { .. } => None,
    };
    // The origin goes in with the row: `conversation.created` is projected
    // asynchronously and may read the row before the origin row below is
    // written (CCR W1-1). That row stays, for the gateway's own lookups.
    let id = create_conversation_core_on(
        conn,
        folder_id,
        agent,
        picked.as_ref().map(|picked| &picked.instance),
        title.clone(),
        Some(codeg_extension::hooks::Origin::Extension {
            instance: instance.clone(),
        }),
    )
    .await
    .map_err(app_failure)?;
    if let Some(picked) = &picked {
        conversation_source_service::set_reason(conn, id, Some(&picked.reason))
            .await
            .map_err(db_failure)?;
    }
    if title.is_some() {
        conversation_service::lock_title(conn, id)
            .await
            .map_err(db_failure)?;
    }
    if let Some(selection) = launch_selection(params.model, params.mode) {
        conversation_service::set_selector_state(conn, id, &selection)
            .await
            .map_err(db_failure)?;
    }
    extension_conversation_origin::ActiveModel {
        conversation_id: Set(id),
        instance_id: Set(instance.to_string()),
        created_at: Set(chrono::Utc::now()),
    }
    .insert(conn)
    .await
    .map_err(db_failure)?;
    emit_conversation_upsert(&services.emitter, conn, id).await;
    Ok(id)
}

/// The source a conversation of an extension starts on: by the rules for work
/// nobody watches.
async fn source_for(services: &HostServices, folder_id: i32, agent: AgentType) -> Start {
    let request = PickRequest {
        kind: agent,
        folder_id: Some(folder_id),
        for_whom: PickFor::Background,
        fixed: None,
    };
    start::start(&services.db, &services.data_dir, request).await
}

// ---------------------------------------------------------------------------
// sendPrompt
// ---------------------------------------------------------------------------

/// The `owner_window_label` of connections `instance`'s prompts start.
fn owner_label(instance: &InstanceId) -> String {
    format!("{OWNER_LABEL_PREFIX}{instance}")
}

/// What starting a connection for a conversation needs (deltas D3).
#[derive(Debug, Clone)]
struct LaunchRequest {
    conversation_id: i32,
    folder_id: i32,
    agent: AgentType,
    /// The conversation's folder: the agent's working directory.
    working_dir: String,
    /// The agent's session to resume, once the conversation has one.
    external_id: Option<String>,
    /// `ext:<instance>` (deltas D3).
    owner: String,
    instance: InstanceId,
}

fn launch_request(
    summary: &DbConversationSummary,
    folder_path: &str,
    instance: &InstanceId,
) -> LaunchRequest {
    LaunchRequest {
        conversation_id: summary.id,
        folder_id: summary.folder_id,
        agent: summary.agent_type,
        working_dir: folder_path.to_owned(),
        external_id: summary.external_id.clone(),
        owner: owner_label(instance),
        instance: instance.clone(),
    }
}

/// The prompt's blocks: the text first, then the attachments in order.
fn prompt_blocks(
    text: &str,
    attachments: Vec<SendPromptAttachment>,
    folder: &Path,
) -> ExtResult<Vec<PromptInputBlock>> {
    let mut blocks = Vec::with_capacity(attachments.len() + 1);
    if !text.trim().is_empty() {
        blocks.push(PromptInputBlock::Text {
            text: text.to_owned(),
        });
    }
    for attachment in attachments {
        blocks.push(match attachment {
            SendPromptAttachment::Image { mime_type, data } => PromptInputBlock::Image {
                data,
                mime_type,
                uri: None,
            },
            SendPromptAttachment::File { path } => file_link(&path, folder)?,
            SendPromptAttachment::Text { name, text } => PromptInputBlock::Resource {
                uri: name,
                mime_type: None,
                text: Some(text),
                blob: None,
            },
        });
    }
    if blocks.is_empty() {
        return Err(ExtError::invalid_params(
            "the prompt is empty: give it text or an attachment",
        ));
    }
    Ok(blocks)
}

/// A file attachment as a `file://` link the agent reads itself; a relative
/// path is taken from the conversation's folder.
fn file_link(path: &str, folder: &Path) -> ExtResult<PromptInputBlock> {
    let given = Path::new(path);
    let absolute: PathBuf = if given.is_absolute() {
        given.to_path_buf()
    } else {
        folder.join(given)
    };
    let uri = url::Url::from_file_path(&absolute)
        .map_err(|_| ExtError::invalid_params(format!("not a usable file path: {path:?}")))?;
    let name = absolute
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_owned());
    Ok(PromptInputBlock::ResourceLink {
        uri: uri.to_string(),
        name,
        mime_type: None,
        description: None,
    })
}

/// `unavailable` once `activation` is no longer the published one: nothing
/// more is started or sent for it.
fn ensure_current(gate: &RevocationGate, activation: &ActivationRef) -> ExtResult<()> {
    if gate.is_valid(activation) {
        Ok(())
    } else {
        Err(ExtError::unavailable(format!(
            "extension {} was disabled or updated: activation {} was revoked",
            activation.instance, activation.activation
        )))
    }
}

/// A launch step's failure: the agent cannot run now (disabled in settings,
/// not installed, failed to start). The message is the step's own.
fn launch_error(error: AcpError) -> ExtError {
    ExtError::unavailable(error.to_string())
}

/// The source of a conversation that never ran. The one it was created on may
/// be gone or used up since: it is picked again, unless the user chose it.
async fn first_source(
    services: &HostServices,
    launch: &LaunchRequest,
    on: AgentInstanceId,
) -> ExtResult<AgentInstanceId> {
    let conn = &services.db.conn;
    let id = launch.conversation_id;
    let source = conversation_source_service::get(conn, id)
        .await
        .map_err(db_failure)?;
    let reason = source.and_then(|row| conversation_source_service::reason_of(&row));
    if reason.is_some_and(|reason| reason.by_hand()) {
        return Ok(on);
    }
    let picked = match source_for(services, launch.folder_id, launch.agent).await {
        Start::On(picked) => picked,
        Start::Later { why, .. } | Start::Not { why } => return Err(ExtError::unavailable(why)),
    };
    if picked.instance != on {
        conversation_service::set_first_instance(conn, id, &picked.instance)
            .await
            .map_err(db_failure)?;
    }
    conversation_source_service::set_reason(conn, id, Some(&picked.reason))
        .await
        .map_err(db_failure)?;
    emit_conversation_upsert(&services.emitter, conn, id).await;
    Ok(picked.instance)
}

/// Starts a connection for `launch` the way the session page's connect does,
/// minus its window (deltas D3): the conversation's instance and its launch →
/// installed check → spawn with the conversation's stored selection.
/// `session.open.before` runs inside the spawn (`LaunchPurpose::Session`). `note_owner_prompt` is not called: no
/// window owns this connection.
async fn open_connection(services: &HostServices, launch: &LaunchRequest) -> ExtResult<String> {
    let open = before_open(&services.connections, launch.conversation_id, &launch.owner).await;
    if let Some(connection_id) = open.map_err(|e| launch_error(e.into()))? {
        return Ok(connection_id);
    }
    let mut instance =
        instance_of_conversation(&services.db.conn, launch.conversation_id, launch.agent)
            .await
            .map_err(launch_error)?;
    if launch.external_id.is_none() {
        instance = first_source(services, launch, instance).await?;
    }
    let resolved = resolve_for_spawn(
        &services.db,
        &instance,
        launch.external_id.as_deref(),
        &services.data_dir,
    )
    .await
    .map_err(launch_error)?;
    verify_agent_installed(launch.agent)
        .await
        .map_err(launch_error)?;
    tracing::info!(
        target: "codeg_lib::extensions::gateway",
        ext_id = %launch.instance,
        conversation_id = launch.conversation_id,
        agent = %launch.agent.as_wire(),
        "[extensions] starting an agent connection for an extension's prompt"
    );
    spawn_with_conversation_selection(
        &services.connections,
        &services.db.conn,
        instance,
        Some(launch.working_dir.clone()),
        launch.external_id.clone(),
        resolved,
        launch.owner.clone(),
        services.emitter.clone(),
        Some(launch.conversation_id),
        None,
        BTreeMap::new(),
    )
    .await
    .map_err(launch_error)
}

/// The live connection bound to `conversation_id`: linked to it by a prompt
/// (`conversation_id`), or opened for it and not prompted yet
/// (`selection_conversation_id`, which `spawn_with_conversation_selection`
/// binds before it returns; the first prompt links the row only later). The
/// second kind is what a `sendPrompt` waiting on [`launch_lock`] must see, or
/// it would start a second agent for the row.
async fn find_bound_connection(
    manager: &ConnectionManager,
    conversation_id: i32,
) -> Option<String> {
    if let Some(conn_id) = manager
        .find_connection_by_conversation_id(conversation_id)
        .await
    {
        return Some(conn_id);
    }
    // Scanned again with both fields in one read: the first prompt may link
    // the row between the lookup above and this read.
    for info in manager.list_connections().await {
        let Some(state) = manager.get_state(&info.id).await else {
            continue;
        };
        let bound = {
            let state = state.read().await;
            !state.selection_finalized
                && state.conversation_id.or(state.selection_conversation_id)
                    == Some(conversation_id)
        };
        if bound {
            return Some(info.id);
        }
    }
    None
}

/// The lock that serializes finding or starting `conversation_id`'s
/// connection ([`LAUNCH_LOCKS`]).
fn launch_lock(conversation_id: i32) -> Arc<tokio::sync::Mutex<()>> {
    let mut locks = LAUNCH_LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(lock) = locks.get(&conversation_id).and_then(Weak::upgrade) {
        return lock;
    }
    locks.retain(|_, lock| lock.strong_count() > 0);
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    locks.insert(conversation_id, Arc::downgrade(&lock));
    lock
}

/// The detached half of `conversations/sendPrompt`: find or start the
/// connection, then send. Runs on its own task, so a dropped request never
/// leaves a connection half-started or a prompt half-sent.
async fn deliver_prompt(
    services: &HostServices,
    gate: &RevocationGate,
    activation: &ActivationRef,
    launch: LaunchRequest,
    blocks: Vec<PromptInputBlock>,
    message_id: String,
) -> ExtResult<SendPromptResult> {
    let manager = &services.connections;
    let conn_id = {
        // Held across the lookup and the start: a second send for the same
        // conversation waits here, then finds the connection this one started.
        let launch_lock = launch_lock(launch.conversation_id);
        let _starting = launch_lock.lock().await;
        match find_bound_connection(manager, launch.conversation_id).await {
            Some(conn_id) => conn_id,
            None => {
                ensure_current(gate, activation)?;
                open_connection(services, &launch).await?
            }
        }
    };
    // Checked, not committed: the send awaits, and a gate effect cannot.
    ensure_current(gate, activation)?;
    let outcome = manager
        .send_prompt_linked_with_message_id(
            &services.db,
            &conn_id,
            blocks,
            Some(launch.folder_id),
            Some(launch.conversation_id),
            None,
            Some(message_id.clone()),
            PromptSource::extension(launch.instance.clone()),
        )
        .await;
    send_result(outcome, message_id)
}

fn turn_running() -> ExtError {
    ExtError::invalid_state(
        "a turn is already running in this conversation: wait for turn.completed",
    )
}

/// The manager's answer as the method's result.
fn send_result(
    outcome: Result<PromptSendOutcome, AcpError>,
    message_id: String,
) -> ExtResult<SendPromptResult> {
    match outcome {
        Ok(PromptSendOutcome::Admitted { .. }) => Ok(SendPromptResult::Sent {
            message_id: Some(message_id),
        }),
        Ok(PromptSendOutcome::Denied(denial)) => Ok(SendPromptResult::Denied {
            reason: denial.reason,
            extension: denial.extension,
        }),
        // A rerouted prompt is one a turn took the connection from; the
        // handle it comes with is for the composer's queue and is dropped.
        Ok(PromptSendOutcome::Rerouted(_)) | Err(AcpError::TurnInProgress) => Err(turn_running()),
        // Never sent as a "Continue".
        Ok(PromptSendOutcome::AlreadyContinued) => {
            Err(ExtError::invalid_state(AcpError::AlreadyContinued.to_string()))
        }
        Err(error @ (AcpError::ConnectionNotFound(_) | AcpError::ProcessExited)) => Err(
            ExtError::unavailable(format!("the agent's connection is gone: {error}")),
        ),
        Err(error @ AcpError::ConversationMoved { .. }) => {
            Err(ExtError::invalid_state(error.to_string()))
        }
        Err(error) => Err(ExtError::internal(format!(
            "sending the prompt failed: {error}"
        ))),
    }
}

/// A host task's result; a task that panicked or was aborted is `internal`.
fn joined<T>(result: Result<ExtResult<T>, tokio::task::JoinError>) -> ExtResult<T> {
    result.map_err(|error| {
        tracing::warn!(
            target: "codeg_lib::extensions::gateway",
            "[extensions] a conversations host task failed: {error}"
        );
        ExtError::internal(format!("the host task failed: {error}"))
    })?
}

// ---------------------------------------------------------------------------
// cancel
// ---------------------------------------------------------------------------

/// Cancels the running turn of the conversation's connection; `false` when
/// there is none (no connection, an idle one, or one that just went away).
async fn cancel_turn(services: &HostServices, conversation_id: i32) -> ExtResult<bool> {
    let manager = &services.connections;
    let Some(conn_id) = find_bound_connection(manager, conversation_id).await else {
        return Ok(false);
    };
    let Some(state) = manager.get_state(&conn_id).await else {
        return Ok(false);
    };
    let running = state.read().await.turn_in_flight;
    if !running {
        return Ok(false);
    }
    match manager.cancel(&services.db.conn, &conn_id).await {
        Ok(()) => Ok(true),
        Err(AcpError::ConnectionNotFound(_) | AcpError::ProcessExited) => Ok(false),
        Err(error) => Err(ExtError::internal(format!(
            "cancelling the turn failed: {error}"
        ))),
    }
}

// ---------------------------------------------------------------------------
// permissions/respond
// ---------------------------------------------------------------------------

/// The connection with the pending permission request `request_id` on
/// screen, and the options it offers. With a conversation, only that
/// conversation's connection is looked at; without, every connection, and an
/// id pending on more than one (ACP request ids are per connection) is
/// refused as ambiguous.
async fn find_pending_request(
    manager: &ConnectionManager,
    conversation_id: Option<i32>,
    request_id: &str,
) -> ExtResult<(String, Vec<PermissionOptionInfo>)> {
    let candidates: Vec<String> = match conversation_id {
        Some(id) => manager
            .find_connection_by_conversation_id(id)
            .await
            .into_iter()
            .collect(),
        None => manager
            .list_connections()
            .await
            .into_iter()
            .map(|info| info.id)
            .collect(),
    };
    let mut found: Vec<(String, Vec<PermissionOptionInfo>)> = Vec::new();
    for conn_id in candidates {
        let Some(state) = manager.get_state(&conn_id).await else {
            continue;
        };
        // Read and released before anything else awaits: the connection's
        // loop needs this lock to settle the answer.
        let offered = {
            let state = state.read().await;
            state
                .pending_permission
                .as_ref()
                .filter(|pending| pending.request_id == request_id)
                .map(|pending| pending.options.clone())
        };
        if let Some(offered) = offered {
            found.push((conn_id, offered));
        }
    }
    if found.len() > 1 {
        return Err(ExtError::invalid_params(format!(
            "permission request {request_id} is pending in more than one conversation: \
             pass conversationId"
        )));
    }
    found.pop().ok_or_else(|| request_not_found(request_id))
}

/// The offered options extensions can pick: those of the four ACP kinds.
fn extension_options(offered: &[PermissionOptionInfo]) -> Vec<PermissionOption> {
    offered
        .iter()
        .filter_map(|option| {
            PermissionOptionKind::from_acp(&option.kind).map(|kind| PermissionOption {
                option_id: option.option_id.clone(),
                name: option.name.clone(),
                kind,
            })
        })
        .collect()
}

fn decision_name(decision: PermissionDecision) -> &'static str {
    decision
        .option_kind()
        .map_or("ask", PermissionOptionKind::as_str)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use codeg_extension::gate::ExpectedActivation;
    use codeg_extension::hooks::Origin;
    use codeg_extension::testing::instance;
    use codeg_extension::{Capability, ExtErrorCode};
    use tokio::sync::broadcast::error::TryRecvError;
    use tokio::sync::mpsc::Receiver;

    use super::*;
    use crate::acp::connection::ConnectionCommand;
    use crate::acp::pending_permission::PendingPermissionState;
    use crate::db::test_helpers::{seed_conversation, seed_folder};
    use crate::extensions::gateway::testkit::{fixture, GatewayFixture};
    use crate::web::event_bridge::CONVERSATION_CHANGED_EVENT;

    const EXT: &str = "acme.board";

    fn activate(fx: &GatewayFixture) -> ActivationRef {
        fx.activate(
            EXT,
            &[
                Capability::ConversationsRead,
                Capability::ConversationsWrite,
                Capability::PermissionsRespond,
            ],
        )
    }

    fn code_of<T: std::fmt::Debug>(result: ExtResult<T>) -> ExtErrorCode {
        result.expect_err("the call should fail").code
    }

    /// A live test connection (its command receiver returned; the test must
    /// keep it) bound to `conversation_id`.
    async fn live_connection(
        fx: &GatewayFixture,
        conn_id: &str,
        conversation_id: i32,
        working_dir: Option<PathBuf>,
    ) -> Receiver<ConnectionCommand> {
        let manager = &fx.state.connection_manager;
        let rx = manager
            .insert_test_connection_live(
                conn_id,
                AgentType::ClaudeCode,
                working_dir,
                fx.state.emitter.clone(),
            )
            .await;
        let state = manager
            .get_state(conn_id)
            .await
            .expect("the test connection");
        state.write().await.conversation_id = Some(conversation_id);
        rx
    }

    fn option(option_id: &str, kind: &str) -> PermissionOptionInfo {
        PermissionOptionInfo {
            option_id: option_id.to_owned(),
            name: option_id.to_owned(),
            kind: kind.to_owned(),
            meta: None,
        }
    }

    /// Puts permission request `request_id` on `conn_id`'s screen.
    async fn put_pending(
        fx: &GatewayFixture,
        conn_id: &str,
        request_id: &str,
        options: Vec<PermissionOptionInfo>,
    ) {
        let state = fx
            .state
            .connection_manager
            .get_state(conn_id)
            .await
            .expect("the test connection");
        state.write().await.pending_permission = Some(PendingPermissionState {
            request_id: request_id.to_owned(),
            tool_call_id: "tool-1".to_owned(),
            tool_call: serde_json::json!({ "toolCallId": "tool-1", "kind": "execute" }),
            options,
            created_at: chrono::Utc::now(),
            queued: 0,
        });
    }

    async fn pending_request_id(fx: &GatewayFixture, conn_id: &str) -> Option<String> {
        let state = fx
            .state
            .connection_manager
            .get_state(conn_id)
            .await
            .expect("the test connection");
        let state = state.read().await;
        state
            .pending_permission
            .as_ref()
            .map(|pending| pending.request_id.clone())
    }

    fn standard_options() -> Vec<PermissionOptionInfo> {
        vec![
            option("o-allow", "allow_once"),
            option("o-always", "allow_always"),
            option("o-reject", "reject_once"),
        ]
    }

    /// Plays the connection's loop for permission answers: settles the next
    /// `RespondPermission` commands with `settlements`, in order, and returns
    /// what each carried (request id, option id, origin).
    fn answer_permissions(
        mut rx: Receiver<ConnectionCommand>,
        settlements: Vec<PermissionSettlement>,
    ) -> tokio::task::JoinHandle<Vec<(String, String, PermissionAnswerOrigin)>> {
        tokio::spawn(async move {
            let mut answers = Vec::new();
            for settlement in settlements {
                loop {
                    match rx.recv().await {
                        Some(ConnectionCommand::RespondPermission {
                            request_id,
                            option_id,
                            origin,
                            reply,
                        }) => {
                            let _ = reply.send(settlement);
                            answers.push((request_id, option_id, origin));
                            break;
                        }
                        Some(_) => continue,
                        None => panic!("the connection closed before an answer arrived"),
                    }
                }
            }
            answers
        })
    }

    fn turn(index: usize, role: TurnRole, blocks: Vec<ContentBlock>) -> MessageTurn {
        let timestamp = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(
            1_700_000_000_000 + index as i64,
        )
        .expect("a timestamp");
        MessageTurn {
            id: format!("turn-{index}"),
            role,
            blocks,
            timestamp,
            usage: None,
            duration_ms: None,
            model: None,
            completed_at: None,
            agent_message_id: None,
            send_id: None,
            extension_appended: Vec::new(),
        }
    }

    fn text_turn(index: usize) -> MessageTurn {
        let role = if index.is_multiple_of(2) {
            TurnRole::User
        } else {
            TurnRole::Assistant
        };
        turn(
            index,
            role,
            vec![ContentBlock::Text {
                text: format!("message {index:03}"),
            }],
        )
    }

    #[test]
    fn methods_conversations_page_limit_and_ids() {
        assert_eq!(page_limit(None), 50);
        assert_eq!(page_limit(Some(0)), 1);
        assert_eq!(page_limit(Some(120)), 120);
        assert_eq!(page_limit(Some(500)), 200);
        assert_eq!(parse_id("id", "42").expect("an id"), 42);
        for bad in ["", "0", "-1", "+4", "4a", " 4", "99999999999"] {
            assert!(parse_id("id", bad).is_err(), "{bad:?} must be refused");
        }
        assert_eq!(
            decode_list_cursor(&encode_list_cursor(-5, 7)).expect("a cursor"),
            (-5, 7)
        );
        assert_eq!(
            decode_messages_cursor(&encode_messages_cursor(70)).expect("a cursor"),
            70
        );
        // A cursor of one method is not one of the other.
        assert!(decode_messages_cursor(&encode_list_cursor(1, 2)).is_err());
        assert!(decode_list_cursor(&encode_messages_cursor(3)).is_err());
    }

    #[tokio::test]
    async fn methods_conversations_list_pages_with_opaque_cursor() {
        let fx = fixture().await;
        let db = &fx.state.db;
        let folder = seed_folder(db, "/tmp/ext-m1-list").await;
        let other = seed_folder(db, "/tmp/ext-m1-list-other").await;
        let mut seeded = HashSet::new();
        for _ in 0..120 {
            seeded.insert(seed_conversation(db, folder, AgentType::ClaudeCode).await);
        }
        let elsewhere = seed_conversation(db, other, AgentType::Codex).await;
        let activation = activate(&fx);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);

        let mut seen: Vec<Conversation> = Vec::new();
        let mut cursor: Option<String> = None;
        let mut pages = 0;
        loop {
            let page = list(
                &cx,
                ListConversationsParams {
                    folder_id: Some(folder.to_string()),
                    limit: Some(50),
                    cursor: cursor.take(),
                },
            )
            .await
            .expect("a page");
            pages += 1;
            assert!(page.conversations.len() <= 50);
            seen.extend(page.conversations);
            match page.next_cursor {
                Some(next) => {
                    assert!(
                        next.parse::<i64>().is_err(),
                        "the cursor is opaque, not an id"
                    );
                    cursor = Some(next);
                }
                None => break,
            }
            assert!(pages < 10, "the pages never end");
        }
        assert_eq!(pages, 3);
        let ids: Vec<i32> = seen
            .iter()
            .map(|conversation| conversation.id.parse().expect("a decimal id"))
            .collect();
        assert_eq!(ids.len(), 120);
        assert_eq!(ids.iter().copied().collect::<HashSet<_>>(), seeded);
        for (pair, id_pair) in seen.windows(2).zip(ids.windows(2)) {
            assert!(
                (pair[0].updated_at, id_pair[0]) > (pair[1].updated_at, id_pair[1]),
                "newest first, then by id"
            );
        }
        assert!(seen
            .iter()
            .all(|conversation| conversation.folder_id == folder.to_string()));

        // Every folder, and a limit above the maximum is cut, not refused.
        let all = list(
            &cx,
            ListConversationsParams {
                folder_id: None,
                limit: Some(500),
                cursor: None,
            },
        )
        .await
        .expect("all conversations");
        assert_eq!(all.conversations.len(), 121);
        assert!(all.next_cursor.is_none());
        assert!(all
            .conversations
            .iter()
            .any(|conversation| conversation.id == elsewhere.to_string()));

        assert_eq!(
            code_of(
                list(
                    &cx,
                    ListConversationsParams {
                        cursor: Some("not a cursor".to_owned()),
                        ..Default::default()
                    },
                )
                .await
            ),
            ExtErrorCode::InvalidParams
        );
        assert_eq!(
            code_of(
                list(
                    &cx,
                    ListConversationsParams {
                        folder_id: Some("424242".to_owned()),
                        ..Default::default()
                    },
                )
                .await
            ),
            ExtErrorCode::NotFound
        );
    }

    #[tokio::test]
    async fn methods_conversations_list_has_no_side_effects() {
        let fx = fixture().await;
        let db = &fx.state.db;
        let folder = seed_folder(db, "/tmp/ext-m1-quiet").await;
        let id = seed_conversation(db, folder, AgentType::Codex).await;
        let activation = activate(&fx);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);

        let before = conversation::Entity::find()
            .all(&db.conn)
            .await
            .expect("the rows");
        let mut events = fx.state.event_broadcaster.subscribe();

        let page = list(&cx, ListConversationsParams::default())
            .await
            .expect("a page");
        assert_eq!(page.conversations.len(), 1);
        get(&cx, GetConversationParams { id: id.to_string() })
            .await
            .expect("the conversation");
        messages(
            &cx,
            ListMessagesParams {
                id: id.to_string(),
                limit: None,
                cursor: None,
            },
        )
        .await
        .expect("its messages");

        // No sidebar upsert, no title sync, no IM edit: nothing was broadcast
        // and no row changed.
        assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));
        let after = conversation::Entity::find()
            .all(&db.conn)
            .await
            .expect("the rows");
        assert_eq!(before, after);
    }

    #[tokio::test]
    async fn methods_conversations_get_unknown_is_not_found() {
        let fx = fixture().await;
        let db = &fx.state.db;
        let folder = seed_folder(db, "/tmp/ext-m1-get").await;
        let id = seed_conversation(db, folder, AgentType::ClaudeCode).await;
        let activation = activate(&fx);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);

        assert_eq!(
            code_of(
                get(
                    &cx,
                    GetConversationParams {
                        id: "424242".to_owned()
                    }
                )
                .await
            ),
            ExtErrorCode::NotFound
        );
        assert_eq!(
            code_of(
                get(
                    &cx,
                    GetConversationParams {
                        id: "abc".to_owned()
                    }
                )
                .await
            ),
            ExtErrorCode::InvalidParams
        );

        let found = get(&cx, GetConversationParams { id: id.to_string() })
            .await
            .expect("the conversation");
        assert_eq!(found.id, id.to_string());
        assert_eq!(found.folder_id, folder.to_string());
        assert_eq!(found.agent, "claude_code");
        assert_eq!(found.kind, ConversationKind::Regular);
        assert_eq!(found.parent_id, None);
    }

    #[test]
    fn methods_conversations_parsed_histories_expire_and_keep_the_recent() {
        let mut cache = ParsedHistories::default();
        let start = Instant::now();
        let turns = |n: usize| Arc::new((0..n).map(text_turn).collect::<Vec<_>>());

        cache.put(1, start, turns(3));
        let hit = cache.get(1, start + Duration::from_secs(1)).expect("fresh");
        assert_eq!(hit.len(), 3);
        // Past the TTL the parse is not reused.
        assert!(cache.get(1, start + PARSED_HISTORY_TTL).is_none());
        // A new parse replaces the conversation's old one.
        cache.put(1, start + PARSED_HISTORY_TTL, turns(5));
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(
            cache
                .get(1, start + PARSED_HISTORY_TTL)
                .expect("the new parse")
                .len(),
            5
        );
        // A parse that started before the kept one, finishing late, is not
        // kept over it.
        cache.put(1, start + Duration::from_secs(1), turns(4));
        assert_eq!(
            cache
                .get(1, start + PARSED_HISTORY_TTL)
                .expect("still the newer parse")
                .len(),
            5
        );

        // Least recently used go first: reading 1 keeps it over 2.
        let now = start + PARSED_HISTORY_TTL;
        for id in 2..=PARSED_HISTORY_CACHE_LEN as i32 {
            cache.put(id, now, turns(1));
        }
        assert!(cache.get(1, now).is_some());
        cache.put(100, now, turns(1));
        assert_eq!(cache.entries.len(), PARSED_HISTORY_CACHE_LEN);
        assert!(cache.get(1, now).is_some());
        assert!(cache.get(2, now).is_none());
        assert!(cache.get(100, now).is_some());
    }

    #[tokio::test]
    async fn methods_conversations_messages_reads_turns_read_only() {
        let fx = fixture().await;
        let db = &fx.state.db;
        let folder = seed_folder(db, "/tmp/ext-m1-messages").await;
        let id = seed_conversation(db, folder, AgentType::ClaudeCode).await;
        let activation = activate(&fx);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);

        // Through the handler: a conversation that has not started has no
        // transcript, hence no messages and nothing older.
        let empty = messages(
            &cx,
            ListMessagesParams {
                id: id.to_string(),
                limit: Some(10),
                cursor: None,
            },
        )
        .await
        .expect("an empty page");
        assert!(empty.messages.is_empty());
        assert!(empty.next_cursor.is_none());
        assert_eq!(
            code_of(
                messages(
                    &cx,
                    ListMessagesParams {
                        id: "424242".to_owned(),
                        limit: None,
                        cursor: None,
                    },
                )
                .await
            ),
            ExtErrorCode::NotFound
        );
        assert_eq!(
            code_of(
                messages(
                    &cx,
                    ListMessagesParams {
                        id: id.to_string(),
                        limit: None,
                        cursor: Some(encode_list_cursor(1, 1)),
                    },
                )
                .await
            ),
            ExtErrorCode::InvalidParams
        );

        // The page math over a history page: the newest `limit` turns,
        // oldest first, and a cursor to the turn before them.
        let turns: Vec<MessageTurn> = (0..120).map(text_turn).collect();
        let page = message_page(&turns, 0, 50, MESSAGES_BUDGET_BYTES);
        assert_eq!(page.messages.len(), 50);
        assert_eq!(page.messages[0].id, "turn-70");
        assert_eq!(page.messages[49].id, "turn-119");
        assert_eq!(page.messages[0].role, MessageRole::User);
        assert_eq!(page.messages[0].text, "message 070");
        let cursor = page.next_cursor.expect("older messages");
        assert_eq!(decode_messages_cursor(&cursor).expect("a cursor"), 70);

        // A history page that starts further in keeps its offset.
        let tail = message_page(&turns[100..], 100, 50, MESSAGES_BUDGET_BYTES);
        assert_eq!(tail.messages.len(), 20);
        assert_eq!(
            decode_messages_cursor(&tail.next_cursor.expect("older messages")).expect("a cursor"),
            100
        );
        // The very first page has nothing before it.
        let first = message_page(&turns[..10], 0, 50, MESSAGES_BUDGET_BYTES);
        assert_eq!(first.messages.len(), 10);
        assert!(first.next_cursor.is_none());

        // The size budget: fewer messages, never none, the cursor right after.
        let ten: Vec<MessageTurn> = (0..10).map(text_turn).collect();
        let one = serde_json::to_vec(&to_message(&ten[9]))
            .expect("serialize")
            .len();
        let tight = message_page(&ten, 0, 50, 2 * (one + 1));
        assert_eq!(tight.messages.len(), 2);
        assert_eq!(tight.messages[1].id, "turn-9");
        assert_eq!(
            decode_messages_cursor(&tight.next_cursor.expect("older messages")).expect("a cursor"),
            8
        );
        let starved = message_page(&ten, 0, 50, 1);
        assert_eq!(starved.messages.len(), 1);

        // Tool previews are cut to 16 KB; images carry no bytes.
        let long = "x".repeat(MAX_MESSAGE_PREVIEW_BYTES + 4000);
        let tools = turn(
            0,
            TurnRole::Assistant,
            vec![
                ContentBlock::ToolUse {
                    tool_use_id: Some("t1".to_owned()),
                    tool_name: "Bash".to_owned(),
                    input_preview: Some(long.clone()),
                    status: Some("completed".to_owned()),
                    meta: None,
                },
                ContentBlock::ToolResult {
                    tool_use_id: Some("t1".to_owned()),
                    output_preview: Some(long),
                    is_error: false,
                    agent_stats: None,
                    images: vec![ImageData {
                        data: "QUJD".to_owned(),
                        mime_type: "image/png".to_owned(),
                        uri: None,
                    }],
                    exit_code: Some(0),
                },
                ContentBlock::Image {
                    data: "QUJD".to_owned(),
                    mime_type: "image/jpeg".to_owned(),
                    uri: Some("file:///tmp/a.jpg".to_owned()),
                },
            ],
        );
        let message = to_message(&tools);
        assert_eq!(message.text, "");
        match &message.blocks[0] {
            MessageBlock::ToolUse { input_preview, .. } => assert_eq!(
                input_preview.as_deref().map(str::len),
                Some(MAX_MESSAGE_PREVIEW_BYTES)
            ),
            other => panic!("expected a tool use, got {other:?}"),
        }
        match &message.blocks[1] {
            MessageBlock::ToolResult {
                output_preview,
                exit_code,
                ..
            } => {
                assert_eq!(
                    output_preview.as_deref().map(str::len),
                    Some(MAX_MESSAGE_PREVIEW_BYTES)
                );
                assert_eq!(*exit_code, Some(0));
            }
            other => panic!("expected a tool result, got {other:?}"),
        }
        assert_eq!(
            message.blocks[2],
            MessageBlock::Image {
                mime_type: "image/png".to_owned(),
                uri: None,
            }
        );
        assert_eq!(
            message.blocks[3],
            MessageBlock::Image {
                mime_type: "image/jpeg".to_owned(),
                uri: Some("file:///tmp/a.jpg".to_owned()),
            }
        );
        let wire = serde_json::to_string(&message).expect("serialize");
        assert!(!wire.contains("QUJD"), "no image bytes on the wire");
        // The 16 KB preview cut is the documented one, not `truncated`.
        assert!(!message.truncated);

        // A message's text is cut to 1 MB on a character boundary and says
        // so; the blocks share one budget, the joined text has its own.
        let huge = "看".repeat(MAX_MESSAGE_TEXT_BYTES / 3 + 10);
        let big = turn(
            1,
            TurnRole::Assistant,
            vec![
                ContentBlock::Text { text: huge.clone() },
                ContentBlock::Thinking { text: huge },
                ContentBlock::Image {
                    data: "QUJD".to_owned(),
                    mime_type: "image/png".to_owned(),
                    uri: Some("data:image/png;base64,QUJD".to_owned()),
                },
            ],
        );
        let message = to_message(&big);
        assert!(message.truncated);
        assert!(message.text.len() <= MAX_MESSAGE_TEXT_BYTES);
        assert_eq!(message.text.len() % 3, 0, "cut on a character boundary");
        let block_text: usize = message
            .blocks
            .iter()
            .map(|block| match block {
                MessageBlock::Text { text } | MessageBlock::Thinking { text } => text.len(),
                _ => 0,
            })
            .sum();
        assert!(block_text <= MAX_MESSAGE_TEXT_BYTES);
        assert_eq!(
            message.blocks[2],
            MessageBlock::Image {
                mime_type: "image/png".to_owned(),
                uri: None,
            },
            "a data: URI is the image's bytes"
        );
        let wire = serde_json::to_vec(&message).expect("serialize");
        assert!(wire.len() < MAX_MESSAGE_BYTES);
        assert!(!to_message(&text_turn(3)).truncated);

        // What a new session was told ahead of a message isn't the user's, be it
        // a text of its own or the beginning of the message's.
        let told = "This conversation continues from an earlier session (with Codex). …\n\n\
                    User: fix the build\n\n[end of the earlier conversation]";
        let own = |text: &str| ContentBlock::Text { text: text.into() };
        for blocks in [
            vec![own(told), own("and the tests")],
            vec![own(&format!("{told}\n\nand the tests"))],
        ] {
            let message = to_message(&turn(0, TurnRole::User, blocks));
            assert_eq!(message.text, "and the tests");
            let text = "and the tests".to_owned();
            assert_eq!(message.blocks, vec![MessageBlock::Text { text }]);
        }
        let quoted = to_message(&turn(1, TurnRole::Assistant, vec![own(told)]));
        assert_eq!(quoted.text, told, "the agent's own words stay");

        // The budget counts JSON-escaped bytes: ANSI escapes take six each.
        let ansi = "\u{1b}".repeat(MAX_MESSAGE_TEXT_BYTES);
        let escaped = to_message(&turn(
            2,
            TurnRole::Assistant,
            vec![ContentBlock::Text { text: ansi }],
        ));
        assert!(escaped.truncated);
        assert_eq!(escaped.text.len(), MAX_MESSAGE_TEXT_BYTES / 6);
        let wire = serde_json::to_vec(&escaped).expect("serialize");
        assert!(wire.len() < 2 * MAX_MESSAGE_TEXT_BYTES + 4096);

        // A lone message still over the page budget loses its last blocks.
        let crowded = turn(
            3,
            TurnRole::Assistant,
            (0..200)
                .map(|n| ContentBlock::ToolUse {
                    tool_use_id: Some(format!("call-{n}")),
                    tool_name: "Bash".to_owned(),
                    input_preview: None,
                    status: None,
                    meta: None,
                })
                .collect(),
        );
        let whole = json_size(&to_message(&crowded));
        let fitted = message_page(std::slice::from_ref(&crowded), 0, 50, whole / 2);
        assert_eq!(fitted.messages.len(), 1);
        assert!(fitted.messages[0].truncated);
        assert!(fitted.messages[0].blocks.len() < 200);
        assert!(json_size(&fitted.messages[0]) < whole / 2);
    }

    #[test]
    fn methods_conversations_launch_lock_is_per_conversation() {
        let first = launch_lock(910_001);
        assert!(Arc::ptr_eq(&first, &launch_lock(910_001)));
        assert!(!Arc::ptr_eq(&first, &launch_lock(910_002)));
        let held = first.try_lock().expect("free");
        assert!(launch_lock(910_001).try_lock().is_err(), "one lock per id");
        drop(held);
        let weak = Arc::downgrade(&first);
        drop(first);
        let _other = launch_lock(910_003);
        assert!(weak.upgrade().is_none());
        assert!(!LAUNCH_LOCKS
            .lock()
            .expect("the lock map")
            .get(&910_001)
            .is_some_and(|lock| lock.strong_count() > 0));
    }

    #[tokio::test]
    async fn methods_conversations_create_records_extension_origin() {
        let fx = fixture().await;
        let db = &fx.state.db;
        let folder = seed_folder(db, "/tmp/ext-m1-create").await;
        let activation = activate(&fx);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        let mut events = fx.state.event_broadcaster.subscribe();

        let created = create(
            &cx,
            CreateConversationParams {
                folder_id: folder.to_string(),
                agent: "claude_code".to_owned(),
                model: Some("opus".to_owned()),
                mode: Some("plan".to_owned()),
                title: Some("  Board sync  ".to_owned()),
            },
        )
        .await
        .expect("created");
        let id: i32 = created.id.parse().expect("a decimal id");

        let origin = extension_conversation_origin::Entity::find_by_id(id)
            .one(&db.conn)
            .await
            .expect("the query")
            .expect("an origin row");
        assert_eq!(origin.instance_id, "acme.board");

        let row = conversation::Entity::find_by_id(id)
            .one(&db.conn)
            .await
            .expect("the query")
            .expect("the conversation row");
        assert_eq!(row.folder_id, folder);
        assert_eq!(row.title.as_deref(), Some("Board sync"));
        assert!(row.title_locked);
        let selection = ConversationSelection::parse(row.selector_state.as_deref())
            .expect("a stored selection");
        assert_eq!(selection.mode_id.as_deref(), Some("plan"));
        assert_eq!(
            selection
                .config_values
                .get(MODEL_CONFIG_ID)
                .map(String::as_str),
            Some("opus")
        );

        // Nothing to run on yet: that is said when a prompt is sent.
        assert_eq!(row.agent_instance, None);

        // The sidebar heard of it.
        let event = events.try_recv().expect("an upsert");
        assert_eq!(event.channel, CONVERSATION_CHANGED_EVENT);

        // Without a title or a selection: nothing locked, nothing stored.
        let plain = create(
            &cx,
            CreateConversationParams {
                folder_id: folder.to_string(),
                agent: "codex".to_owned(),
                model: None,
                mode: None,
                title: None,
            },
        )
        .await
        .expect("created");
        let plain_id: i32 = plain.id.parse().expect("a decimal id");
        let plain_row = conversation::Entity::find_by_id(plain_id)
            .one(&db.conn)
            .await
            .expect("the query")
            .expect("the conversation row");
        assert!(!plain_row.title_locked);
        assert_eq!(plain_row.selector_state, None);
        assert!(extension_conversation_origin::Entity::find_by_id(plain_id)
            .one(&db.conn)
            .await
            .expect("the query")
            .is_some());

        assert_eq!(
            code_of(
                create(
                    &cx,
                    CreateConversationParams {
                        folder_id: "424242".to_owned(),
                        agent: "claude_code".to_owned(),
                        model: None,
                        mode: None,
                        title: None,
                    },
                )
                .await
            ),
            ExtErrorCode::NotFound
        );
        assert_eq!(
            code_of(
                create(
                    &cx,
                    CreateConversationParams {
                        folder_id: folder.to_string(),
                        agent: "no_such_agent".to_owned(),
                        model: None,
                        mode: None,
                        title: None,
                    },
                )
                .await
            ),
            ExtErrorCode::InvalidParams
        );
    }

    /// A conversation is made on a picked source; one that never ran moves on
    /// when that one can't be used any more, unless the user chose it.
    #[tokio::test]
    async fn methods_conversations_start_on_a_picked_source() {
        use codeg_acp::sources::testing;
        use codeg_protocol::agent::PickReason;

        let fx = fixture().await;
        let db = &fx.state.db;
        let folder = seed_folder(db, "/tmp/ext-source").await;
        let services = Arc::clone(&fx.gateway.deps().services);
        let work = testing::add(db, AgentType::Codex, "work").await;
        let spare = testing::add(db, AgentType::Codex, "spare").await;
        let activation = activate(&fx);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        let params = CreateConversationParams {
            folder_id: folder.to_string(),
            agent: "codex".to_owned(),
            model: None,
            mode: None,
            title: None,
        };
        let created = create(&cx, params).await.expect("created");
        let id: i32 = created.id.parse().expect("a decimal id");
        let summary = conversation_service::get_by_id(&db.conn, id).await.unwrap();
        assert_eq!(summary.agent_instance.as_ref(), Some(&work));
        let launch = launch_request(&summary, "/tmp/ext-source", &instance(EXT));

        testing::turn_off(db, &work).await;
        let on = first_source(&services, &launch, work.clone()).await.unwrap();
        assert_eq!(on, spare);
        let summary = conversation_service::get_by_id(&db.conn, id).await.unwrap();
        assert_eq!(summary.agent_instance.as_ref(), Some(&spare));

        testing::turn_off(db, &spare).await;
        let none = first_source(&services, &launch, spare.clone()).await;
        assert_eq!(code_of(none), ExtErrorCode::Unavailable);
        conversation_source_service::set_reason(&db.conn, id, Some(&PickReason::ByHand))
            .await
            .unwrap();
        let on = first_source(&services, &launch, spare.clone()).await.unwrap();
        assert_eq!(on, spare);
    }

    #[tokio::test]
    async fn methods_conversations_send_prompt_composes_the_launch_path() {
        let fx = fixture().await;
        let db = &fx.state.db;
        let work = fx.data_dir.path().join("work");
        std::fs::create_dir_all(&work).expect("the folder");
        let work_path = work.to_string_lossy().into_owned();
        let folder = seed_folder(db, &work_path).await;
        let id = seed_conversation(db, folder, AgentType::ClaudeCode).await;
        let unstarted = seed_conversation(db, folder, AgentType::ClaudeCode).await;
        let mut rx = live_connection(&fx, "ext-conn", id, Some(work.clone())).await;
        let activation = activate(&fx);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);

        // What a new connection would be started with (deltas D3).
        let summary = conversation_service::get_by_id(&db.conn, unstarted)
            .await
            .expect("the summary");
        let launch = launch_request(&summary, &work_path, &instance(EXT));
        assert_eq!(launch.owner, "ext:acme.board");
        assert_eq!(
            owner_label(&instance("dev:acme.board")),
            "ext:dev:acme.board"
        );
        assert_eq!(launch.conversation_id, unstarted);
        assert_eq!(launch.folder_id, folder);
        assert_eq!(launch.agent, AgentType::ClaudeCode);
        assert_eq!(launch.working_dir, work_path);
        assert_eq!(launch.external_id, None);

        // The bound connection is reused; the prompt carries the extension's
        // origin and the returned message id.
        let sent = send_prompt(
            &cx,
            SendPromptParams {
                id: id.to_string(),
                text: "hello".to_owned(),
                attachments: vec![
                    SendPromptAttachment::Text {
                        name: "note.md".to_owned(),
                        text: "body".to_owned(),
                    },
                    SendPromptAttachment::File {
                        path: "src/lib.rs".to_owned(),
                    },
                ],
            },
        )
        .await
        .expect("sent");
        let message_id = match sent {
            SendPromptResult::Sent {
                message_id: Some(message_id),
            } => message_id,
            other => panic!("expected a sent prompt with a message id, got {other:?}"),
        };
        let Ok(ConnectionCommand::Prompt {
            blocks,
            user_message,
            origin,
            ..
        }) = rx.try_recv()
        else {
            panic!("expected the prompt on the bound connection");
        };
        assert_eq!(
            blocks[0],
            PromptInputBlock::Text {
                text: "hello".to_owned()
            }
        );
        assert_eq!(
            blocks[1],
            PromptInputBlock::Resource {
                uri: "note.md".to_owned(),
                mime_type: None,
                text: Some("body".to_owned()),
                blob: None,
            }
        );
        match &blocks[2] {
            PromptInputBlock::ResourceLink { uri, name, .. } => {
                assert!(uri.starts_with("file://"), "{uri}");
                assert!(uri.ends_with("/work/src/lib.rs"), "{uri}");
                assert_eq!(name, "lib.rs");
            }
            other => panic!("expected a resource link, got {other:?}"),
        }
        assert_eq!(
            user_message.map(|(echo_id, _)| echo_id),
            Some(message_id.clone())
        );
        assert_eq!(
            origin,
            Some(Origin::Extension {
                instance: instance(EXT)
            })
        );
        assert_eq!(
            fx.state.connection_manager.list_connections().await.len(),
            1,
            "no second connection"
        );

        // The turn is running now: another prompt is refused, not queued.
        assert_eq!(
            code_of(
                send_prompt(
                    &cx,
                    SendPromptParams {
                        id: id.to_string(),
                        text: "again".to_owned(),
                        attachments: Vec::new(),
                    },
                )
                .await
            ),
            ExtErrorCode::InvalidState
        );
        // An empty prompt and an unknown conversation.
        assert_eq!(
            code_of(
                send_prompt(
                    &cx,
                    SendPromptParams {
                        id: unstarted.to_string(),
                        text: "  ".to_owned(),
                        attachments: Vec::new(),
                    },
                )
                .await
            ),
            ExtErrorCode::InvalidParams
        );
        assert_eq!(
            code_of(
                send_prompt(
                    &cx,
                    SendPromptParams {
                        id: "424242".to_owned(),
                        text: "hi".to_owned(),
                        attachments: Vec::new(),
                    },
                )
                .await
            ),
            ExtErrorCode::NotFound
        );

        // Revoked: nothing is started for a conversation without a
        // connection (the launch steps are never reached).
        let _ = fx
            .gateway
            .deps()
            .gate
            .revoke(&activation.instance, &ExpectedActivation::Current);
        assert_eq!(
            code_of(
                send_prompt(
                    &cx,
                    SendPromptParams {
                        id: unstarted.to_string(),
                        text: "start".to_owned(),
                        attachments: Vec::new(),
                    },
                )
                .await
            ),
            ExtErrorCode::Unavailable
        );
        assert_eq!(
            fx.state.connection_manager.list_connections().await.len(),
            1
        );
    }

    #[test]
    fn methods_conversations_send_prompt_maps_the_outcome() {
        let sent = send_result(
            Ok(PromptSendOutcome::Admitted {
                conversation_id: Some(4),
            }),
            "ext-1".to_owned(),
        )
        .expect("sent");
        assert_eq!(
            sent,
            SendPromptResult::Sent {
                message_id: Some("ext-1".to_owned())
            }
        );
        assert_eq!(
            code_of(send_result(Err(AcpError::TurnInProgress), "m".to_owned())),
            ExtErrorCode::InvalidState
        );
        assert_eq!(
            code_of(send_result(
                Ok(PromptSendOutcome::AlreadyContinued),
                "m".to_owned()
            )),
            ExtErrorCode::InvalidState
        );
        assert_eq!(
            code_of(send_result(Err(AcpError::ProcessExited), "m".to_owned())),
            ExtErrorCode::Unavailable
        );
        assert_eq!(
            code_of(send_result(
                Err(AcpError::ConnectionNotFound("c".to_owned())),
                "m".to_owned()
            )),
            ExtErrorCode::Unavailable
        );
        assert_eq!(
            code_of(send_result(Err(AcpError::protocol("boom")), "m".to_owned())),
            ExtErrorCode::InternalError
        );
        assert_eq!(
            code_of::<()>(Err(launch_error(AcpError::SdkNotInstalled(
                "Claude Code is not installed".to_owned()
            )))),
            ExtErrorCode::Unavailable
        );
    }

    #[tokio::test]
    async fn methods_conversations_cancel_cancels_the_running_turn() {
        let fx = fixture().await;
        let db = &fx.state.db;
        let folder = seed_folder(db, "/tmp/ext-m1-cancel").await;
        let id = seed_conversation(db, folder, AgentType::ClaudeCode).await;
        let idle_elsewhere = seed_conversation(db, folder, AgentType::ClaudeCode).await;
        let mut rx = live_connection(&fx, "cancel-conn", id, None).await;
        let activation = activate(&fx);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);

        // Idle: nothing to cancel, nothing sent.
        let idle = cancel(&cx, CancelConversationParams { id: id.to_string() })
            .await
            .expect("answered");
        assert!(!idle.cancelled);
        assert!(rx.try_recv().is_err());

        // No connection at all.
        let none = cancel(
            &cx,
            CancelConversationParams {
                id: idle_elsewhere.to_string(),
            },
        )
        .await
        .expect("answered");
        assert!(!none.cancelled);

        // Running: the connection gets the cancel.
        let state = fx
            .state
            .connection_manager
            .get_state("cancel-conn")
            .await
            .expect("the test connection");
        state.write().await.turn_in_flight = true;
        let running = cancel(&cx, CancelConversationParams { id: id.to_string() })
            .await
            .expect("answered");
        assert!(running.cancelled);
        assert!(matches!(rx.try_recv(), Ok(ConnectionCommand::Cancel)));

        assert_eq!(
            code_of(
                cancel(
                    &cx,
                    CancelConversationParams {
                        id: "424242".to_owned()
                    }
                )
                .await
            ),
            ExtErrorCode::NotFound
        );
    }

    #[tokio::test]
    async fn methods_permissions_respond_uses_extension_origin() {
        let fx = fixture().await;
        let db = &fx.state.db;
        let folder = seed_folder(db, "/tmp/ext-m1-permission").await;
        let id = seed_conversation(db, folder, AgentType::ClaudeCode).await;
        let rx = live_connection(&fx, "perm-conn", id, None).await;
        put_pending(&fx, "perm-conn", "r-1", standard_options()).await;
        let activation = activate(&fx);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        let answers = answer_permissions(
            rx,
            vec![PermissionSettlement::Settled, PermissionSettlement::Settled],
        );

        // With the conversation, `once` and `always` told apart.
        let once = respond_permission(
            &cx,
            RespondPermissionParams {
                request_id: "r-1".to_owned(),
                conversation_id: Some(id.to_string()),
                decision: PermissionDecision::AllowOnce,
                reason: None,
            },
        )
        .await
        .expect("settled");
        assert_eq!(once.option_id, "o-allow");
        // Without: found by searching the connections.
        let always = respond_permission(
            &cx,
            RespondPermissionParams {
                request_id: "r-1".to_owned(),
                conversation_id: None,
                decision: PermissionDecision::AllowAlways,
                reason: None,
            },
        )
        .await
        .expect("settled");
        assert_eq!(always.option_id, "o-always");

        let answers = answers.await.expect("the fake loop");
        let origin = PermissionAnswerOrigin::Extension {
            instance: instance(EXT),
        };
        assert_eq!(
            answers,
            vec![
                ("r-1".to_owned(), "o-allow".to_owned(), origin.clone()),
                ("r-1".to_owned(), "o-always".to_owned(), origin),
            ]
        );
    }

    #[tokio::test]
    async fn methods_permissions_respond_refused_when_auto_answer_off() {
        let fx = fixture().await;
        let db = &fx.state.db;
        let folder = seed_folder(db, "/tmp/ext-m1-auto-off").await;
        let id = seed_conversation(db, folder, AgentType::ClaudeCode).await;
        let rx = live_connection(&fx, "off-conn", id, None).await;
        put_pending(&fx, "off-conn", "r-7", standard_options()).await;
        let activation = activate(&fx);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        // The settle path (X1's `check_extension_answer`) refuses it.
        let answers = answer_permissions(
            rx,
            vec![PermissionSettlement::InvalidState {
                reason: "acme.board does not answer permissions automatically".to_owned(),
            }],
        );

        let error = respond_permission(
            &cx,
            RespondPermissionParams {
                request_id: "r-7".to_owned(),
                conversation_id: Some(id.to_string()),
                decision: PermissionDecision::RejectOnce,
                reason: Some("no".to_owned()),
            },
        )
        .await
        .expect_err("refused");
        assert_eq!(error.code, ExtErrorCode::InvalidState);
        assert!(error.message.contains("automatically"), "{}", error.message);
        let answers = answers.await.expect("the fake loop");
        assert_eq!(answers.len(), 1);
        // Nothing settled: the card is still up.
        assert_eq!(
            pending_request_id(&fx, "off-conn").await.as_deref(),
            Some("r-7")
        );
    }

    #[tokio::test]
    async fn methods_permissions_respond_cannot_allow_while_chain_runs_or_marked() {
        let fx = fixture().await;
        let db = &fx.state.db;
        let folder = seed_folder(db, "/tmp/ext-m1-cannot-allow").await;
        let id = seed_conversation(db, folder, AgentType::ClaudeCode).await;
        let other = seed_conversation(db, folder, AgentType::ClaudeCode).await;
        let rx = live_connection(&fx, "chain-conn", id, None).await;
        let mut rx_other = live_connection(&fx, "ambiguous-conn", other, None).await;
        put_pending(&fx, "chain-conn", "r-2", standard_options()).await;
        put_pending(
            &fx,
            "ambiguous-conn",
            "r-3",
            vec![
                option("a-1", "allow_once"),
                option("a-2", "allow_once"),
                option("x-1", "reject_once"),
            ],
        )
        .await;
        let activation = activate(&fx);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);

        let respond = |request_id: &str, conversation: i32, decision| RespondPermissionParams {
            request_id: request_id.to_owned(),
            conversation_id: Some(conversation.to_string()),
            decision,
            reason: None,
        };

        // Refused before anything reaches a connection: `ask`, an unknown
        // request, a decision with no single option.
        assert_eq!(
            code_of(respond_permission(&cx, respond("r-2", id, PermissionDecision::Ask)).await),
            ExtErrorCode::InvalidParams
        );
        assert_eq!(
            code_of(
                respond_permission(&cx, respond("r-404", id, PermissionDecision::RejectOnce)).await
            ),
            ExtErrorCode::NotFound
        );
        assert_eq!(
            code_of(
                respond_permission(&cx, respond("r-3", other, PermissionDecision::AllowOnce)).await
            ),
            ExtErrorCode::InvalidState
        );
        assert_eq!(
            code_of(
                respond_permission(&cx, respond("r-3", other, PermissionDecision::RejectAlways))
                    .await
            ),
            ExtErrorCode::InvalidState
        );
        assert!(rx_other.try_recv().is_err(), "nothing was answered");

        // The settle path refuses the allow (the chain still runs, or the
        // request is marked "cannot allow") and takes the reject.
        let answers = answer_permissions(
            rx,
            vec![
                PermissionSettlement::InvalidState {
                    reason: "an extension chain is still deciding this request".to_owned(),
                },
                PermissionSettlement::Settled,
            ],
        );
        assert_eq!(
            code_of(
                respond_permission(&cx, respond("r-2", id, PermissionDecision::AllowOnce)).await
            ),
            ExtErrorCode::InvalidState
        );
        let rejected = respond_permission(&cx, respond("r-2", id, PermissionDecision::RejectOnce))
            .await
            .expect("the reject settles");
        assert_eq!(rejected.option_id, "o-reject");
        let answers = answers.await.expect("the fake loop");
        let options: Vec<&str> = answers
            .iter()
            .map(|(_, option_id, _)| option_id.as_str())
            .collect();
        assert_eq!(options, vec!["o-allow", "o-reject"]);

        // The same request id pending on two connections, no conversation
        // given: ambiguous.
        put_pending(&fx, "ambiguous-conn", "r-2", standard_options()).await;
        let _rx_third = live_connection(&fx, "third-conn", other, None).await;
        put_pending(&fx, "third-conn", "r-2", standard_options()).await;
        assert_eq!(
            code_of(
                respond_permission(
                    &cx,
                    RespondPermissionParams {
                        request_id: "r-2".to_owned(),
                        conversation_id: None,
                        decision: PermissionDecision::RejectOnce,
                        reason: None,
                    },
                )
                .await
            ),
            ExtErrorCode::InvalidParams
        );
    }
}
