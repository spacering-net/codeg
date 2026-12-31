//! A live connection's transcript, and answering its requests (task A2,
//! phase 2; `_API.md` "Live transcript").
//!
//! A client loads the snapshot, applies the `agent://event` envelopes after
//! its `seq`, pages older turns on demand and asks for items whole (the tool
//! calls the snapshot trimmed). A page asked with a cursor the transcript has
//! outgrown (a reset, a rewind) fails with [`STALE_CURSOR_I18N_KEY`]: the
//! client reloads the snapshot. One that missed envelopes loads the snapshot
//! again and says how far it is, and gets only what changed since.
//!
//! Every card is answered the same way for the client. On a hosted connection
//! the answer goes through its RequestBroker ([`ConnectionShell::respond`]):
//! the compare-and-swap's winner goes to the driver, and the outcome says how
//! that went. An ACP connection's requests are the manager's and the
//! connection loop's, which the transcript only shows (`acp::mirror`): the
//! answer goes to the path the request came from, where the first one wins
//! whoever gave it. A question Codeg keeps (`acp::kept_questions`) is answered
//! by its id, with a connection or without one.

use std::collections::BTreeMap;
use std::sync::Arc;

use codeg_extension::hooks::PermissionDecision;
use codeg_protocol::agent::{
    AnswerOrigin, ApprovalSubject, IntentAction, ItemId, OlderCursor, RequestAnswer, RequestId,
    RequestPayload, RespondOutcome, SnapshotSince, TranscriptItems, TranscriptPage,
    TranscriptSnapshot,
};

use crate::acp::ext_permission::PermissionSettlement;
use crate::acp::manager::ConnectionManager;
use crate::acp::mirror::plan_decision;
use crate::acp::session_state::RequestResolution;
use crate::acp::types::{AnswerOrigin as RecordedOrigin, AnswerOutcome, PermissionAnswerOrigin};
use crate::app_error::AppCommandError;
use crate::db::service::pending_question_service;
use crate::driver::shell::{question_answer, ConnectionShell, RespondError, TranscriptError};

/// The i18n key of a page asked with a stale cursor.
pub const STALE_CURSOR_I18N_KEY: &str = "transcript.staleCursor";

/// The shell of the live connection `connection_id`, taken out of the
/// manager's map (its lock is not held while the transcript is read).
pub(crate) async fn shell(
    manager: &ConnectionManager,
    connection_id: &str,
) -> Result<Arc<ConnectionShell>, AppCommandError> {
    let connections = manager.connections.lock().await;
    let Some(connection) = connections.get(connection_id) else {
        return Err(AppCommandError::not_found(format!(
            "connection not found: {connection_id}"
        )));
    };
    connection
        .shell()
        .ok_or_else(|| transcript_error(TranscriptError::Ended(connection_id.to_string())))
}

fn transcript_error(error: TranscriptError) -> AppCommandError {
    let message = error.to_string();
    match error {
        TranscriptError::Ended(_) => AppCommandError::not_found(message),
        TranscriptError::StaleCursor(_) => AppCommandError::invalid_input(message)
            .with_i18n(STALE_CURSOR_I18N_KEY, BTreeMap::new()),
    }
}

/// The transcript as a client first loads it: the most recent turns, the
/// open requests and the session state, and the `seq` to apply live events
/// after. For a client that has the transcript up to `since`, what changed
/// after it
/// ([`Transcript::snapshot_since`](crate::acp::session_state::Transcript::snapshot_since)).
/// Of a conversation that just came to the connection it is told once what was
/// said before is in it.
#[codeg_macros::boxed_async]
pub async fn conversation_transcript_snapshot_core(
    manager: &ConnectionManager,
    connection_id: &str,
    since: Option<SnapshotSince>,
) -> Result<TranscriptSnapshot, AppCommandError> {
    let shell = shell(manager, connection_id).await?;
    if !shell.has_history().await {
        let ended = TranscriptError::Ended(connection_id.to_owned());
        return Err(transcript_error(ended));
    }
    Ok(match since {
        Some(since) => shell.read_transcript(|transcript| transcript.snapshot_since(&since)),
        None => shell.transcript_snapshot(),
    })
}

