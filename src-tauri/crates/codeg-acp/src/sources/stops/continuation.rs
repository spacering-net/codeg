//! What a stopped turn goes on with: a pure function of the evidence that the
//! failed attempt's prompt was delivered.
//!
//! A prompt the agent's history already holds is never sent into that history
//! again: the session is told to go on instead. One proven not consumed goes
//! again word for word, attachments included. When neither is certain nothing
//! is sent, unless the user asked for it.

use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::DispatchOutcome;
use serde::{Deserialize, Serialize};

use crate::driver::turn::DispatchRecord;
use crate::models::conversation::BackgroundWork;
use crate::moves::without_handoff;

/// The message that asks the agent to go on with another source. A fixed text:
/// the transcript shows a message that is exactly this one as a divider, not as
/// something the user wrote.
pub const CONTINUATION_MESSAGE: &str = "The service this conversation was running on can't be used \
right now, so the conversation now continues on another one. Continue the task from where it \
stopped. Do not repeat work that is already finished. Keep using the same models as before where \
they are available, including for subagents.";

/// The message that asks the agent to go on with the same source, once it works
/// again. As fixed as [`CONTINUATION_MESSAGE`].
pub const RESET_MESSAGE: &str = "The service can be used again. Continue from where you stopped. \
Do not repeat work that is already finished.";

/// How the message begins that asks the agent to go on after Codeg was
/// restarted ([`after_restart`]): in a turn that was cut off, or for the work
/// behind one. The transcript knows it by this, whatever follows.
const TURN_CUT_OFF: &str = "Codeg was restarted, and your last turn was cut off.";
const WORK_CUT_OFF: &str =
    "Codeg was restarted, and background work of this conversation ended with it.";

/// The message that asks the agent to go on after Codeg was restarted, with what
/// ran behind the conversation and is lost.
pub(crate) fn after_restart(turn_cut_off: bool, lost: &[BackgroundWork]) -> String {
    let begins = if turn_cut_off { TURN_CUT_OFF } else { WORK_CUT_OFF };
    let mut message = format!(
        "{begins} Before you repeat a step that changes something, check whether it already took \
         effect or is still running. If an approval was open when Codeg stopped, its result may \
         read as a refusal: ask again. What the user had refused before stays refused. If you were \
         waiting for an answer, ask for it again. Then finish the rest."
    );
    if !lost.is_empty() {
        message.push_str("\n\nThis ran in the background and ended with it:");
        for work in lost {
            message.push_str("\n- ");
            message.push_str(&work.name);
        }
    }
    message
}

/// Whether Codeg sent `text` to have the agent go on: nothing the user said.
pub(crate) fn asks_to_go_on(text: &str) -> bool {
    let own = without_handoff(text).trim();
    [CONTINUATION_MESSAGE, RESET_MESSAGE].contains(&own)
        || [TURN_CUT_OFF, WORK_CUT_OFF].iter().any(|begins| own.starts_with(begins))
}

/// What the user sent of one text of a prompt; `None` when Codeg sent it
/// (`ownContentOf` in `relay-messages.ts`).
pub(crate) fn own_text(text: &str) -> Option<&str> {
    let own = without_handoff(text);
    let codegs = asks_to_go_on(own) || (own.is_empty() && !text.is_empty());
    (!codegs).then_some(own)
}

/// What the live side knows of a failed attempt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttemptFacts {
    /// What it was sent with, word for word, when it is still known.
    pub input: Option<Vec<PromptInputBlock>>,
    /// Whether the agent's native history holds its prompt; `None` when that
    /// can't be read.
    pub recorded: Option<bool>,
    /// Codeg can't read this agent's history at all (an ACP agent): what it
    /// was seen doing with the prompt decides, and `recorded` says whether it is
    /// known to keep one that fails. Not a history that failed to read, which
    /// only leaves `recorded` open.
    pub unreadable_store: bool,
    /// It produced output: text, reasoning, a tool call.
    pub output: bool,
}

/// How far a failed attempt's prompt got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Evidence {
    /// Proven not consumed.
    NotConsumed,
    /// In the agent's history. `answered`: something came of it.
    Recorded { answered: bool },
    /// It can't be told. `absent`: the history was read and doesn't hold it.
    Unconfirmed { absent: bool },
}

/// A failed attempt's prompt, and how far it got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    pub evidence: Evidence,
    /// What it said, while saying it again may be right.
    pub input: Option<Vec<PromptInputBlock>>,
}

