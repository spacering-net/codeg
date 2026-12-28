//! A stop as its row holds it, read once and worked on.

use chrono::{DateTime, Utc};
use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{
    AgentInstanceId, ConversationStop, Failure, OutReason, StopAction, StopOwner, StopPhase, TurnId,
};
use serde::{Deserialize, Serialize};

use super::continuation::{continuation, Delivery, Evidence, CONTINUATION_MESSAGE};
use crate::db::error::DbError;
use crate::db::service::conversation_stop_service::{
    evidence_of, failure_of, input_of, instance_of, owner_of, reason_of, Model, NewStop, StopState,
};
use crate::driver::TurnRef;

/// How often a wait may begin again because the source is still used up.
const RENEWALS: u32 = 2;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Stop {
    pub(super) conversation_id: i32,
    pub(super) attempt_id: String,
    /// The source it stopped on.
    pub(super) instance: AgentInstanceId,
    pub(super) reason: OutReason,
    pub(super) until: Option<DateTime<Utc>>,
    pub(super) failure: Option<Failure>,
    /// The message that was on its way.
    pub(super) input: Option<Vec<PromptInputBlock>>,
    pub(super) owner: Option<StopOwner>,
    pub(super) unattended: bool,
    pub(super) memo: Memo,
}

/// What is kept with the row beside its columns.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Memo {
    /// How far the message got; `None`: it can't be told.
    pub(super) evidence: Option<Evidence>,
    /// What it was dispatched as: sent again it is the same message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) op_id: Option<String>,
    /// The sources tried since the last one that worked.
    pub(super) tried: Vec<AgentInstanceId>,
    /// How often it waited since then.
    pub(super) waits: u32,
    /// The user answered: what isn't certain may go out too.
    pub(super) asked: bool,
    /// The source can't read the conversation as it was given.
    pub(super) unreadable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) answer: Option<StopAction>,
    /// Why the last answer didn't work.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<String>,
}

/// The name an answer gives an attempt.
pub(super) fn attempt_id(turn: &TurnRef) -> String {
    format!("{}/{}", turn.turn_id, turn.attempt)
}

/// Whether the stop `attempt_id` is about a turn `turn_id`.
pub(super) fn is_of_turn(attempt_id: &str, turn_id: &TurnId) -> bool {
    attempt_id
        .rsplit_once('/')
        .is_some_and(|(turn, _)| turn == turn_id.as_str())
}

impl Stop {
    /// `None` for a row of an agent this version doesn't know.
    pub(super) fn of(row: &Model) -> Option<Self> {
        Some(Self {
            conversation_id: row.conversation_id,
            attempt_id: row.attempt_id.clone(),
            instance: instance_of(row)?,
            reason: reason_of(row),
            until: row.until,
            failure: failure_of(row),
            input: input_of(row),
            owner: owner_of(row),
            unattended: row.unattended,
            memo: evidence_of(row).unwrap_or_default(),
        })
    }

    pub(super) fn row(&self, state: StopState) -> Result<NewStop, DbError> {
        let input = self.input.as_ref().map(serde_json::to_value).transpose();
        Ok(NewStop {
            conversation_id: self.conversation_id,
            attempt_id: self.attempt_id.clone(),
            instance: self.instance.clone(),
            reason: self.reason,
            until: self.until,
            state,
            failure: self.failure.clone(),
            input: input.map_err(|error| DbError::Validation(format!("input: {error}")))?,
            evidence: Some(self.memo.json()),
            owner: self.owner.clone(),
            unattended: self.unattended,
        })
    }

    pub(super) fn is_of_turn(&self, turn_id: &TurnId) -> bool {
        is_of_turn(&self.attempt_id, turn_id)
    }

    /// The message, and how far it got.
    pub(super) fn delivery(&self) -> Delivery {
        Delivery {
            evidence: self.memo.evidence.unwrap_or(Evidence::Unconfirmed { absent: false }),
            input: self.input.clone(),
        }
    }

    /// Whether it may go on without the user's word: nothing is sent twice.
    pub(super) fn is_certain(&self) -> bool {
        let asked = self.memo.asked;
        continuation(self.delivery(), asked, CONTINUATION_MESSAGE).is_some()
    }

    /// Whether it can wait, as of `now`: until a time that is known, not for
    /// ever, and no longer than until its automation is due again.
    pub(super) fn can_wait(&self, now: DateTime<Utc>) -> bool {
        let Some(until) = self.until.filter(|until| *until > now) else {
            return false;
        };
        let in_time = match &self.owner {
            Some(StopOwner::AutomationRun {
                next_at: Some(next_at),
                ..
            }) => until < *next_at,
            _ => true,
        };
        in_time && self.memo.waits <= RENEWALS && self.is_certain()
    }