/// The turns before `cursor`: `limit` of them, or as many as a first load has.
#[codeg_macros::boxed_async]
pub async fn conversation_transcript_page_core(
    manager: &ConnectionManager,
    connection_id: &str,
    cursor: OlderCursor,
    limit: Option<usize>,
) -> Result<TranscriptPage, AppCommandError> {
    shell(manager, connection_id)
        .await?
        .read_transcript(|transcript| match limit {
            Some(limit) => transcript.older_page(&cursor, limit),
            None => transcript.previous_page(&cursor),
        })
        .map_err(|stale| transcript_error(stale.into()))
}

/// Every turn before `cursor`, cut down to what the message navigator lists
/// ([`Transcript::outline`](crate::acp::session_state::Transcript::outline)).
#[codeg_macros::boxed_async]
pub async fn conversation_transcript_outline_core(
    manager: &ConnectionManager,
    connection_id: &str,
    cursor: OlderCursor,
) -> Result<TranscriptPage, AppCommandError> {
    shell(manager, connection_id)
        .await?
        .transcript_outline(&cursor)
        .map_err(|stale| transcript_error(stale.into()))
}

/// The items `item_ids` name, whole: the calls a snapshot or a page trimmed
/// ([`Transcript::whole_items`](crate::acp::session_state::Transcript::whole_items)).
#[codeg_macros::boxed_async]
pub async fn conversation_transcript_items_core(
    manager: &ConnectionManager,
    connection_id: &str,
    item_ids: Vec<ItemId>,
) -> Result<TranscriptItems, AppCommandError> {
    Ok(shell(manager, connection_id)
        .await?
        .read_transcript(|transcript| transcript.whole_items(&item_ids)))
}

/// Answer the open request `request_id` (its id as published) as the user.
/// `connection_id` says nothing for a question Codeg keeps.
#[codeg_macros::boxed_async]
pub async fn conversation_request_respond_core(
    manager: &ConnectionManager,
    connection_id: &str,
    request_id: RequestId,
    answer: RequestAnswer,
) -> Result<RespondOutcome, AppCommandError> {
    if pending_question_service::is_kept(request_id.as_str()) {
        return respond_to_kept(manager, &request_id, answer).await;
    }
    let shell = shell(manager, connection_id).await?;
    let answered = shell
        .respond(&request_id, answer.clone(), AnswerOrigin::User)
        .await;
    match answered {
        Ok(outcome) => Ok(outcome),
        Err(RespondError::NotHosted) => {
            respond_over_acp(manager, &shell, connection_id, &request_id, answer).await
        }
        Err(error @ RespondError::Refused(_)) => {
            Err(AppCommandError::invalid_input(error.to_string()))
        }
    }
}

async fn respond_to_kept(
    manager: &ConnectionManager,
    request_id: &RequestId,
    answer: RequestAnswer,
) -> Result<RespondOutcome, AppCommandError> {
    if !matches!(
        answer,
        RequestAnswer::Answers { .. } | RequestAnswer::Decline { .. }
    ) {
        return Err(misfit(request_id));
    }
    let payload = RequestPayload::Question {
        questions: Vec::new(),
    };
    let answer = question_answer(&payload, &answer);
    let outcome = manager
        .answer_kept(request_id.as_str(), &answer, RecordedOrigin::User)
        .await?;
    Ok(respond_outcome(&outcome))
}

fn misfit(request_id: &RequestId) -> AppCommandError {
    AppCommandError::invalid_input(format!("the answer does not fit the request {request_id}"))
}

fn respond_outcome(outcome: &AnswerOutcome) -> RespondOutcome {
    match outcome {
        AnswerOutcome::Answered(_) => RespondOutcome::Applied,
        AnswerOutcome::AlreadyAnswered(_) => RespondOutcome::AlreadyResolved,
        AnswerOutcome::Withdrawn => RespondOutcome::Gone,
    }
}

