//! The search over what conversations say: what keeps its store
//! (`conversation_search_service`) in step with the agents' transcripts, and
//! what finds a message in the transcript that is shown.
//!
//! A message is kept under its item's id in the conversation's history. A live
//! connection's items may go by others, so nothing about where a message
//! stands is kept: [`locate`] looks in the transcript the client shows.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::acp::manager::ConnectionManager;
use crate::acp::InternalEventBus;
use crate::app_error::AppCommandError;
use crate::commands::history_transcript::conversation_transcript;
use crate::commands::transcript::shell;
use crate::db::service::conversation_search_service as store;
use crate::db::AppDatabase;
use crate::models::conversation_search::{ConversationFindMatch, ConversationPlace};
use crate::web::event_bridge::EventEmitter;

mod indexer;
mod lock;
mod matches;
mod messages;
mod place;
mod queue;
mod rewound;
mod turn_ends;

pub(crate) use rewound::Shown;

/// What reads the conversations: those whose turn ended in this process, and,
/// in the one process that holds `<db>.search.lock`, all that are due.
pub struct Indexer {
    pub db: AppDatabase,
    pub manager: ConnectionManager,
    pub emitter: EventEmitter,
    pub bus: Arc<InternalEventBus>,
    pub data_dir: PathBuf,
}

/// Runs as long as the process does. Spawn once in each boot path.
#[codeg_macros::boxed_async]
pub async fn run(indexer: Indexer) {
    indexer::run(indexer).await;
}

/// Look for conversations that are due now, not at the next pass (the search
/// was turned on).
pub fn wake() {
    indexer::wake();
}

/// Where the kept message `match_id` stands in the transcript that is shown:
/// that of `connection_id`, or the conversation's history. `None` when it
/// isn't in it any more; the conversation is then due to be read again.
#[codeg_macros::boxed_async]
pub async fn locate(
    manager: &ConnectionManager,
    db: &AppDatabase,
    data_dir: &Path,
    conversation_id: i32,
    match_id: i64,
    connection_id: Option<String>,
) -> Result<Option<ConversationPlace>, AppCommandError> {
    // Read again since it was found, or the search was turned off.
    let Some(kept) = store::message(&db.conn, conversation_id, match_id).await? else {
        return Ok(None);
    };
    let place = match connection_id {
        Some(connection_id) => shell(manager, &connection_id)
            .await?
            .read_transcript(|transcript| place::place_of(transcript, &kept)),
        None => place::place_of(
            &conversation_transcript(db, data_dir, conversation_id).await?,
            &kept,
        ),
    };
    if place.is_none() {
        if let Err(error) = store::mark_stale(&db.conn, Some(conversation_id)).await {
            tracing::warn!(target: "codeg_lib::conversation_search",
                conversation_id,
                "a conversation that changed is not marked to be read again: {error}"
            );
        }
    }
    Ok(place)
}

/// The messages of the shown transcript that have `query`, oldest first. It is
/// read as it is now, whatever the search over all conversations keeps.
#[codeg_macros::boxed_async]
pub async fn find(
    manager: &ConnectionManager,
    db: &AppDatabase,
    data_dir: &Path,
    conversation_id: i32,
    query: &str,
    connection_id: Option<String>,
) -> Result<Vec<ConversationFindMatch>, AppCommandError> {
    let terms = store::terms(query);
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let messages = match connection_id {
        Some(connection_id) => shell(manager, &connection_id)
            .await?
            .read_transcript(matches::placed),
        None => matches::placed(&conversation_transcript(db, data_dir, conversation_id).await?),
    };
    Ok(matches::matches_in(messages, &terms))
}