/// Grade the attempt dispatched as `dispatch` (`None`: a turn the agent
/// started on its own, which has no prompt to lose).
pub fn delivery(dispatch: Option<&DispatchRecord>, facts: AttemptFacts) -> Delivery {
    let Some(dispatch) = dispatch else {
        return Delivery {
            evidence: Evidence::Recorded { answered: true },
            input: None,
        };
    };
    let AttemptFacts {
        input,
        recorded,
        unreadable_store,
        output,
    } = facts;
    let evidence = if unreadable_store {
        let reached = matches!(
            dispatch.outcome,
            Some(DispatchOutcome::Accepted | DispatchOutcome::Rejected { .. })
        );
        match output {
            true => Evidence::Recorded { answered: true },
            false if reached && recorded == Some(true) => Evidence::Recorded { answered: false },
            false if reached => Evidence::NotConsumed,
            false => Evidence::Unconfirmed { absent: true },
        }
    } else {
        match (&dispatch.outcome, recorded) {
            (Some(DispatchOutcome::Rejected { .. }), _) => Evidence::NotConsumed,
            (_, Some(false)) => Evidence::Unconfirmed { absent: true },
            (_, Some(true)) => Evidence::Recorded { answered: output },
            // Unreadable, but the agent took it and worked on it.
            (Some(DispatchOutcome::Accepted), None) if output => {
                Evidence::Recorded { answered: true }
            }
            (_, None) => Evidence::Unconfirmed { absent: false },
        }
    };
    let input = input.filter(|input| !input.is_empty());
    Delivery {
        evidence: match evidence {
            // Nobody knows what it said.
            Evidence::NotConsumed if input.is_none() => Evidence::Unconfirmed { absent: false },
            evidence => evidence,
        },
        input: input.filter(|_| match evidence {
            Evidence::NotConsumed | Evidence::Unconfirmed { absent: true } => true,
            Evidence::Recorded { answered } => !answered,
            Evidence::Unconfirmed { absent: false } => !output,
        }),
    }
}

/// What to send, by how the conversation goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Continuation {
    /// Into the resumed native session.
    pub native: Vec<PromptInputBlock>,
    /// As the first message of a new session, which was given the history.
    pub fresh: Vec<PromptInputBlock>,
    /// `native` is the failed attempt's own input: the same message still on
    /// its way, not another one.
    pub resend: bool,
}

/// What `delivery` allows to be sent; `None`: nothing. `asked`: the user
/// answered the card, which is their word for the case nothing proves.
/// `message` tells the agent to go on ([`CONTINUATION_MESSAGE`],
/// [`RESET_MESSAGE`]).
pub fn continuation(delivery: Delivery, asked: bool, message: &str) -> Option<Continuation> {
    let Delivery { evidence, input } = delivery;
    match (evidence, input) {
        (Evidence::Unconfirmed { .. }, _) if !asked => None,
        (Evidence::NotConsumed | Evidence::Unconfirmed { absent: true }, Some(input)) => {
            Some(Continuation {
                native: input.clone(),
                fresh: confirmable(input, message),
                resend: true,
            })
        }
        (_, input) => Some(Continuation {
            native: text(message),
            fresh: input.map_or_else(|| text(message), |input| confirmable(input, message)),
            resend: false,
        }),
    }
}

pub(super) fn text(text: &str) -> Vec<PromptInputBlock> {
    vec![PromptInputBlock::Text {
        text: text.to_owned(),
    }]
}

