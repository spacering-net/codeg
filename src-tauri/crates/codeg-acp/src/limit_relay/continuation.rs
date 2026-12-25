//! What the turn's next attempt is sent (§5C "Handling the in-flight turn"): a
//! pure function of the evidence that the failed attempt's prompt was
//! delivered.
//!
//! A prompt the agent's history already holds is never sent into that history
//! again (§16.9): the session is told to go on instead. One proven not
//! consumed goes again word for word, attachments included. When neither is
//! certain nothing is sent, unless the user asked for it.

use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::DispatchOutcome;

use crate::driver::turn::DispatchRecord;

/// The continuation message on another account. A fixed text: the transcript
/// shows a message that is exactly this one as a divider, not as something the
/// user wrote.
pub const CONTINUATION_MESSAGE: &str = "The account this conversation was running on reached its \
usage limit, so the conversation now continues on another account. Continue the task from where \
it stopped. Do not repeat work that is already finished. Keep using the same models as before, \
including for subagents.";

/// The continuation message on the same account, once its limit has reset. As
/// fixed as [`CONTINUATION_MESSAGE`].
pub const RESET_MESSAGE: &str = "The usage limit has reset. Continue from where you stopped. Do \
not repeat work that is already finished.";

/// What the live side knows of a failed attempt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttemptFacts {
    /// What it was sent with, word for word, when it is still known.
    pub input: Option<Vec<PromptInputBlock>>,
    /// Whether the agent's native history holds its prompt; `None` when that
    /// can't be read.
    pub recorded: Option<bool>,
    /// It produced output: text, reasoning, a tool call.
    pub output: bool,
}

/// How far the failed attempt's prompt got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Evidence {
    /// Proven not consumed.
    NotConsumed { input: Vec<PromptInputBlock> },
    /// In the agent's history. `unanswered`: what was sent, when nothing came
    /// of it.
    Recorded {
        unanswered: Option<Vec<PromptInputBlock>>,
    },
    /// It can't be told. `absent`: what was sent, when the history was read
    /// and doesn't hold it.
    Unconfirmed {
        absent: Option<Vec<PromptInputBlock>>,
    },
}

/// Grade the attempt dispatched as `dispatch` (`None`: a turn the agent
/// started on its own, which has no prompt to lose).
pub fn evidence(dispatch: Option<&DispatchRecord>, facts: AttemptFacts) -> Evidence {
    let Some(dispatch) = dispatch else {
        return Evidence::Recorded { unanswered: None };
    };
    let AttemptFacts {
        input,
        recorded,
        output,
    } = facts;
    let input = input.filter(|input| !input.is_empty());
    match (&dispatch.outcome, recorded) {
        (Some(DispatchOutcome::Rejected { .. }), _) => match input {
            Some(input) => Evidence::NotConsumed { input },
            None => Evidence::Unconfirmed { absent: None },
        },
        (_, Some(false)) => Evidence::Unconfirmed { absent: input },
        (_, Some(true)) => Evidence::Recorded {
            unanswered: input.filter(|_| !output),
        },
        // Unreadable, but the agent took it and worked on it.
        (Some(DispatchOutcome::Accepted), None) if output => {
            Evidence::Recorded { unanswered: None }
        }
        (_, None) => Evidence::Unconfirmed { absent: None },
    }
}

/// What to send, by how the conversation goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Continuation {
    /// Into the resumed native session.
    pub native: Vec<PromptInputBlock>,
    /// After the handoff, as the first message of a fresh session.
    pub fresh: Vec<PromptInputBlock>,
    /// `native` is the failed attempt's own input: the same message still on
    /// its way, not another one.
    pub resend: bool,
}

/// What `evidence` allows to be sent; `None`: nothing. `asked`: the user
/// clicked "Continue on …", which is their word for the case nothing proves.
/// `message` tells the agent to go on ([`CONTINUATION_MESSAGE`],
/// [`RESET_MESSAGE`]).
pub fn continuation(evidence: Evidence, asked: bool, message: &str) -> Option<Continuation> {
    let go_on = || text(message);
    let confirmable = |input| confirmable(input, message);
    let again = |input: Vec<PromptInputBlock>| Continuation {
        native: input.clone(),
        fresh: confirmable(input),
        resend: true,
    };
    let carried_on = |fresh| Continuation {
        native: go_on(),
        fresh,
        resend: false,
    };
    match evidence {
        Evidence::NotConsumed { input } => Some(again(input)),
        Evidence::Recorded { unanswered } => {
            Some(carried_on(unanswered.map_or_else(go_on, confirmable)))
        }
        Evidence::Unconfirmed { .. } if !asked => None,
        Evidence::Unconfirmed {
            absent: Some(input),
        } => Some(again(input)),
        Evidence::Unconfirmed { absent: None } => Some(carried_on(go_on())),
    }
}

fn text(text: &str) -> Vec<PromptInputBlock> {
    vec![PromptInputBlock::Text {
        text: text.to_owned(),
    }]
}

/// The text a fresh session's store is looked through for: its first
/// message's last text.
pub(crate) fn last_text(input: &[PromptInputBlock]) -> Option<&str> {
    input.iter().rev().find_map(|block| match block {
        PromptInputBlock::Text { text } if !text.trim().is_empty() => Some(text.as_str()),
        _ => None,
    })
}

