//! What Grok does to a session on its own requests: a message for the running
//! turn (`_x.ai/interject`), a cut (`_x.ai/rewind/execute`) and a fork
//! (`_x.ai/session/fork`).
//!
//! The last two name a prompt by its number in the session, from 0: what
//! `parsers::grok` puts on the user's message as [`MessageTurn::agent_message_id`].
//! The prompts Grok queues itself are counted too; a message sent into a turn
//! is not. A session kept by Grok 2.x has no numbers.

use agent_client_protocol::util::internal_error;
use agent_client_protocol::Error;
use serde_json::{json, Value};

use super::prompt::normalize_grok_image_blocks;
use crate::acp::connection::SteerOutcome;
use crate::acp::dialect::{DialectHost, SessionFork};
use crate::acp::error::AcpError;
use crate::acp::fork::ForkPoint;
use crate::acp::rewind::{RewindOutcome, REASON_UNAVAILABLE};
use crate::acp::types::PromptInputBlock;
use crate::models::message::{ContentBlock, MessageTurn, TurnRole};

/// Send a message into the running turn. Grok only answers that it is queued,
/// never that the model has read it. That is final all the same: one that comes
/// after the turn's last request to the model starts a turn of its own
/// ([`super::turns`]), so it is not sent again.
pub(super) async fn interject(
    host: &dyn DialectHost,
    session_id: &str,
    blocks: &[PromptInputBlock],
) -> Result<SteerOutcome, Error> {
    let Some(message) = interjection(session_id, blocks) else {
        return Ok(SteerOutcome::PromptRequired);
    };
    host.request("_x.ai/interject", message).await?;
    Ok(SteerOutcome::Injected)
}

/// The request's parameters. It carries text and images; a message with a
/// whole file in it has to be a prompt (`None`).
fn interjection(session_id: &str, blocks: &[PromptInputBlock]) -> Option<Value> {
    let mut texts = Vec::new();
    let mut images = Vec::new();
    for block in normalize_grok_image_blocks(blocks.to_vec()) {
        match block {
            PromptInputBlock::Image {
                data, mime_type, ..
            } => images.push(json!({ "type": "image", "mimeType": mime_type, "data": data })),
            PromptInputBlock::Resource { .. } => return None,
            // A linked file goes by the link the page shows for it.
            block => {
                if let ContentBlock::Text { text } = crate::parsers::user_turn_block(&block) {
                    texts.push(text);
                }
            }
        }
    }
    let text = texts.join("\n\n");
    let mut message = json!({
        "sessionId": session_id,
        "text": text,
        "interjectionId": uuid::Uuid::new_v4().to_string(),
    });
    if !images.is_empty() {
        images.insert(0, json!({ "type": "text", "text": text }));
        message["content"] = Value::Array(images);
    }
    Some(message)
}

/// Take the conversation back to before the prompt numbered `message_id`. The
/// files stay as they are. `force` is what does it: without it Grok only says
/// what would change.
pub(super) async fn rewind(
    host: &dyn DialectHost,
    session_id: &str,
    message_id: &str,
) -> Result<RewindOutcome, Error> {
    // Grok would do it, and the turn it is running would fail.
    if host.state().read().await.agent_initiated_turn {
        return Ok(RewindOutcome::refused("busy"));
    }
    let Ok(prompt) = message_id.parse::<u64>() else {
        return Ok(RewindOutcome::refused(REASON_UNAVAILABLE));
    };
    let request = json!({
        "sessionId": session_id,
        "targetPromptIndex": prompt,
        "mode": "conversation_only",
        "force": true,
    });
    let answer = host.request("_x.ai/rewind/execute", request).await?;
    if answer.get("success").and_then(Value::as_bool) == Some(true) {
        return Ok(RewindOutcome::done());
    }
    let reason = answer.get("error").and_then(Value::as_str);
    let reason = reason.unwrap_or("no reason given");
    tracing::info!(target: "codeg_lib::acp::dialect::grok::session",
        "[ACP] Grok did not go back to prompt {prompt}: {reason}"
    );
    Ok(RewindOutcome::refused(REASON_UNAVAILABLE))
}