/// What a message says, for work that is given as text.
pub(super) fn plain(input: &[PromptInputBlock]) -> String {
    let texts: Vec<&str> = input
        .iter()
        .filter_map(|block| match block {
            PromptInputBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    texts.join("\n\n")
}

/// The last text of a message. A new session's first message is recognised by
/// it.
pub(crate) fn last_text(input: &[PromptInputBlock]) -> Option<&str> {
    input.iter().rev().find_map(|block| match block {
        PromptInputBlock::Text { text } if !text.trim().is_empty() => Some(text.as_str()),
        _ => None,
    })
}

/// `input` as a new session's first message, which is confirmed by its text:
/// one without any (only an image) gets the continuation's.
fn confirmable(mut input: Vec<PromptInputBlock>, message: &str) -> Vec<PromptInputBlock> {
    if last_text(&input).is_none() {
        input.extend(text(message));
    }
    input
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::{
        BackgroundTaskKind, Failure, FailureClass, Item, ItemBody, UserBlock,
    };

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
            unreadable_store: false,
            output,
        }
    }

    fn sends(
        outcome: Option<DispatchOutcome>,
        facts: AttemptFacts,
        asked: bool,
    ) -> Option<Continuation> {
        let delivery = delivery(Some(&sent(outcome)), facts);
        continuation(delivery, asked, CONTINUATION_MESSAGE)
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
        // A history that can't be read may hold it; a new session doesn't.
        let unreadable = sends(Some(DispatchOutcome::Unknown), facts(None, false), true).unwrap();
        assert_eq!(unreadable.native, text(CONTINUATION_MESSAGE));
        assert_eq!(unreadable.fresh, text("fix it"));
        let worked = sends(Some(DispatchOutcome::Admitted), facts(None, true), true).unwrap();
        assert_eq!(worked.fresh, text(CONTINUATION_MESSAGE));
    }

    /// The verdict after a restart is the one before it.
    #[test]
    fn evidence_reads_back_as_it_was_written() {
        for (evidence, json) in [
            (Evidence::NotConsumed, r#"{"type":"not_consumed"}"#),
            (
                Evidence::Recorded { answered: true },
                r#"{"type":"recorded","answered":true}"#,
            ),
            (
                Evidence::Unconfirmed { absent: false },
                r#"{"type":"unconfirmed","absent":false}"#,
            ),
        ] {
            assert_eq!(serde_json::to_string(&evidence).unwrap(), json);
            assert_eq!(serde_json::from_str::<Evidence>(json).unwrap(), evidence);
        }
    }

    /// An ACP agent's history can't be read: what the agent did with the
    /// prompt is all there is to go by.
    #[test]
    fn what_an_acp_agent_did_with_the_prompt_decides() {
        let unreadable = |output| AttemptFacts {
            unreadable_store: true,
            ..facts(None, output)
        };
        for outcome in [rejected(), Some(DispatchOutcome::Accepted)] {
            // Nothing came of it.
            let again = sends(outcome.clone(), unreadable(false), false).unwrap();
            assert_eq!(again.native, text("fix it"));
            assert!(again.resend);
            // It was at work already.
            let worked = sends(outcome, unreadable(true), false).unwrap();
            assert_eq!(worked.native, text(CONTINUATION_MESSAGE));
            assert_eq!(worked.fresh, text(CONTINUATION_MESSAGE));
            assert!(!worked.resend);
        }
        // OpenCode keeps a prompt that fails.
        let keeps = AttemptFacts {
            recorded: Some(true),
            ..unreadable(false)
        };
        let kept = sends(rejected(), keeps, false).unwrap();
        assert_eq!(kept.native, text(CONTINUATION_MESSAGE));
        assert_eq!(kept.fresh, text("fix it"));
        assert!(!kept.resend);
        for outcome in [None, Some(DispatchOutcome::Unknown)] {
            assert_eq!(sends(outcome.clone(), unreadable(false), false), None);
            let asked = sends(outcome, unreadable(false), true).unwrap();
            assert_eq!(asked.native, text("fix it"));
        }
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
        let lost = [
            BackgroundWork::new(BackgroundTaskKind::Agent, "Review the parser"),
            BackgroundWork::new(BackgroundTaskKind::Shell, "pnpm dev"),
        ];
        let restarted = after_restart(true, &[]);
        let work_lost = after_restart(false, &lost);
        for (fixture, message) in [
            (
                fixture!("item.user_message_continuation.json"),
                CONTINUATION_MESSAGE,
            ),
            (fixture!("item.user_message_reset.json"), RESET_MESSAGE),
            (
                fixture!("item.user_message_restart.json"),
                restarted.as_str(),
            ),
            (
                fixture!("item.user_message_restart_work.json"),
                work_lost.as_str(),
            ),
        ] {
            let item: Item = serde_json::from_str(fixture).unwrap();
            let ItemBody::UserMessage { content, .. } = item.body else {
                panic!("not a user message");
            };
            let known = UserBlock::Text {
                text: message.to_owned(),
            };
            assert_eq!(content.last(), Some(&known));
            assert_eq!(own_text(message), None);
        }
    }

    #[test]
    fn a_message_of_the_users_stays_theirs() {
        for text in [
            "",
            "Go on",
            "Why was Codeg restarted, and your last turn was cut off.",
            // What the button sends: the user pressed it.
            "Codeg was restarted and the last turn was cut off. Before repeating anything, check.",
        ] {
            assert_eq!(own_text(text), Some(text));
        }
    }

    #[test]
    fn a_turn_the_agent_started_is_told_to_go_on() {
        for message in [CONTINUATION_MESSAGE, RESET_MESSAGE] {
            let delivery = delivery(None, AttemptFacts::default());
            let next = continuation(delivery, false, message).unwrap();
            assert_eq!(next.native, text(message));
            assert_eq!(next.fresh, text(message));
        }
    }

    #[test]
    fn a_prompt_that_never_arrived_goes_again_on_the_same_source_too() {
        for (outcome, recorded, native) in [
            (rejected(), None, "fix it"),
            (Some(DispatchOutcome::Accepted), Some(true), RESET_MESSAGE),
        ] {
            let delivery = delivery(Some(&sent(outcome)), facts(recorded, false));
            let next = continuation(delivery, false, RESET_MESSAGE).unwrap();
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
