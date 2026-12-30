//! What an ACP agent says of the message that takes a conversation to it.
//!
//! Its output names no message, so none of that shows that it has this one: only
//! its answer does, which comes with the end of the turn, or the message coming
//! back with its id in it ([`crate::acp::prompt_receipt`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{DispatchOutcome, Failure, FailureClass};
use tokio::sync::watch;

use super::{is_running, not_sent, POLL};
use crate::acp::agent_mentions::render_operation_frame;
use crate::acp::connection::ConnectionCommand;
use crate::acp::prompt_receipt::{PromptReceipt, PromptReceiptSink, ReceiptVia};
use crate::driver::turn::TurnController;
use crate::driver::TurnRef;

/// How long a message whose turn was stopped is waited for: that is answered
/// after the turn's end.
const ANSWER_WAIT: Duration = Duration::from_millis(if cfg!(test) { 500 } else { 10_000 });

/// How long the agent's answer waits for the conversation to be its own.
const SETTLES_WITHIN: Duration = Duration::from_secs(5);

/// What is known of the message. The last of these that was said stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Word {
    NotWritten,
    /// It went out, and the agent said nothing of it yet.
    Written,
    /// It refused it at last, and what it did before that may have been about
    /// something else.
    Unclear,
    Refused,
    Has,
}

struct Listening {
    word: watch::Sender<Word>,
    turns: Arc<TurnController>,
    /// Its sender's own.
    sender: Option<PromptReceipt>,
    /// The agent refused it once, busy with a turn of its own.
    put_off: AtomicBool,
}

#[async_trait]
impl PromptReceiptSink for Listening {
    async fn attempted(&self, _op_id: &str) -> Result<(), String> {
        if let Some(sender) = &self.sender {
            sender.attempted().await?;
        }
        self.word.send_replace(Word::Written);
        Ok(())
    }

    async fn received(&self, _op_id: &str, via: ReceiptVia) {
        if let Some(sender) = &self.sender {
            sender.received(via).await;
        }
        let word = match via {
            ReceiptVia::PromptResponse | ReceiptVia::UserMessageEcho => Word::Has,
            ReceiptVia::PromptRejected if !has_worked(&self.turns) => Word::Refused,
            ReceiptVia::PromptRejected if self.put_off.load(Ordering::SeqCst) => Word::Unclear,
            // What it did before it failed is done.
            ReceiptVia::PromptRejected => Word::Has,
        };
        self.word.send_modify(|known| *known = word.max(*known));
        if word == Word::Has {
            // Whoever hears of the turn's end finds the conversation with this
            // agent.
            let _ = tokio::time::timeout(SETTLES_WITHIN, self.word.closed()).await;
        }
    }

    fn put_off(&self) {
        if let Some(sender) = &self.sender {
            sender.put_off();
        }
        self.put_off.store(true, Ordering::SeqCst);
    }
}

/// Have the agent's word on `command`, a message. The connection goes on with the
/// turn it answers once whoever has the receiver let go of it. `marked`: the
/// message goes with its id, by which the agent can send it back.
pub(super) fn listen(
    command: &mut ConnectionCommand,
    turns: &Arc<TurnController>,
    marked: bool,
) -> Option<watch::Receiver<Word>> {
    let ConnectionCommand::Prompt {
        internal_suffix,
        receipt,
        ..
    } = command
    else {
        return None;
    };
    let (word, heard) = watch::channel(Word::NotWritten);
    let sender = receipt.take();
    let op_id = match &sender {
        // The message has it already.
        Some(sender) => sender.op_id.clone(),
        None => {
            let op_id = uuid::Uuid::new_v4().to_string();
            let frame = render_operation_frame(&op_id).filter(|_| marked);
            internal_suffix.extend(frame.map(|text| PromptInputBlock::Text { text }));
            op_id
        }
    };
    let sink = Arc::new(Listening {
        word,
        turns: Arc::clone(turns),
        sender,
        put_off: AtomicBool::new(false),
    });
    *receipt = Some(PromptReceipt { op_id, sink });
    Some(heard)
}

/// What became of the message `turn` began with, by the agent's word on it.
/// `works` is called while that is still to come, once the agent is at work.
pub(super) async fn came_of(
    turns: &TurnController,
    turn: &TurnRef,
    mut word: watch::Receiver<Word>,
    works: impl Fn(),
) -> DispatchOutcome {
    while *word.borrow() < Word::Unclear && is_running(turns, turn) {
        if has_worked(turns) {
            works();
        }
        tokio::time::sleep(POLL).await;
    }
    let over = turns.status().open.is_none_or(|open| open.turn != *turn);
    if over && *word.borrow() == Word::Written {
        let said = word.wait_for(|word| *word >= Word::Unclear);
        let _ = tokio::time::timeout(ANSWER_WAIT, said).await;
    }
    let known = *word.borrow();
    match known {
        Word::NotWritten => not_sent("the message wasn't written"),
        Word::Written | Word::Unclear => DispatchOutcome::Unknown,
        Word::Has => DispatchOutcome::Accepted,
        Word::Refused => {
            // Why comes with the turn's end.
            while is_running(turns, turn) {
                tokio::time::sleep(POLL).await;
            }
            DispatchOutcome::Rejected {
                failure: failure_of(turns, turn),
            }
        }
    }
}

/// Whether the agent did something in the turn that runs.
fn has_worked(turns: &TurnController) -> bool {
    let sent = turns.status().open.and_then(|open| open.dispatch);
    sent.is_some_and(|sent| sent.outcome == Some(DispatchOutcome::Accepted))
}

/// What `turn` failed on, held or over.
fn failure_of(turns: &TurnController, turn: &TurnRef) -> Failure {
    let status = turns.status();
    let held = status.open.filter(|open| open.turn == *turn);
    let over = status.last_terminal.filter(|last| last.turn == *turn);
    held.and_then(|open| open.deferred?.failure)
        .or_else(|| over?.outcome.failure)
        .unwrap_or_else(|| Failure::new(FailureClass::Request, "the agent refused the message"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::fake::FakeHost;
    use crate::driver::Fence;

    /// An agent busy with a turn of its own streams that into the message it put
    /// off.
    #[tokio::test]
    async fn what_an_agent_did_before_it_took_a_message_shows_nothing_of_it() {
        for (put_off, came) in [
            (false, DispatchOutcome::Accepted),
            (true, DispatchOutcome::Unknown),
        ] {
            let turns = Arc::new(TurnController::new(FakeHost::new(Fence(1)), Fence(1)));
            let mut command = ConnectionCommand::Prompt {
                blocks: Vec::new(),
                user_message: None,
                internal_suffix: Vec::new(),
                reply_token: None,
                receipt: None,
                extension_frames: Vec::new(),
                origin: None,
            };
            let heard = listen(&mut command, &turns, false).expect("a message");
            let ConnectionCommand::Prompt { receipt, .. } = command else {
                unreachable!("it is one still");
            };
            let receipt = receipt.expect("it is listened to");
            let turn = turns.begin_prompt(&receipt.op_id).expect("its turn");
            receipt.attempted().await.unwrap();
            if put_off {
                receipt.put_off();
            }
            turns.record_dispatch(&receipt.op_id, &turn, DispatchOutcome::Accepted);

            let (known, ()) = tokio::join!(
                came_of(&turns, &turn, heard, || ()),
                receipt.received(ReceiptVia::PromptRejected),
            );
            assert_eq!(known, came, "put off: {put_off}");
        }
    }
}