/// [`conversation_request_respond_core`] for a connection no driver hosts.
async fn respond_over_acp(
    manager: &ConnectionManager,
    shell: &ConnectionShell,
    connection_id: &str,
    request_id: &RequestId,
    answer: RequestAnswer,
) -> Result<RespondOutcome, AppCommandError> {
    let asked = shell.read_transcript(|transcript| {
        transcript
            .open_requests()
            .iter()
            .find(|request| request.request_id == *request_id)
            .map(|request| request.payload.clone())
    });
    let Some(payload) = asked else {
        return Ok(settled_outcome(shell, request_id));
    };
    let refused = || misfit(request_id);
    let id = request_id.as_str();
    let outcome = match &payload {
        RequestPayload::Approval {
            subject: ApprovalSubject::Plan,
            ..
        } => {
            let answer = plan_decision(&answer).ok_or_else(refused)?;
            manager
                .answer_plan_approval_from(connection_id, id, answer, RecordedOrigin::User)
                .await
        }
        RequestPayload::Approval { options, .. } => {
            // Declining a permission is taking the agent's own "no", or, where
            // it offers none, cancelling the request.
            let option = match &answer {
                RequestAnswer::Option { option_id, .. } => {
                    options.iter().find(|option| option.option_id == *option_id)
                }
                RequestAnswer::Decline { .. } => options.iter().find(|option| {
                    option
                        .intent
                        .is_some_and(|intent| intent.action == IntentAction::Reject)
                }),
                _ => None,
            };
            let settled = match (option, &answer) {
                (Some(option), _) => {
                    manager
                        .respond_permission(connection_id, id, &option.option_id)
                        .await
                }
                (None, RequestAnswer::Decline { .. }) => manager
                    .respond_permission_decision(
                        connection_id,
                        id,
                        PermissionDecision::RejectOnce,
                        None,
                        PermissionAnswerOrigin::User,
                    )
                    .await
                    .map(|(settled, _)| settled),
                (None, _) => return Err(refused()),
            };
            let settled = settled
                .map_err(|error| AppCommandError::task_execution_failed(error.to_string()))?;
            return match settled {
                PermissionSettlement::Settled => Ok(RespondOutcome::Applied),
                PermissionSettlement::NotFound => Ok(settled_outcome(shell, request_id)),
                PermissionSettlement::InvalidState { reason } => {
                    Err(AppCommandError::invalid_input(reason))
                }
            };
        }
        RequestPayload::Question { .. }
            if matches!(
                answer,
                RequestAnswer::Answers { .. } | RequestAnswer::Decline { .. }
            ) =>
        {
            let answer = question_answer(&payload, &answer);
            manager
                .answer_question_from(connection_id, id, answer, RecordedOrigin::User)
                .await
        }
        _ => return Err(refused()),
    };
    Ok(respond_outcome(&outcome))
}

