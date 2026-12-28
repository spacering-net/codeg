//! The live side of the stops, over the connection manager.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{
    AgentEvent, AgentInstanceId, CredentialBinding, DispatchOutcome, Failure, FailureClass, Item,
    ItemBody, SwitchOption, UserBlock, UserMessageSource,
};
use sea_orm::{DatabaseConnection, EntityTrait};

use super::acting::warn;
use super::continuation::{text, AttemptFacts};
use super::runtime::{LiveConversation, StopRuntime};
use crate::acp::agent_mentions;
use crate::acp::connection::hosted::{self, Hosted};
use crate::acp::connection::session_host::{self, SessionHost};
use crate::acp::dialect::{dialect_for, TurnFlag};
use crate::acp::manager::{ConnectionManager, LiveConnection};
use crate::acp::prompt_admission::{self, PromptSource};
use crate::acp::types::PromptSendOutcome;
use crate::cli_run::CLI_OWNER_LABEL;
use crate::db::entities::conversation;
use crate::db::service::conversation_source_service::NextSource;
use crate::db::AppDatabase;
use crate::driver::{Dispatch, TurnRef};
use crate::moves::without_handoff;
use crate::sources::another_agent::{self, Draft};
use crate::sources::model_match::ModelInUse;
use crate::sources::picker::ModelsThere;
use crate::sources::start;
use crate::sources::switch::{self, SwitchError, SwitchRequest, Switched};
use crate::usage_limits::{self, Exhaustion};
use crate::web::event_bridge::EventEmitter;

/// Who a conversation is opened for that nobody has open: no window, which
/// would take it along as it closes.
const OWNER: &str = "web";

/// How often, and how far apart, the native history is read for a prompt it
/// doesn't hold yet.
const HISTORY_READS: u32 = 5;
const HISTORY_READ_INTERVAL: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 300 });

/// Why a message an extension changed doesn't go to another agent.
const NOT_KEPT: &str = "the message isn't there any more as it was written, before an extension \
                        changed it: send it again by hand";

/// How often a change of agent that is under way is looked at.
const CHANGE_LOOK: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 50 });

pub(crate) struct LiveStops {
    manager: ConnectionManager,
    db: AppDatabase,
    data_dir: PathBuf,
    emitter: EventEmitter,
}

impl LiveStops {
    pub(crate) fn new(
        manager: ConnectionManager,
        db: AppDatabase,
        data_dir: PathBuf,
        emitter: EventEmitter,
    ) -> Self {
        Self {
            manager,
            db,
            data_dir,
            emitter,
        }
    }

    /// The connection of the conversation.
    async fn hosting(&self, conversation_id: i32) -> Option<(LiveConnection, Arc<SessionHost>)> {
        let live = self.manager.connection_of(conversation_id).await?;
        let host = session_host::of(&live.id)?;
        Some((live, host))
    }

    async fn row(&self, conversation_id: i32) -> Result<conversation::Model, String> {
        conversation::Entity::find_by_id(conversation_id)
            .one(&self.db.conn)
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "the conversation is gone".to_owned())
    }
}

#[async_trait]
impl StopRuntime for LiveStops {
    fn runs_on(&self, connection_id: &str) -> Option<AgentInstanceId> {
        Some(session_host::of(connection_id)?.launch().instance)
    }

    async fn conversation_on(&self, connection_id: &str) -> Option<LiveConversation> {
        let live = self.manager.live_connection(connection_id).await?;
        let host = session_host::of(connection_id)?;
        Some(live_conversation(&live, &host, live.conversation_id?))
    }

    async fn is_here(&self, conversation_id: i32, connection_id: &str) -> bool {
        let Some(host) = session_host::of(connection_id) else {
            return false;
        };
        if !host.arrives() {
            return true;
        }
        let Some(moves) = self.manager.moves() else {
            return false;
        };
        while moves.is_changing(conversation_id) {
            tokio::time::sleep(CHANGE_LOOK).await;
        }
        !host.arrives() && self.manager.live_connection(connection_id).await.is_some()
    }

    async fn live(&self, conversation_id: i32) -> Option<LiveConversation> {
        let (live, host) = self.hosting(conversation_id).await?;
        Some(live_conversation(&live, &host, conversation_id))
    }

    async fn model(&self, conversation_id: i32) -> ModelInUse {
        if let Some((_, host)) = self.hosting(conversation_id).await {
            return host.model_in_use();
        }
        ModelInUse {
            model_id: self.row(conversation_id).await.ok().and_then(|row| row.model),
            ..ModelInUse::default()
        }
    }

    fn models(&self, conversation_id: i32) -> Box<dyn ModelsThere> {
        Box::new(switch::models_there(&self.manager, conversation_id))
    }