/// `input` as a fresh session's first message, which is confirmed by its text:
/// one without any (only an image) gets the continuation's.
fn confirmable(mut input: Vec<PromptInputBlock>, message: &str) -> Vec<PromptInputBlock> {
    if last_text(&input).is_none() {
        input.extend(text(message));
    }
    input
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::{Failure, FailureClass, Item, ItemBody, UserBlock};

    use super::*;

    fn sent(outcome: Option<DispatchOutcome>) -> DispatchRecord {
        DispatchRecord {
            op_id: "op1".to_owned(),
            outcome,
        }
    }

    fn rejected() -> Option<DispatchOutcome> {
        Some(DispatchOutcome::Rejected {
            failure: Failure::new(FailureClass::UsageLimit, "limit"),
        })
    }

    fn facts(recorded: Option<bool>, output: bool) -> AttemptFacts {
        AttemptFacts {
            input: Some(text("fix it")),
            recorded,
            output,
        }
    }

    fn sends(
        outcome: Option<DispatchOutcome>,
        facts: AttemptFacts,
        asked: bool,
    ) -> Option<Continuation> {
        let evidence = evidence(Some(&sent(outcome)), facts);
        continuation(evidence, asked, CONTINUATION_MESSAGE)
    }

    #[test]
    fn a_rejected_prompt_goes_again_word_for_word() {
        let again = sends(rejected(), facts(None, false), false).unwrap();
        assert_eq!(again.native, text("fix it"));
        assert_eq!(again.fresh, text("fix it"));
        assert!(again.resend);
        // Nobody knows what it said.
        assert_eq!(sends(rejected(), AttemptFacts::default(), false), None);
    }

    #[test]
    fn a_recorded_prompt_is_never_sent_into_its_history_again() {
        for outcome in [
            None,
            Some(DispatchOutcome::Unknown),
            Some(DispatchOutcome::Admitted),
            Some(DispatchOutcome::Accepted),
        ] {
            for asked in [false, true] {
                let unanswered =
                    sends(outcome.clone(), facts(Some(true), false), asked).unwrap();
                assert_eq!(unanswered.native, text(CONTINUATION_MESSAGE));
                assert_eq!(unanswered.fresh, text("fix it"));
                assert!(!unanswered.resend);

                let worked = sends(outcome.clone(), facts(Some(true), true), asked).unwrap();
                assert_eq!(worked.native, text(CONTINUATION_MESSAGE));
                assert_eq!(worked.fresh, text(CONTINUATION_MESSAGE));
            }
        }
        // The history can't be read, but the agent answered.
        let answered = sends(Some(DispatchOutcome::Accepted), facts(None, true), false);
        assert_eq!(answered.unwrap().native, text(CONTINUATION_MESSAGE));
    }

    #[test]
    fn an_unconfirmed_prompt_is_only_sent_when_the_user_asks() {
        for (outcome, recorded, output) in [
            (Some(DispatchOutcome::Accepted), Some(false), false),
            (Some(DispatchOutcome::Accepted), Some(false), true),
            (Some(DispatchOutcome::Accepted), None, false),
            (Some(DispatchOutcome::Admitted), None, true),
            (Some(DispatchOutcome::Unknown), None, false),
            (None, None, false),
        ] {
            assert_eq!(sends(outcome, facts(recorded, output), false), None);
        }
        let absent = sends(
            Some(DispatchOutcome::Unknown),
            facts(Some(false), false),
            true,
        );
        assert_eq!(absent.unwrap().native, text("fix it"));
        let unreadable = sends(Some(DispatchOutcome::Unknown), facts(None, false), true);
        assert_eq!(unreadable.unwrap().native, text(CONTINUATION_MESSAGE));
    }

    /// The frontend knows the messages by their words (`relay-messages.ts`),
    /// which its tests check against the same fixtures.
    #[test]
    fn the_messages_are_the_ones_the_transcript_knows() {
        macro_rules! fixture {
            ($name:literal) => {
                include_str!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../codeg-protocol/tests/fixtures/agent-contract/",
                    $name
                ))
            };
        }
        for (fixture, message) in [
            (
                fixture!("item.user_message_continuation.json"),
                CONTINUATION_MESSAGE,
            ),
            (fixture!("item.user_message_reset.json"), RESET_MESSAGE),
        ] {
            let item: Item = serde_json::from_str(fixture).unwrap();
            let ItemBody::UserMessage { content, .. } = item.body else {
                panic!("not a user message");
            };
            let known = UserBlock::Text {
                text: message.to_owned(),
            };
            assert_eq!(content.last(), Some(&known));
        }
    }

    #[test]
    fn a_turn_the_agent_started_is_told_to_go_on() {
        for message in [CONTINUATION_MESSAGE, RESET_MESSAGE] {
            let evidence = evidence(None, AttemptFacts::default());
            let next = continuation(evidence, false, message).unwrap();
            assert_eq!(next.native, text(message));
            assert_eq!(next.fresh, text(message));
        }
    }

    #[test]
    fn a_prompt_that_never_arrived_goes_again_after_a_reset_too() {
        for (outcome, recorded, native) in [
            (rejected(), None, "fix it"),
            (Some(DispatchOutcome::Accepted), Some(true), RESET_MESSAGE),
        ] {
            let evidence = evidence(Some(&sent(outcome)), facts(recorded, false));
            let next = continuation(evidence, false, RESET_MESSAGE).unwrap();
            assert_eq!(next.native, text(native));
        }
    }

    #[test]
    fn a_fresh_first_message_always_has_a_text_to_confirm() {
        let image = PromptInputBlock::Image {
            data: "aGk=".to_owned(),
            mime_type: "image/png".to_owned(),
            uri: None,
        };
        let facts = AttemptFacts {
            input: Some(vec![image.clone()]),
            ..AttemptFacts::default()
        };
        let again = sends(rejected(), facts, false).unwrap();
        assert_eq!(again.native, vec![image.clone()]);
        assert_eq!(again.fresh[0], image);
        assert_eq!(last_text(&again.fresh), Some(CONTINUATION_MESSAGE));
    }
}