/// What a late answer to `request_id` comes to.
fn settled_outcome(shell: &ConnectionShell, request_id: &RequestId) -> RespondOutcome {
    let answered = shell.read_transcript(|transcript| {
        matches!(
            transcript.resolution(request_id),
            Some(RequestResolution::Resolved { .. })
        )
    });
    if answered {
        RespondOutcome::AlreadyResolved
    } else {
        RespondOutcome::Gone
    }
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn conversation_transcript_snapshot(
    manager: tauri::State<'_, ConnectionManager>,
    connection_id: String,
    since: Option<SnapshotSince>,
) -> Result<TranscriptSnapshot, AppCommandError> {
    conversation_transcript_snapshot_core(&manager, &connection_id, since).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn conversation_transcript_page(
    manager: tauri::State<'_, ConnectionManager>,
    connection_id: String,
    cursor: OlderCursor,
    limit: Option<usize>,
) -> Result<TranscriptPage, AppCommandError> {
    conversation_transcript_page_core(&manager, &connection_id, cursor, limit).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn conversation_transcript_outline(
    manager: tauri::State<'_, ConnectionManager>,
    connection_id: String,
    cursor: OlderCursor,
) -> Result<TranscriptPage, AppCommandError> {
    conversation_transcript_outline_core(&manager, &connection_id, cursor).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn conversation_transcript_items(
    manager: tauri::State<'_, ConnectionManager>,
    connection_id: String,
    item_ids: Vec<ItemId>,
) -> Result<TranscriptItems, AppCommandError> {
    conversation_transcript_items_core(&manager, &connection_id, item_ids).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn conversation_request_respond(
    manager: tauri::State<'_, ConnectionManager>,
    connection_id: String,
    request_id: RequestId,
    answer: RequestAnswer,
) -> Result<RespondOutcome, AppCommandError> {
    conversation_request_respond_core(&manager, &connection_id, request_id, answer).await
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use codeg_protocol::acp::question::{QuestionOption, QuestionSpec};
    use codeg_protocol::agent::{
        AgentEvent, Item, ItemBody, ItemStatus, QuestionReply, StopReason, TurnId, TurnOrigin,
    };
    use tokio::sync::RwLock;

    use super::*;
    use crate::acp::connection::ConnectionCommand;
    use crate::acp::emit::emit_with_state;
    use crate::acp::mirror::Mirror;
    use crate::acp::plan_approval::PlanApprovalDecision;
    use crate::acp::session_state::SessionState;
    use crate::acp::types::{AcpEvent, ConnectionStatus, PermissionOptionInfo};
    use crate::app_error::AppErrorCode;
    use crate::driver::fake::{FakeCommand, FakeStep};
    use crate::driver::shell::testing::{
        approval, eventually, every_capability, host_launch, launch, FakeFactory,
    };
    use crate::driver::shell::{asked_call, Take};
    use crate::driver::{EventSink, Fence};
    use crate::models::agent::AgentType;
    use crate::web::event_bridge::EventEmitter;

    /// A connection in the manager's map with a registered shell reading its
    /// commands, not hosted.
    async fn connection(
        manager: &ConnectionManager,
        id: &str,
        agent_type: AgentType,
    ) -> Arc<ConnectionShell> {
        let rx = manager
            .insert_test_connection_live(id, agent_type, None, EventEmitter::Noop)
            .await;
        let shell = Arc::new(ConnectionShell::new(id, rx));
        shell.register();
        shell
    }

    fn allow() -> RequestAnswer {
        RequestAnswer::Option {
            option_id: "allow".to_string(),
            feedback: None,
        }
    }

    fn turn(sink: &dyn EventSink, index: usize) {
        let turn_id = TurnId::new(format!("turn-{index}"));
        sink.emit(
            Fence(1),
            AgentEvent::TurnStarted {
                turn_id: turn_id.clone(),
                attempt: 1,
                origin: TurnOrigin::Prompt,
            },
        );
        sink.emit(
            Fence(1),
            AgentEvent::ItemUpsert {
                item: Item {
                    id: ItemId::new(format!("item-{index}")),
                    turn_id: Some(turn_id.clone()),
                    parent_id: None,
                    status: ItemStatus::Completed,
                    at: None,
                    body: ItemBody::AssistantText {
                        text: format!("answer {index}"),
                    },
                },
            },
        );
        sink.emit(
            Fence(1),
            AgentEvent::TurnCompleted {
                turn_id,
                attempt: 1,
                origin: TurnOrigin::Prompt,
                stop_reason: StopReason::EndTurn,
                failure: None,
            },
        );
    }

    #[tokio::test]
    async fn a_native_answer_applies_once_then_is_already_resolved() {
        let manager = ConnectionManager::new();
        let id = "transcript-cmd-native";
        let shell = connection(&manager, id, AgentType::Codex).await;
        let (state, tx) = {
            let connections = manager.connections.lock().await;
            let connection = &connections[id];
            (Arc::clone(&connection.state), connection.cmd_tx.clone())
        };
        let factory = FakeFactory::new(every_capability());
        let launch = host_launch(Arc::clone(&factory), state, EventEmitter::Noop);

        let host = shell.host(launch);
        let test = async {
            let driver = factory.driver(0).await;
            eventually("the session is open", || {
                shell.transcript_snapshot().session.session_id.is_some()
            })
            .await;
            // The agent asks, and waits for the answer.
            let asked = driver.play(vec![FakeStep::OpenRequest(approval("req-1", None))]);
            let answers = async {
                eventually("the request is open", || {
                    !shell.transcript_snapshot().open_requests.is_empty()
                })
                .await;
                // As published: generation-qualified.
                let request = shell.transcript_snapshot().open_requests[0].request_id.clone();
                assert_eq!(request.as_str(), "g1:req-1");
                let first =
                    conversation_request_respond_core(&manager, id, request.clone(), allow())
                        .await;
                let second =
                    conversation_request_respond_core(&manager, id, request, allow()).await;
                (first, second)
            };
            let ((), (first, second)) = tokio::join!(asked, answers);
            tx.send(ConnectionCommand::Disconnect).await.unwrap();
            (driver, first, second)
        };
        let (result, (driver, first, second)) = tokio::join!(host, test);
        assert!(result.is_ok(), "a clean end: {result:?}");

        assert_eq!(first.expect("answered"), RespondOutcome::Applied);
        assert_eq!(second.expect("answered"), RespondOutcome::AlreadyResolved);
        let responds = driver
            .commands()
            .into_iter()
            .filter(|command| matches!(command, FakeCommand::Respond { .. }))
            .count();
        assert_eq!(responds, 1, "only the winner reached the agent");
    }

    /// An ACP connection whose events are mirrored into its transcript, the
    /// way `spawn_agent_connection` sets one up.
    async fn acp_connection(
        manager: &ConnectionManager,
        id: &str,
    ) -> (Arc<ConnectionShell>, Arc<RwLock<SessionState>>) {
        let shell = connection(manager, id, AgentType::Grok).await;
        let state = Arc::clone(&manager.connections.lock().await[id].state);
        let publisher = shell.publisher(&EventEmitter::Noop);
        state.write().await.mirror = Some(Mirror::new(publisher, launch(), "s0", None));
        (shell, state)
    }

    #[tokio::test]
    async fn an_acp_question_is_answered_once() {
        let manager = ConnectionManager::new();
        let id = "transcript-cmd-acp-question";
        let _acp = acp_connection(&manager, id).await;
        let spec = QuestionSpec {
            id: "one".to_string(),
            question: "Which?".to_string(),
            header: "Pick".to_string(),
            multi_select: false,
            options: ["A", "B"]
                .map(|label| QuestionOption {
                    label: label.to_string(),
                    description: String::new(),
                })
                .to_vec(),
            is_secret: false,
            allow_other: false,
        };
        let asked = manager
            .register_question(id, vec![spec])
            .await
            .expect("registered");
        let request = RequestId::new(asked.question_id.as_str());
        let answer = || RequestAnswer::Answers {
            answers: vec![QuestionReply {
                question_id: "one".to_string(),
                labels: vec!["B".to_string()],
            }],
        };
        // An answer of another shape leaves the card.
        let error = conversation_request_respond_core(&manager, id, request.clone(), allow())
            .await
            .expect_err("no option to pick");
        assert!(matches!(error.code, AppErrorCode::InvalidInput));

        let first =
            conversation_request_respond_core(&manager, id, request.clone(), answer()).await;
        let second = conversation_request_respond_core(&manager, id, request, answer()).await;
        let unknown =
            conversation_request_respond_core(&manager, id, RequestId::new("nope"), answer())
                .await;
        assert_eq!(first.expect("answered"), RespondOutcome::Applied);
        assert_eq!(second.expect("answered"), RespondOutcome::AlreadyResolved);
        assert_eq!(unknown.expect("answered"), RespondOutcome::Gone);
        let outcome = asked.answer_rx.await.expect("the agent's tool gets it");
        assert_eq!(outcome.answers[0].selected, ["B"]);
    }

    /// One Codeg keeps is no turn's: the card stays when that ends.
    #[tokio::test]
    async fn a_kept_question_outlives_the_turn_on_acp() {
        let manager = ConnectionManager::new();
        let id = "transcript-cmd-acp-kept";
        let (shell, state) = acp_connection(&manager, id).await;
        let tell = |event| emit_with_state(&state, &EventEmitter::Noop, event);
        let kept = pending_question_service::new_id();
        for question_id in ["own".to_string(), kept.clone()] {
            tell(AcpEvent::StatusChanged {
                status: ConnectionStatus::Prompting,
            })
            .await;
            tell(AcpEvent::QuestionRequest {
                question_id,
                questions: Vec::new(),
            })
            .await;
            tell(AcpEvent::TurnComplete {
                origin: Default::default(),
                agents_at_work: false,
                failure: None,
                session_id: "s".to_string(),
                stop_reason: "end_turn".to_string(),
                agent_type: "grok".to_string(),
            })
            .await;
        }
        let open: Vec<_> = shell.read_transcript(|transcript| transcript.open_requests().to_vec());
        assert_eq!(open.len(), 1, "the agent's own went with its turn: {open:?}");
        assert_eq!(open[0].request_id.as_str(), kept);
        assert!(open[0].outlives_turn);
        tell(AcpEvent::QuestionResolved {
            question_id: kept,
            resolution: None,
        })
        .await;
        assert!(shell.read_transcript(|transcript| transcript.open_requests().is_empty()));
    }

    #[tokio::test]
    async fn an_acp_plan_goes_back_with_notes() {
        let manager = ConnectionManager::new();
        let id = "transcript-cmd-acp-plan";
        let _acp = acp_connection(&manager, id).await;
        let asked = manager
            .register_plan_approval(id, "c1".to_string(), "# Plan".to_string())
            .await
            .expect("registered");
        let request = RequestId::new(asked.approval_id.as_str());
        let changes = RequestAnswer::Decline {
            feedback: Some("smaller".to_string()),
        };
        let outcome = conversation_request_respond_core(&manager, id, request, changes).await;
        assert_eq!(outcome.expect("answered"), RespondOutcome::Applied);
        let answer = asked.answer_rx.await.expect("the agent gets it");
        assert_eq!(answer.decision, PlanApprovalDecision::RequestChanges);
        assert_eq!(answer.feedback.as_deref(), Some("smaller"));
    }

    /// The connection's loop settles a permission; declining takes the
    /// agent's own "no".
    #[tokio::test]
    async fn an_acp_permission_is_settled_by_its_loop() {
        let manager = ConnectionManager::new();
        let id = "transcript-cmd-acp-permission";
        let (shell, state) = acp_connection(&manager, id).await;
        let option = |option_id: &str, kind: &str| PermissionOptionInfo {
            option_id: option_id.to_string(),
            name: option_id.to_string(),
            kind: kind.to_string(),
            meta: None,
        };
        let ask = AcpEvent::PermissionRequest {
            request_id: "p1".to_string(),
            tool_call: serde_json::json!({
                "toolCallId": "c1",
                "title": "Write",
                "rawInput": {"command": "ls"},
            }),
            options: vec![option("allow", "allow_once"), option("deny", "reject_once")],
            queued: 0,
        };
        let prompting = AcpEvent::StatusChanged {
            status: ConnectionStatus::Prompting,
        };
        emit_with_state(&state, &EventEmitter::Noop, prompting).await;
        emit_with_state(&state, &EventEmitter::Noop, ask).await;
        // The lists outside the conversation get the call as its item.
        let call = asked_call(id, "p1").expect("the call");
        assert_eq!(call["type"], "tool_call");
        assert_eq!(call["title"], "Write");
        assert_eq!(call["input"]["command"], "ls");
        assert_eq!(asked_call(id, "nope"), None);

        let request = RequestId::new("p1");
        let decline = RequestAnswer::Decline { feedback: None };
        let answered =
            conversation_request_respond_core(&manager, id, request.clone(), decline.clone());
        let settle = async {
            let Some(ConnectionCommand::RespondPermission {
                request_id,
                option_id,
                origin,
                reply,
            }) = shell.next_command(Take::Next).await
            else {
                panic!("an answer for the loop");
            };
            assert_eq!((request_id.as_str(), option_id.as_str()), ("p1", "deny"));
            let resolved = AcpEvent::PermissionResolved {
                request_id,
                option_id: Some(option_id),
                origin: Some(origin),
            };
            emit_with_state(&state, &EventEmitter::Noop, resolved).await;
            let _ = reply.send(PermissionSettlement::Settled);
        };
        let (answered, ()) = tokio::join!(answered, settle);
        assert_eq!(answered.expect("answered"), RespondOutcome::Applied);
        // The loop is not asked again.
        let late = conversation_request_respond_core(&manager, id, request, decline).await;
        assert_eq!(late.expect("answered"), RespondOutcome::AlreadyResolved);
    }

    /// Every card has a "no": where the agent offers none to pick, the loop is
    /// asked to reject the request without one.
    #[tokio::test]
    async fn an_acp_permission_without_a_refusal_is_declined() {
        let manager = ConnectionManager::new();
        let id = "transcript-cmd-acp-no-refusal";
        let (shell, state) = acp_connection(&manager, id).await;
        let ask = AcpEvent::PermissionRequest {
            request_id: "p1".to_string(),
            tool_call: serde_json::json!({"toolCallId": "c1", "title": "Write"}),
            options: vec![PermissionOptionInfo {
                option_id: "allow".to_string(),
                name: "Allow".to_string(),
                kind: "allow_once".to_string(),
                meta: None,
            }],
            queued: 0,
        };
        let prompting = AcpEvent::StatusChanged {
            status: ConnectionStatus::Prompting,
        };
        emit_with_state(&state, &EventEmitter::Noop, prompting).await;
        emit_with_state(&state, &EventEmitter::Noop, ask).await;

        let decline = RequestAnswer::Decline { feedback: None };
        let answered =
            conversation_request_respond_core(&manager, id, RequestId::new("p1"), decline);
        let settle = async {
            let Some(ConnectionCommand::RespondPermissionDecision {
                request_id,
                decision,
                origin,
                reply,
                ..
            }) = shell.next_command(Take::Next).await
            else {
                panic!("a rejection for the loop");
            };
            assert_eq!(request_id, "p1");
            assert_eq!(decision, PermissionDecision::RejectOnce);
            assert_eq!(origin, PermissionAnswerOrigin::User);
            let _ = reply.send((PermissionSettlement::Settled, None));
        };
        let (answered, ()) = tokio::join!(answered, settle);
        assert_eq!(answered.expect("answered"), RespondOutcome::Applied);
    }

    #[tokio::test]
    async fn the_commands_read_the_connection_transcript() {
        let manager = ConnectionManager::new();
        let id = "transcript-cmd-read";
        let shell = connection(&manager, id, AgentType::Codex).await;
        let sink = shell.event_sink(&EventEmitter::Noop);
        // One turn more than the snapshot carries.
        for index in 0..121 {
            turn(sink.as_ref(), index);
        }

        let snapshot = conversation_transcript_snapshot_core(&manager, id, None)
            .await
            .expect("a snapshot");
        assert_eq!(snapshot.seq, 3 * 121);
        assert_eq!(snapshot.changes, None);
        assert_eq!(snapshot.turns.len(), 120);
        assert_eq!(snapshot.turns[0].turn_id.as_str(), "turn-1");
        assert!(!snapshot.items.iter().any(|item| item.id.as_str() == "item-0"));
        let cursor = snapshot.older.expect("the first turn is older");
        assert_eq!(cursor.before, 1);

        // Asked again by a client that has it: what came since.
        turn(sink.as_ref(), 121);
        let since = SnapshotSince {
            seq: snapshot.seq,
            older: Some(cursor.clone()),
        };
        let since = conversation_transcript_snapshot_core(&manager, id, Some(since))
            .await
            .expect("what changed");
        let items: Vec<&str> = since.items.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(items, vec!["item-121"]);
        assert_eq!(since.changes.expect("not the whole window").turns, 121);

        let page = conversation_transcript_page_core(&manager, id, cursor.clone(), None)
            .await
            .expect("a page");
        let turns: Vec<&str> = page.turns.iter().map(|turn| turn.turn_id.as_str()).collect();
        assert_eq!(turns, vec!["turn-0"]);
        let items: Vec<&str> = page.items.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(items, vec!["item-0"]);
        assert_eq!(page.older, None);

        // The navigator's outline of the same turns: the helper's items are
        // no prompts, so only the turn is left.
        let outline = conversation_transcript_outline_core(&manager, id, cursor.clone())
            .await
            .expect("an outline");
        assert_eq!(outline.turns, page.turns);
        assert!(outline.items.is_empty());

        // Those that are there, the older turn's too.
        let asked = ["item-121", "nope", "item-0"].map(ItemId::new);
        let answer = conversation_transcript_items_core(&manager, id, asked.to_vec())
            .await
            .expect("an answer");
        let items: Vec<&str> = answer.items.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(items, vec!["item-121", "item-0"]);
        assert!(answer.rest.is_empty());

        // The transcript was cleared: the cursor names turns that are gone.
        sink.emit(Fence(1), AgentEvent::ThreadReset);
        let page = conversation_transcript_page_core(&manager, id, cursor.clone(), Some(10)).await;
        let outline = conversation_transcript_outline_core(&manager, id, cursor).await;
        for stale in [page, outline] {
            let stale = stale.expect_err("a stale cursor");
            assert!(matches!(stale.code, AppErrorCode::InvalidInput));
            assert_eq!(stale.i18n_key.as_deref(), Some(STALE_CURSOR_I18N_KEY));
        }
    }

    /// The clients of a conversation that goes on at another connection show it
    /// already: an empty transcript would take it away until the history is in.
    #[tokio::test]
    async fn the_snapshot_waits_for_the_history_a_connection_starts_with() {
        let manager = ConnectionManager::new();
        let id = "transcript-cmd-arrives";
        let shell = connection(&manager, id, AgentType::Codex).await;
        let arrival = shell.await_history();
        let snapshot = conversation_transcript_snapshot_core(&manager, id, None);
        tokio::pin!(snapshot);
        let soon = tokio::time::timeout(Duration::from_millis(50), &mut snapshot);
        assert!(soon.await.is_err(), "the history isn't in yet");
        turn(shell.event_sink(&EventEmitter::Noop).as_ref(), 0);
        arrival.arrived();
        let snapshot = snapshot.await.expect("a snapshot");
        assert_eq!(snapshot.turns.len(), 1);

        // It never comes: what the client shows stays.
        drop(shell.await_history());
        let ended = conversation_transcript_snapshot_core(&manager, id, None)
            .await
            .expect_err("the connection ended");
        assert!(matches!(ended.code, AppErrorCode::NotFound));
    }

    #[tokio::test]
    async fn an_unknown_or_ended_connection_is_not_found() {
        let manager = ConnectionManager::new();
        let missing = conversation_transcript_snapshot_core(&manager, "transcript-cmd-none", None)
            .await
            .expect_err("no such connection");
        assert!(matches!(missing.code, AppErrorCode::NotFound));

        // In the map, but its thread (and shell) is gone.
        let id = "transcript-cmd-ended";
        drop(connection(&manager, id, AgentType::Codex).await);
        let ended = conversation_transcript_items_core(&manager, id, vec![ItemId::new("item-0")])
            .await
            .expect_err("the connection ended");
        assert!(matches!(ended.code, AppErrorCode::NotFound));
        assert_eq!(ended.message, format!("connection {id} has ended"));
    }
}