    async fn background_tasks(&self, conversation_id: i32) -> Vec<String> {
        match self.hosting(conversation_id).await {
            Some((_, host)) => host.background_tasks(),
            None => Vec::new(),
        }
    }

    async fn attempt_facts(
        &self,
        conversation_id: i32,
        turn: &TurnRef,
        op_id: &str,
    ) -> AttemptFacts {
        let Some((live, host)) = self.hosting(conversation_id).await else {
            return AttemptFacts::default();
        };
        let input = host
            .shell()
            .last_dispatch()
            .filter(|dispatch| dispatch.op_id == op_id)
            .map(|dispatch| own_words(dispatch.input));
        let Some(hosted) = hosted::of(&live.id) else {
            let dialect = dialect_for(host.launch().instance.kind());
            return AttemptFacts {
                input,
                recorded: dialect.turn_flag(TurnFlag::KeepsFailedPrompt).then_some(true),
                unreadable_store: true,
                output: mirrored_output(&live).await,
            };
        };
        let (message, output) = came_of(&host, turn, op_id);
        let mut recorded = None;
        for read in 0..HISTORY_READS {
            if read > 0 {
                tokio::time::sleep(HISTORY_READ_INTERVAL).await;
            }
            recorded = is_recorded(&hosted, message.as_ref()).await;
            if recorded != Some(false) {
                break;
            }
        }
        AttemptFacts {
            input,
            recorded,
            unreadable_store: false,
            output,
        }
    }

    async fn worked(&self, conversation_id: i32, turn: &TurnRef, op_id: &str) -> bool {
        let Some((live, host)) = self.hosting(conversation_id).await else {
            return false;
        };
        if host.is_native() {
            let (message, output) = came_of(&host, turn, op_id);
            message.is_some() && output
        } else {
            mirrored_output(&live).await
        }
    }

    async fn interrupt(&self, conversation_id: i32) {
        if let Some((_, host)) = self.hosting(conversation_id).await {
            host.shell().interrupt().await;
        }
    }

    async fn confirm_limit(
        &self,
        binding: &CredentialBinding,
        provider: &str,
        model: Option<&str>,
    ) -> Exhaustion {
        let (db, emitter, dir) = (&self.db, &self.emitter, self.data_dir.as_path());
        usage_limits::confirm(db, emitter, dir, binding, provider, model).await
    }

    async fn options(
        &self,
        conversation_id: i32,
        targets: &[AgentInstanceId],
    ) -> Vec<SwitchOption> {
        switch::options(&self.manager, conversation_id, targets)
            .await
            .unwrap_or_else(|error| {
                warn(conversation_id, &error);
                Vec::new()
            })
    }

    async fn switch(&self, request: SwitchRequest) -> Result<Switched, SwitchError> {
        switch::switch(&self.manager, request).await
    }

    async fn carry_less(
        &self,
        conversation_id: i32,
        turn: Option<TurnRef>,
        first_message: Option<Vec<PromptInputBlock>>,
        failure: Option<Failure>,
        stop_background: bool,
    ) -> Result<Option<Switched>, SwitchError> {
        switch::carry_less(
            &self.manager,
            conversation_id,
            turn,
            first_message,
            failure,
            stop_background,
        )
        .await
    }

    async fn prompt(&self, conversation_id: i32, dispatch: Dispatch) -> DispatchOutcome {
        match self.hosting(conversation_id).await {
            Some((_, host)) => host.shell().dispatch_attempt(dispatch).await,
            None => DispatchOutcome::Rejected {
                failure: Failure::new(
                    FailureClass::Request,
                    "the conversation's connection ended",
                ),
            },
        }
    }

    async fn send(
        &self,
        conversation_id: i32,
        on: &AgentInstanceId,
        message: Vec<PromptInputBlock>,
    ) -> Result<(), String> {
        let folder_id = self.row(conversation_id).await?.folder_id;
        let connection_id = match self.manager.connection_of(conversation_id).await {
            Some(live) => live.id,
            None => {
                start::open_again(
                    &self.manager,
                    &self.db,
                    &self.data_dir,
                    conversation_id,
                    on,
                    OWNER,
                    self.emitter.clone(),
                    None,
                    BTreeMap::new(),
                )
                .await?
            }
        };
        self.manager
            .send_prompt_linked_with_message_id(
                &self.db,
                &connection_id,
                message,
                Some(folder_id),
                Some(conversation_id),
                None,
                None,
                PromptSource::user().going_on(),
            )
            .await
            .and_then(PromptSendOutcome::into_result)
            .map(drop)
            .map_err(|error| error.to_string())
    }