/// Fork the session after the turn of the prompt the point names, or at its
/// end without one.
pub(super) async fn fork(host: &dyn DialectHost, fork: SessionFork<'_>) -> Result<String, Error> {
    let mut request = json!({
        "sourceSessionId": fork.session_id,
        "sourceCwd": fork.cwd,
        "newCwd": fork.cwd,
    });
    if let Some(point) = fork.point {
        // Grok takes a number that is not there for "keep everything", so what
        // is no number at all must not go out as none.
        let prompt: u64 = point.message_id.parse().map_err(|_| {
            internal_error(format!("{} is not the number of a prompt", point.message_id))
        })?;
        request["targetPromptIndex"] = json!(prompt);
    }
    let answer = host.request("_x.ai/session/fork", request).await?;
    answer
        .get("newSessionId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| internal_error("Grok named no forked session"))
}

/// The point that keeps the conversation up to the reply `turn_id`: the prompt
/// before the user's next one. That is the reply's own, or one Grok ran by
/// itself in between. `None` when nothing follows the reply's turn.
pub(super) fn fork_point(
    turns: &[MessageTurn],
    turn_id: &str,
) -> Option<Result<ForkPoint, AcpError>> {
    let lost = || {
        Some(Err(AcpError::protocol(format!(
            "Cannot locate the selected Grok fork point {turn_id}"
        ))))
    };
    let number = |turn: &MessageTurn| turn.agent_message_id.as_ref()?.parse::<u64>().ok();
    let Some(reply) = turns.iter().position(|turn| turn.id == turn_id) else {
        return lost();
    };
    let later = &turns[reply + 1..];
    let next = later
        .iter()
        .filter(|turn| matches!(turn.role, TurnRole::User))
        .find_map(number);
    match next {
        Some(next) => match next.checked_sub(1) {
            Some(last) => Some(Ok(ForkPoint {
                message_id: last.to_string(),
                message_fingerprint: None,
                message_occurrence: None,
            })),
            None => lost(),
        },
        None => {
            // A message without a number was sent into the reply's turn, unless
            // the whole session has none.
            let followed = later.iter().any(|turn| matches!(turn.role, TurnRole::User));
            if followed && !turns.iter().any(|turn| number(turn).is_some()) {
                return lost();
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use agent_client_protocol::schema::v1::ErrorCode;

    use super::*;
    use crate::acp::dialect::grok::Grok;
    use crate::acp::dialect::selectors::testing::FakeHost;
    use crate::acp::dialect::{AcpDialect, InitInfo, SessionCapability, SessionEvents};
    use crate::models::agent::AgentType;
    use crate::parsers::grok::GrokParser;
    use crate::parsers::AgentParser as _;

    fn text(text: &str) -> PromptInputBlock {
        PromptInputBlock::Text {
            text: text.to_string(),
        }
    }

    /// The one request the agent received.
    fn only_request(host: &FakeHost) -> (String, Value) {
        let requests = host.requests.lock().unwrap();
        assert_eq!(requests.len(), 1, "{requests:?}");
        requests[0].clone()
    }

    fn unknown_method(_: &str, _: &Value) -> Result<Value, Error> {
        Err(Error::method_not_found())
    }

    #[tokio::test]
    async fn a_message_for_the_running_turn_goes_out_once() {
        let host = FakeHost::answering(AgentType::Grok, |_, _| {
            Ok(json!({ "result": { "status": "queued" } }))
        });
        let blocks = [
            text("look at this"),
            PromptInputBlock::ResourceLink {
                uri: "file:///w/a.rs".to_string(),
                name: "a.rs".to_string(),
                mime_type: None,
                description: None,
            },
        ];
        let outcome = interject(&host, "s1", &blocks).await.unwrap();
        assert_eq!(outcome, SteerOutcome::Injected);
        let (method, params) = only_request(&host);
        assert_eq!(method, "_x.ai/interject");
        assert_eq!(params["sessionId"], "s1");
        assert_eq!(params["text"], "look at this\n\n[a.rs](file:///w/a.rs)");
        assert!(params.get("content").is_none(), "{params}");
    }

    /// The way the recorded one went out: the words once more, then the image.
    #[tokio::test]
    async fn an_image_goes_into_the_running_turn_with_the_words() {
        let host = FakeHost::new(AgentType::Grok);
        let blocks = [
            text("SAY seen it"),
            PromptInputBlock::Image {
                data: "aGk=".to_string(),
                mime_type: "image/png".to_string(),
                uri: None,
            },
        ];
        let outcome = interject(&host, "s1", &blocks).await.unwrap();
        assert_eq!(outcome, SteerOutcome::Injected);
        assert_eq!(
            only_request(&host).1["content"],
            json!([
                { "type": "text", "text": "SAY seen it" },
                { "type": "image", "mimeType": "image/png", "data": "aGk=" },
            ])
        );
    }

    /// Grok's request has no place for a file's content, which an image it
    /// cannot decode goes as too.
    #[tokio::test]
    async fn a_whole_file_waits_for_the_next_prompt() {
        let file = PromptInputBlock::Resource {
            uri: "file:///w/a.rs".to_string(),
            mime_type: Some("text/x-rust".to_string()),
            text: Some("fn main() {}".to_string()),
            blob: None,
        };
        let drawing = PromptInputBlock::Image {
            data: "PHN2Zz4=".to_string(),
            mime_type: "image/svg+xml".to_string(),
            uri: None,
        };
        for block in [file, drawing] {
            let host = FakeHost::new(AgentType::Grok);
            let outcome = interject(&host, "s1", &[text("read"), block]).await;
            assert_eq!(outcome.unwrap(), SteerOutcome::PromptRequired);
            assert!(host.requests.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn a_rewind_takes_back_the_conversation_and_no_files() {
        let host = FakeHost::answering(AgentType::Grok, |_, _| Ok(json!({ "success": true })));
        let outcome = rewind(&host, "s1", "3").await.unwrap();
        assert!(outcome.rewound);
        assert_eq!(
            only_request(&host),
            (
                "_x.ai/rewind/execute".to_string(),
                json!({
                    "sessionId": "s1",
                    "targetPromptIndex": 3,
                    "mode": "conversation_only",
                    "force": true,
                })
            )
        );
    }

    #[tokio::test]
    async fn a_rewind_grok_does_not_do_is_refused() {
        let host = FakeHost::answering(AgentType::Grok, |_, _| {
            Ok(json!({ "success": false, "error": "Cannot rewind to prompt #9" }))
        });
        let outcome = rewind(&host, "s1", "9").await.unwrap();
        assert!(!outcome.rewound);
        assert_eq!(outcome.reason.as_deref(), Some(REASON_UNAVAILABLE));

        // What is no number, and a turn of Grok's own that is running, are not
        // asked about.
        let host = FakeHost::new(AgentType::Grok);
        let outcome = rewind(&host, "s1", "msg-1").await.unwrap();
        assert_eq!(outcome.reason.as_deref(), Some(REASON_UNAVAILABLE));
        host.state().write().await.agent_initiated_turn = true;
        let outcome = rewind(&host, "s1", "3").await.unwrap();
        assert_eq!(outcome.reason.as_deref(), Some("busy"));
        assert!(host.requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_fork_names_the_last_prompt_that_stays() {
        let host = FakeHost::answering(AgentType::Grok, |_, _| {
            Ok(json!({ "newSessionId": "s2", "parentSessionId": "s1" }))
        });
        let point = ForkPoint {
            message_id: "1".to_string(),
            message_fingerprint: None,
            message_occurrence: None,
        };
        let at = |point| SessionFork {
            session_id: "s1",
            cwd: "/w",
            point,
        };
        assert_eq!(fork(&host, at(Some(&point))).await.unwrap(), "s2");
        assert_eq!(fork(&host, at(None)).await.unwrap(), "s2");
        let whole = json!({ "sourceSessionId": "s1", "sourceCwd": "/w", "newCwd": "/w" });
        let mut upto = whole.clone();
        upto["targetPromptIndex"] = json!(1);
        assert_eq!(
            *host.requests.lock().unwrap(),
            [
                ("_x.ai/session/fork".to_string(), upto),
                ("_x.ai/session/fork".to_string(), whole),
            ]
        );

        let silent = FakeHost::new(AgentType::Grok);
        assert!(fork(&silent, at(None)).await.is_err());
    }

    /// An older Grok knows none of the three: the error reaches the connection
    /// as it is, which then offers the request no more.
    #[tokio::test]
    async fn an_unknown_method_is_told_as_one() {
        let host = FakeHost::answering(AgentType::Grok, unknown_method);
        let steered = interject(&host, "s1", &[text("go on")]).await.unwrap_err();
        let rewound = rewind(&host, "s1", "0").await.unwrap_err();
        let bare = SessionFork {
            session_id: "s1",
            cwd: "/w",
            point: None,
        };
        let forked = fork(&host, bare).await.unwrap_err();
        for error in [steered, rewound, forked] {
            assert_eq!(error.code, ErrorCode::MethodNotFound);
        }
    }

    /// The turns of `interject-command`: a prompt with a message sent into it,
    /// another such, and a message that came with nothing running.
    fn recorded_turns() -> Vec<MessageTurn> {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/recordings/grok/1.0.116/interject-command");
        GrokParser::with_base_dir(base)
            .get_conversation("01a2bb02-8ae0-7f53-a3ad-03c40d927b6a")
            .expect("the recorded session")
            .turns
    }

    /// The id of the last reply before the user's message `next`.
    fn reply_before<'a>(turns: &'a [MessageTurn], next: &str) -> &'a str {
        let at = turns.iter().position(|turn| {
            matches!(turn.role, TurnRole::User)
                && turn
                    .blocks
                    .iter()
                    .any(|block| matches!(block, ContentBlock::Text { text } if text == next))
        });
        let before = &turns[..at.expect("the message")];
        let reply = before
            .iter()
            .rfind(|turn| matches!(turn.role, TurnRole::Assistant));
        &reply.expect("a reply before it").id
    }

    #[test]
    fn a_fork_keeps_the_turn_of_the_chosen_reply() {
        let mut turns = recorded_turns();
        let point = |turns: &[MessageTurn], turn_id: &str| {
            fork_point(turns, turn_id).map(|point| point.map(|point| point.message_id))
        };
        // A reply of the first turn, before the message sent into it or after.
        for next in ["SAY steered", "SLOW 6"] {
            let reply = reply_before(&turns, next);
            assert_eq!(point(&turns, reply).unwrap().unwrap(), "0", "{next}");
        }
        let reply = reply_before(&turns, "SAY nobody there");
        assert_eq!(point(&turns, reply).unwrap().unwrap(), "1");
        // The last turn: nothing follows it.
        let last = turns.last().expect("turns").id.clone();
        assert!(point(&turns, &last).is_none());
        // What is not in the history as it was read is never taken for the end.
        assert!(point(&turns, "grok-turn-99").unwrap().is_err());

        // Nor is a reply of a session without numbers, unless it is the end.
        for turn in &mut turns {
            turn.agent_message_id = None;
        }
        let reply = reply_before(&turns, "SLOW 6");
        assert!(point(&turns, reply).unwrap().is_err());
        assert!(point(&turns, &last).is_none());
    }

    #[test]
    fn a_custom_agent_running_grok_only_takes_messages_during_a_turn() {
        let offered = |agent| {
            let init = InitInfo {
                agent,
                agent_name: None,
                agent_version: None,
                meta: None,
                capabilities_meta: None,
            };
            [
                SessionCapability::Steer,
                SessionCapability::Rewind,
                SessionCapability::Fork,
            ]
            .map(|capability| Grok.session_capability(capability, &init))
        };
        assert_eq!(offered(AgentType::Grok), [Some(true); 3]);
        let custom = AgentType::custom("my-grok").expect("a valid id");
        assert_eq!(offered(custom), [Some(true), Some(false), Some(false)]);
    }
}