    /// Whether its automation is due again: this run holds the next one up.
    pub(super) fn is_late(&self, now: DateTime<Utc>) -> bool {
        match &self.owner {
            Some(StopOwner::AutomationRun {
                next_at: Some(next_at),
                ..
            }) => *next_at <= now,
            _ => false,
        }
    }

    /// The user answered: their word stands in for what isn't certain, and
    /// what was waited for before no longer counts.
    pub(super) fn said(&mut self, action: &StopAction) {
        self.memo.asked = true;
        self.memo.waits = 0;
        self.memo.error = None;
        self.memo.answer = Some(action.clone());
    }

    /// What the agent said, for whoever is told that the work ended.
    pub(super) fn failure_text(&self) -> String {
        match &self.failure {
            Some(failure) => failure.message.clone(),
            None => "the connection can't be used any more".to_owned(),
        }
    }

    /// As lists show it: without what it can go on with.
    pub(super) fn shown(&self, state: StopState) -> ConversationStop {
        ConversationStop {
            conversation_id: self.conversation_id,
            attempt_id: self.attempt_id.clone(),
            instance: self.instance.clone(),
            reason: self.reason,
            until: self.until,
            phase: match state {
                StopState::Asking => StopPhase::Asking,
                StopState::Waiting => StopPhase::Waiting,
                StopState::Taken => StopPhase::Taken,
            },
            answer: self.memo.answer.clone().filter(|_| state == StopState::Taken),
            failure: self.failure.clone(),
            error: self.memo.error.clone().filter(|_| state == StopState::Asking),
            owner: self.owner.clone(),
            offers: Vec::new(),
            running_tasks: Vec::new(),
        }
    }
}

impl Memo {
    pub(super) fn json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;

    fn stop() -> Stop {
        Stop {
            conversation_id: 1,
            attempt_id: "a/turn/2".to_owned(),
            instance: "codex@work".parse().unwrap(),
            reason: OutReason::UsageLimit,
            until: Some(Utc::now() + Duration::hours(2)),
            failure: None,
            input: None,
            owner: None,
            unattended: true,
            memo: Memo {
                evidence: Some(Evidence::Recorded { answered: true }),
                ..Memo::default()
            },
        }
    }

    #[test]
    fn an_attempt_is_named_after_its_turn() {
        let turn = TurnRef {
            turn_id: TurnId::new("a/turn"),
            attempt: 2,
        };
        assert_eq!(attempt_id(&turn), "a/turn/2");
        assert!(stop().is_of_turn(&turn.turn_id));
        assert!(!stop().is_of_turn(&TurnId::new("turn")));
    }

    #[test]
    fn a_wait_needs_a_time_that_is_in_reach() {
        let now = Utc::now();
        assert!(stop().can_wait(now));
        let unknown = Stop {
            until: None,
            ..stop()
        };
        assert!(!unknown.can_wait(now));
        assert!(!stop().can_wait(now + Duration::hours(3)), "it is over");

        let run = |next_at| Stop {
            owner: Some(StopOwner::AutomationRun { run_id: 1, next_at }),
            ..stop()
        };
        assert!(run(None).can_wait(now));
        assert!(run(Some(now + Duration::hours(3))).can_wait(now));
        assert!(!run(Some(now + Duration::hours(1))).can_wait(now));

        assert!(!run(Some(now + Duration::hours(1))).is_late(now));
        assert!(run(Some(now)).is_late(now));
        assert!(!run(None).is_late(now));
        assert!(!stop().is_late(now));
    }

    #[test]
    fn a_wait_begins_again_twice_and_only_for_what_is_certain() {
        let now = Utc::now();
        let waited = |waits| Stop {
            memo: Memo {
                waits,
                ..stop().memo
            },
            ..stop()
        };
        assert!(waited(2).can_wait(now));
        assert!(!waited(3).can_wait(now));

        let mut uncertain = stop();
        uncertain.memo.evidence = None;
        assert!(!uncertain.can_wait(now));
        uncertain.memo.asked = true;
        assert!(uncertain.can_wait(now), "the user said so");
    }

    /// What a later version wrote, or nothing at all, is a stop that asks.
    #[test]
    fn a_memo_reads_what_is_there() {
        let memo: Memo = serde_json::from_str(r#"{"waits":1,"colour":"red"}"#).unwrap();
        assert_eq!(memo.waits, 1);
        assert_eq!(memo.evidence, None);
        let full = Memo {
            answer: Some(StopAction::Wait),
            error: Some("no".to_owned()),
            ..stop().memo
        };
        assert_eq!(serde_json::from_value::<Memo>(full.json()).unwrap(), full);
    }
}