    async fn send_to_agent(
        &self,
        conversation_id: i32,
        mut to: NextSource,
        picked: Option<NextSource>,
        stop_background: bool,
        message: Vec<PromptInputBlock>,
    ) -> Result<(), String> {
        if let Some(moves) = self.manager.moves().filter(|_| stop_background) {
            to.stops_work = moves.at_work(conversation_id).await;
        }
        let message = as_written(&self.db.conn, conversation_id, message).await?;
        let draft = Draft::new(message, PromptSource::user().going_on());
        another_agent::send(&self.manager, conversation_id, draft, Some((to, picked)), None)
            .await
            .and_then(PromptSendOutcome::into_result)
            .map(drop)
            .map_err(|error| error.to_string())
    }
}

fn live_conversation(
    live: &LiveConnection,
    host: &SessionHost,
    conversation_id: i32,
) -> LiveConversation {
    let shell = Arc::clone(host.shell());
    let sink = shell.event_sink(&live.emitter);
    LiveConversation {
        conversation_id,
        on: host.launch().instance,
        turns: Arc::clone(shell.turns()),
        publish: Arc::new(move |event| {
            sink.emit(shell.current(), event);
        }),
        unattended: host.unattended() || has_no_card(&live.owner_window_label),
    }
}

/// `codeg-cli` shows permissions, questions and plans, but no card of a stop.
fn has_no_card(owner_window_label: &str) -> bool {
    owner_window_label == CLI_OWNER_LABEL
}

/// Whether an ACP agent did anything with its last prompt.
async fn mirrored_output(live: &LiveConnection) -> bool {
    let mirror = live.state.read().await.mirror.clone();
    mirror.is_some_and(|mirror| mirror.worked())
}

/// The message dispatched as `op_id` in `turn`, as the transcript shows it, and
/// whether the agent did anything since.
fn came_of(host: &SessionHost, turn: &TurnRef, op_id: &str) -> (Option<Item>, bool) {
    host.shell().read_transcript(|transcript| {
        let mut message = None;
        let mut output = false;
        for item in transcript.items() {
            if item.turn_id.as_ref() != Some(&turn.turn_id) {
                continue;
            }
            match &item.body {
                ItemBody::UserMessage { op_id: sent, .. } if sent.as_deref() == Some(op_id) => {
                    message = Some(item.clone());
                    output = false;
                }
                ItemBody::AssistantText { .. }
                | ItemBody::Reasoning { .. }
                | ItemBody::ToolCall(_)
                | ItemBody::Plan { .. }
                | ItemBody::Todo { .. }
                | ItemBody::ImageGeneration { .. }
                | ItemBody::Subagent { .. }
                | ItemBody::BackgroundTask { .. } => output = true,
                _ => {}
            }
        }
        (message, output)
    })
}

/// A message without the conversation so far that a new session was told ahead
/// of it.
fn own_words(mut input: Vec<PromptInputBlock>) -> Vec<PromptInputBlock> {
    if let Some(PromptInputBlock::Text { text }) = input.first_mut() {
        let own = without_handoff(text).to_owned();
        if own.is_empty() {
            input.remove(0);
        } else {
            *text = own;
        }
    }
    input
}

/// Whether `block` came with the text of its message.
fn is_attached(block: &PromptInputBlock) -> bool {
    !matches!(block, PromptInputBlock::Text { .. })
}

/// `message`, which was dispatched, as its sender wrote it: what the extensions
/// made of it and what Codeg added unseen was for the agent it went to. Where
/// that isn't known any more, the sender has to send it again.
async fn as_written(
    conn: &DatabaseConnection,
    conversation_id: i32,
    message: Vec<PromptInputBlock>,
) -> Result<Vec<PromptInputBlock>, String> {
    let rewritten = message.iter().find_map(|block| match block {
        PromptInputBlock::Text { text } => agent_mentions::send_ref_ids_in(text).pop(),
        _ => None,
    });
    let Some(send_id) = rewritten else {
        let own = message.into_iter().filter_map(|block| match block {
            PromptInputBlock::Text { text } if agent_mentions::contains_internal_frames(&text) => {
                let text = agent_mentions::strip_internal_frames(&text);
                (!text.trim().is_empty()).then_some(PromptInputBlock::Text { text })
            }
            block => Some(block),
        });
        return Ok(own.collect());
    };
    let kept = prompt_admission::load_prompt_rewrite(conn, conversation_id, &send_id)
        .await
        .unwrap_or_else(|error| {
            warn(conversation_id, &error);
            None
        })
        .ok_or(NOT_KEPT)?;
    let draft = kept.original_blocks.unwrap_or_else(|| text(&kept.original_text));
    let attached: Vec<_> = message.into_iter().filter(is_attached).collect();
    // The kept draft has no bytes of what came with it. An extension only takes
    // away from that: when all of it is there, each is in its place.
    if attached.len() != draft.iter().filter(|block| is_attached(block)).count() {
        return Err(NOT_KEPT.to_owned());
    }
    let mut attached = attached.into_iter();
    let own = draft.into_iter().filter_map(|block| match block {
        PromptInputBlock::Text { .. } => Some(block),
        _ => attached.next(),
    });
    Ok(own.collect())
}

