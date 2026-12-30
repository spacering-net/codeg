//! What a fork does with the moves of its conversation.
//!
//! A conversation that went from one agent or account to another is read by
//! its committed move rows (`codeg_history::segments`). A fork makes two of it:
//! the conversation goes on in the session the fork opened, its sibling keeps
//! the one that was forked. They have the same past, so the sibling gets a copy
//! of the rows, and the last row of each names its own session
//! ([`copy_moves_for_fork`](crate::moves::copy_moves_for_fork)).
//!
//! A conversation that came back to an agent shows that agent's session only
//! after the item `to_start` names. A fork copies the session from its
//! beginning, in order, and gives the copies ids of their own: [`CameBack`]
//! finds the copy of that item, at the same place and with the same words.
//!
//! An agent that rewinds into a new session (Pi) makes such a copy too, and the
//! conversation goes on in it with the rows it has.

use std::mem::{discriminant, Discriminant};

use chrono::Utc;
use codeg_history::segments::{
    boundary_of, label_of, segment_label, segments_of, within_session, Segment, SegmentStore,
};
use codeg_protocol::agent::{Item, ItemBody, ItemId, UserBlock};
use sea_orm::{
    ActiveValue::Set, ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder,
};

use crate::acp::delegation::instances::conversation_instance;
use crate::acp::error::AcpError;
use crate::acp::session_state::Transcript;
use crate::db::entities::conversation;
use crate::db::entities::conversation_instance_move::{self, Column, MoveStatus};
use crate::models::agent::AgentType;
use crate::parsers::{build_agent_parser, ParseError};

type MoveRow = conversation_instance_move::Model;

/// Why a conversation that came back to an agent isn't forked.
const PLACE_UNKNOWN: &str = "This conversation came back to this agent, and the place where it did \
                             isn't found in the agent's history: it can't be forked";

/// The moves `conversation_id` made, in order.
async fn committed(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Vec<MoveRow>, DbErr> {
    conversation_instance_move::Entity::find()
        .filter(Column::ConversationId.eq(conversation_id))
        .filter(Column::Status.eq(MoveStatus::Committed))
        .order_by_asc(Column::Seq)
        .all(conn)
        .await
}

/// The one of `moves` that opened the session the conversation is in.
fn opened_by(moves: &[MoveRow]) -> Option<&MoveRow> {
    moves.iter().rev().find(|row| {
        boundary_of(row, &mut true).is_some_and(|boundary| boundary.method.opens_segment())
    })
}

/// A conversation that came back to an agent, and where in the agent's
/// session it did.
pub(super) struct CameBack {
    /// The move that says so.
    row_id: i32,
    kind: AgentType,
    store: SegmentStore,
    /// The last item from before it did, as its move names it.
    pub start: ItemId,
    /// Where that item is among those of the session no other item holds.
    index: usize,
    said: Said,
}

/// What an item and its copy have in common: its kind, and its words.
type Said = (Discriminant<ItemBody>, String);

impl CameBack {
    /// `None`: `conversation_id` shows the session it is in from its
    /// beginning, so a fork has nothing to look for.
    pub async fn of(
        conn: &DatabaseConnection,
        conversation_id: i32,
    ) -> Result<Option<Self>, AcpError> {
        let failed = |error: DbErr| AcpError::protocol(error.to_string());
        let moves = committed(conn, conversation_id).await.map_err(failed)?;
        let opened = opened_by(&moves).and_then(|row| Some((row.id, row.to_start.as_deref()?)));
        let Some((row_id, start)) = opened else {
            return Ok(None);
        };
        let start = ItemId::from(start);
        let row = conversation::Entity::find_by_id(conversation_id)
            .one(conn)
            .await
            .map_err(failed)?;
        let Some((row, kind)) = row.and_then(|row| {
            let kind = AgentType::from_wire(&row.agent_type)?;
            Some((row, kind))
        }) else {
            return Ok(None);
        };
        let instance = conversation_instance(kind, row.agent_instance.as_deref());
        let Some(Segment {
            store: Some(store),
            external_id: Some(session),
            ..
        }) = segments_of(instance, row.external_id, &moves).pop()
        else {
            return Err(AcpError::protocol(PLACE_UNKNOWN));
        };
        let items = items_of(kind, &store, &session).await?;
        let index = items
            .iter()
            .position(|item| within_session(&item.id) == within_session(&start))
            .ok_or_else(|| AcpError::protocol(PLACE_UNKNOWN))?;
        let said = said(&items[index]);
        Ok(Some(Self {
            row_id,
            kind,
            store,
            start,
            index,
            said,
        }))
    }

    /// The copy of `start` in the session `fork`, in the segment `start` is
    /// named in.
    pub async fn start_in(&self, fork: &str) -> Result<String, AcpError> {
        let items = items_of(self.kind, &self.store, fork).await?;
        let copy = items
            .get(self.index)
            .filter(|item| said(item) == self.said)
            .ok_or_else(|| AcpError::protocol(PLACE_UNKNOWN))?;
        let label = label_of(&self.start);
        Ok(format!("{label}:{}", within_session(&copy.id)))
    }

    /// The conversation goes on in the session `copy`, which a rewind opened:
    /// its move names `start` as that one does.
    pub async fn goes_on_in(&self, conn: &DatabaseConnection, copy: &str) -> Result<(), AcpError> {
        let start = self.start_in(copy).await?;
        conversation_instance_move::Entity::update_many()
            .set(conversation_instance_move::ActiveModel {
                to_start: Set(Some(start)),
                ..Default::default()
            })
            .filter(Column::Id.eq(self.row_id))
            .exec(conn)
            .await
            .map_err(|error| AcpError::protocol(error.to_string()))?;
        Ok(())
    }
}

/// The items of the session `external_id` that no other item holds, oldest
/// first. A copy of a session may lack what a sub-agent did in it.
async fn items_of(
    kind: AgentType,
    store: &SegmentStore,
    external_id: &str,
) -> Result<Vec<Item>, AcpError> {
    let env = store.to_agent_env();
    let session = external_id.to_owned();
    let read = tokio::task::spawn_blocking(move || -> Result<Vec<Item>, ParseError> {
        let events = build_agent_parser(kind, &env).read_events(&session, &segment_label(None))?;
        let now = Utc::now();
        let mut transcript = Transcript::new();
        for (seq, event) in (1u64..).zip(&events) {
            transcript.apply_event(seq, event, now);
        }
        let own = transcript.items().filter(|item| item.parent_id.is_none());
        Ok(own.cloned().collect())
    });
    match read.await {
        Ok(Ok(items)) => Ok(items),
        Ok(Err(error)) => Err(AcpError::protocol(format!(
            "The agent's history of the session {external_id} can't be read: {error}"
        ))),
        Err(error) => Err(AcpError::protocol(error.to_string())),
    }
}

fn said(item: &Item) -> Said {
    let words = match &item.body {
        ItemBody::UserMessage { content, .. } => {
            let texts = content.iter().filter_map(|block| match block {
                UserBlock::Text { text } => Some(text.as_str()),
                _ => None,
            });
            texts.collect::<Vec<_>>().join("\n")
        }
        ItemBody::AssistantText { text }
        | ItemBody::Reasoning { text }
        | ItemBody::Plan { text }
        | ItemBody::Notice { text, .. } => text.clone(),
        ItemBody::ToolCall(call) => {
            let input = call.input.as_ref().map(ToString::to_string);
            format!("{} {}", call.name, input.unwrap_or_default())
        }
        _ => String::new(),
    };
    (discriminant(&item.body), words)
}

#[cfg(test)]
mod tests;