/// Whether the native session's files hold `message`, the live item of a
/// prompt; `None` when they can't be read, or the agent never showed it.
async fn is_recorded(hosted: &Hosted, message: Option<&Item>) -> Option<bool> {
    let events = hosted
        .native_events()
        .await
        .filter(|events| !events.is_empty())?;
    let message = message?;
    let saved = |item: &Item| {
        if item.id == message.id {
            return true;
        }
        // The live item keeps the id it was sent under until the agent echoes
        // it: a message the conversation doesn't know, that says the same.
        user_text(item).is_some_and(|text| Some(text) == user_text(message))
            && hosted
                .shell()
                .read_transcript(|transcript| transcript.item(&item.id).is_none())
    };
    Some(events.iter().any(|event| {
        matches!(event, AgentEvent::ItemUpsert { item } if saved(item))
    }))
}

/// The text of a message a person sent.
fn user_text(item: &Item) -> Option<String> {
    let ItemBody::UserMessage {
        source, content, ..
    } = &item.body
    else {
        return None;
    };
    if *source == UserMessageSource::Agent {
        return None;
    }
    let texts: Vec<&str> = content
        .iter()
        .filter_map(|block| match block {
            UserBlock::Text { text } => Some(text.trim()),
            _ => None,
        })
        .collect();
    Some(texts.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::prompt_admission::PromptRewriteRecord;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
    use crate::models::agent::AgentType;
    use crate::moves::HANDOFF_FOOTER;

    #[test]
    fn a_run_of_the_cli_has_nobody_to_ask() {
        assert!(has_no_card(CLI_OWNER_LABEL));
        assert!(!has_no_card("main"));
        assert!(!has_no_card(OWNER));
    }

    /// What a new session was told of the conversation isn't told again to the
    /// next one as the user's.
    #[test]
    fn a_message_is_sent_again_without_the_handoff_before_it() {
        assert_eq!(own_words(text("fix it")), text("fix it"));
        let handoff = |message: &str| {
            let text = format!(
                "This conversation continues from an earlier session (another account). The \
                 conversation so far, for context:\n\n{HANDOFF_FOOTER}{message}"
            );
            vec![PromptInputBlock::Text { text }]
        };
        assert_eq!(own_words(handoff("\n\nfix it")), text("fix it"));
        let mut apart = handoff("");
        apart.extend(text("fix it"));
        assert_eq!(own_words(apart), text("fix it"));
    }

    #[tokio::test]
    async fn another_agent_is_asked_with_what_the_user_wrote() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/as-written").await;
        let id = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let image = |data: &str| PromptInputBlock::Image {
            data: data.to_owned(),
            mime_type: "image/png".to_owned(),
            uri: None,
        };
        let frame = |frame: Option<String>| text(&frame.expect("a frame"));
        let added = agent_mentions::render_extension_context_frame("acme.jira", "PROJ-1");
        let operation = agent_mentions::render_operation_frame("op-1");
        let hidden = [frame(added), frame(operation)].concat();

        let sent = [text("fix it"), vec![image("cG5n")], hidden.clone()].concat();
        let written = [text("fix it"), vec![image("cG5n")]].concat();
        assert_eq!(as_written(&db.conn, id, sent).await.unwrap(), written);

        // The extensions had a say in what it says, too.
        let record = PromptRewriteRecord {
            conversation_id: id,
            send_id: "sr-1".to_owned(),
            rewritten_text_sha256: String::new(),
            original_text: "fix it".to_owned(),
            original_blocks: Some([text("fix it"), vec![image("")]].concat()),
            extensions: Vec::new(),
            created_at: chrono::Utc::now(),
        };
        prompt_admission::record_prompt_rewrite(&db.conn, &record)
            .await
            .expect("it is kept");
        let named = frame(agent_mentions::render_send_ref_frame("sr-1"));
        let sent = |images: &[&str], named: &[PromptInputBlock]| {
            let images: Vec<_> = images.iter().map(|&data| image(data)).collect();
            [text("fix PROJ-1"), images, hidden.clone(), named.to_vec()].concat()
        };
        let whole = as_written(&db.conn, id, sent(&["cG5n"], &named)).await;
        assert_eq!(whole.unwrap(), written);

        // They took an attachment away, or nobody knows what it said: neither goes
        // to another agent as the user's own.
        let unknown = frame(agent_mentions::render_send_ref_frame("sr-2"));
        for lacks in [sent(&[], &named), sent(&["cG5n"], &unknown)] {
            assert_eq!(as_written(&db.conn, id, lacks).await, Err(NOT_KEPT.to_owned()));
        }
    }
}
