//! An async question is an agent message, its answer a user message. Both
//! count for Codex's ordinals, but the transcript has just the question card.
//! Share the card and reply formats with the rollout parser.

use std::collections::HashMap;

use codeg_history::parsers::codex_async_questions::{
    parse_reply, AsyncQuestionCall, AsyncReply, CARD_TOOL_NAME,
};
use codeg_protocol::agent::{AgentEvent, ItemBody, ItemId, ItemStatus};

use super::super::types::{AgentMessageDelivery, AgentMessageItem, ThreadItem, UserInput};
use super::{tool_call, ItemCx, Items, Tracked};

/// Form answers have one plain text block and no dispatch. In particular a
/// prompt or steer quoting the wire format is still the user's own message.
pub(in super::super) fn reply_of(item: &ThreadItem) -> Option<AsyncReply> {
    let ThreadItem::UserMessage(message) = item else {
        return None;
    };
    let [UserInput::Text(text)] = message.content.as_slice() else {
        return None;
    };
    if message.client_id.is_some() || !text.text_elements.is_empty() {
        return None;
    }
    parse_reply(&text.text)
}

#[derive(Debug)]
struct Answer {
    turn: String,
    native_id: String,
    /// `None` once its call id asks something else.
    reply: Option<AsyncReply>,
}

#[derive(Debug)]
struct Card {
    id: ItemId,
    opened: bool,
}

/// Calls are scoped to a thread, not a turn: a late answer starts a new turn.
/// Remember which turn supplied each answer so a rewind can undo it.
#[derive(Debug, Default)]
pub(super) struct Questions {
    calls: HashMap<String, AsyncQuestionCall>,
    cards: HashMap<String, Card>,
    answers: Vec<Answer>,
    /// Only turns whose first message was folded. Rewind needs the earliest
    /// surviving item even if the first draft was retracted and retried.
    after_answer: HashMap<String, Vec<ItemId>>,
}

impl Questions {
    pub(super) fn rebind(&mut self, from: &ItemId, to: &ItemId) {
        let cards = self.cards.values_mut().map(|card| &mut card.id);
        for id in cards.chain(self.after_answer.values_mut().flatten()) {
            if id == from {
                id.clone_from(to);
            }
        }
    }

    /// `id` was retracted, and the next message may get it: it holds no place
    /// among the turn's items any more.
    pub(super) fn retracted(&mut self, id: &ItemId) {
        for order in self.after_answer.values_mut() {
            order.retain(|known| known != id);
        }
    }

    /// `call` asks something else now: what was answered to it before stays on
    /// the earlier card, and never goes onto the new one.
    fn asked_again(&mut self, call: &str) {
        self.cards.remove(call);
        self.calls.remove(call);
        for answer in &mut self.answers {
            if answer.reply.as_ref().is_some_and(|reply| reply.is_to(call)) {
                answer.reply = None;
            }
        }
    }

    /// Refresh only changed cards, in their original turn and position.
    fn refresh(&self, tracked: &mut HashMap<ItemId, Tracked>, calls: &[String]) -> Vec<AgentEvent> {
        let mut events = Vec::new();
        for call in calls {
            let Some(Card { id, .. }) = self.cards.get(call) else {
                continue;
            };
            let Some(entry) = tracked.get_mut(id) else {
                continue;
            };
            let Some(ItemBody::ToolCall(tool)) = &mut entry.body else {
                continue;
            };
            let output = self.calls[call].card_output();
            if tool.output.as_ref() == Some(&output) {
                continue;
            }
            entry.output.clone_from(&output);
            tool.output = Some(output);
            if let Some(item) = entry.item(id) {
                events.push(AgentEvent::ItemUpsert { item });
            }
        }
        events
    }

    pub(super) fn rewind(
        &mut self,
        tracked: &mut HashMap<ItemId, Tracked>,
        turns: &[String],
    ) -> Vec<AgentEvent> {
        self.cards.retain(|_, card| tracked.contains_key(&card.id));
        self.calls.retain(|call, _| self.cards.contains_key(call));
        self.after_answer.retain(|turn, _| !turns.contains(turn));
        let count = self.answers.len();
        self.answers.retain(|answer| !turns.contains(&answer.turn));
        if count == self.answers.len() {
            return Vec::new();
        }
        for call in self.calls.values_mut() {
            call.clear_answers();
        }
        for reply in self
            .answers
            .iter()
            .filter_map(|answer| answer.reply.as_ref())
        {
            let _ = reply.apply(&mut self.calls);
        }
        let mut calls: Vec<_> = self.calls.keys().cloned().collect();
        calls.sort();
        self.refresh(tracked, &calls)
    }
}

impl Items {
    /// A todo or a delta can be the first thing seen after the hidden reply.
    pub(super) fn remember_after_answer(&mut self, cx: &ItemCx<'_>, id: &ItemId) {
        if let Some(order) = self
            .questions
            .get_mut(cx.thread)
            .and_then(|q| q.after_answer.get_mut(cx.native_turn))
        {
            if !self.tracked.contains_key(id) {
                order.push(id.clone());
            }
        }
    }

    /// A rejoin can see the answer before it lists the question. Project
    /// both in order once their durable ids are known, without opening forms.
    pub(in super::super) fn restore_questions(
        &mut self,
        cx: &ItemCx<'_>,
        items: &[ThreadItem],
    ) -> Vec<AgentEvent> {
        let mut events = Vec::new();
        for item in items {
            let reply = reply_of(item);
            if reply.is_some()
                || matches!(item, ThreadItem::AgentMessage(message)
                if message.delivery == Some(AgentMessageDelivery::Async) && super::asks(item))
            {
                events.extend(self.observe_with_reply(cx, item, true, None, reply));
            }
        }
        events
    }

    /// Offer a live question once. A replayed completion may already have a reply.
    pub(in super::super) fn open_question(&mut self, thread: &str, call: &str) -> Option<ItemId> {
        let questions = self.questions.get_mut(thread)?;
        let card = questions.cards.get_mut(call)?;
        if card.opened || questions.calls.get(call)?.has_reply() {
            return None;
        }
        card.opened = true;
        Some(card.id.clone())
    }

    /// A turn opened by an answer has no visible m:0.
    pub(in super::super) fn rewind_anchor(&self, thread: &str, turn: &str) -> ItemId {
        self.questions
            .get(thread)
            .and_then(|q| q.after_answer.get(turn))
            .and_then(|ids| ids.iter().find(|id| self.tracked.contains_key(id)))
            .cloned()
            .unwrap_or_else(|| self.first_message_id(thread, turn))
    }

    pub(super) fn question_card(
        &mut self,
        thread: &str,
        id: &ItemId,
        message: &AgentMessageItem,
    ) -> Option<ItemBody> {
        if message.delivery != Some(AgentMessageDelivery::Async) {
            return None;
        }
        let asked = message.questions.as_ref()?;
        let call = AsyncQuestionCall::from_questions(
            asked
                .iter()
                .map(|q| (q.title.as_str(), q.options.clone().unwrap_or_default())),
        )?;
        let questions = self.questions.entry(thread.to_owned()).or_default();
        // Codex may use a call id again in another turn. The newest question
        // has it then, as in history.
        if questions
            .cards
            .get(&message.id)
            .is_some_and(|card| card.id != *id)
        {
            let shown = self.tracked.get(id).and_then(|known| known.body.as_ref());
            if let Some(card) = shown.filter(|body| matches!(body, ItemBody::ToolCall(_))) {
                // The earlier question, listed again.
                return Some(card.clone());
            }
            questions.asked_again(&message.id);
        }
        questions
            .cards
            .entry(message.id.clone())
            .or_insert_with(|| Card {
                id: id.clone(),
                opened: false,
            });
        // A repeated completion (a resync) must keep the answers already seen.
        let call = questions.calls.entry(message.id.clone()).or_insert(call);
        let mut tool = tool_call(CARD_TOOL_NAME, call.card_input(), None);
        tool.output = Some(call.card_output());
        Some(ItemBody::ToolCall(Box::new(tool)))
    }

    /// A matched reply changes only the question. Without a matching call,
    /// keep a readable question and answer, as the rollout parser does.
    pub(super) fn answer_question(
        &mut self,
        cx: &ItemCx<'_>,
        id: &ItemId,
        native_id: &str,
        reply: AsyncReply,
    ) -> Result<Vec<AgentEvent>, String> {
        let first = *id == self.first_message_id(cx.thread, cx.native_turn);
        let questions = self.questions.entry(cx.thread.to_owned()).or_default();
        if questions
            .answers
            .iter()
            .any(|answer| answer.turn == cx.native_turn && answer.native_id == native_id)
        {
            return Ok(Vec::new());
        }
        let calls = reply.apply(&mut questions.calls)?;
        if first {
            questions
                .after_answer
                .entry(cx.native_turn.to_owned())
                .or_default();
        }
        questions.answers.push(Answer {
            turn: cx.native_turn.to_owned(),
            native_id: native_id.to_owned(),
            reply: Some(reply),
        });
        let mut events = Vec::new();
        // A rejoin may have shown the readable fallback before it listed
        // the question. Take just that item back, keeping the ordinal.
        if self.tracked.remove(id).is_some() {
            events.push(AgentEvent::ItemClose {
                item_id: id.clone(),
                status: ItemStatus::Retracted,
            });
        }
        events.extend(questions.refresh(&mut self.tracked, &calls));
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drivers::codex::types::Turn;
    use codeg_protocol::agent::{Item, ToolCanonical, TurnId, UserBlock};
    use serde_json::{json, Value};

    fn question() -> ThreadItem {
        serde_json::from_value(json!({
            "type":"agentMessage", "id":"ask", "delivery":"async",
            "text":"Where?\n- Test\n- Production\n\nAny notes?",
            "questions":[{"title":"Where?", "options":["Test","Production"]}, {"title":"Any notes?"}]
        })).unwrap()
    }

    fn answer() -> ThreadItem {
        let rows = json!([
            {"questionItemId":json!(["request_user_input_async","ask",0]).to_string(),"question":"Where?","answer":"Test"},
            {"questionItemId":json!(["request_user_input_async","ask",1]).to_string(),"question":"Any notes?","answer":"After lunch"}
        ]);
        let text = format!(
            "<send_user_message_question_reply>\n{rows}\n</send_user_message_question_reply>"
        );
        serde_json::from_value(
            json!({"type":"userMessage","id":"answer","content":[UserInput::text(text)]}),
        )
        .unwrap()
    }

    fn output(event: &AgentEvent, id: &str) -> Value {
        let AgentEvent::ItemUpsert { item } = event else {
            panic!("{event:?}")
        };
        assert_eq!(item.id, ItemId::new(id));
        let ItemBody::ToolCall(call) = &item.body else {
            panic!("{item:?}")
        };
        assert_eq!(call.canonical, ToolCanonical::Question);
        serde_json::from_str(call.output.as_ref().unwrap()).unwrap()
    }

    #[test]
    fn a_late_answer_survives_replay_but_not_rewind() {
        let mut items = Items::new("s");
        let turns: Vec<Turn> = serde_json::from_value(json!([
            {"id":"a", "status":"completed","items":[question()]},
            {"id":"b", "status":"completed","items":[answer(),{"type":"agentMessage","id":"next","text":"Done."}]}
        ])).unwrap();
        let events = items.replay_turns("t", &turns, |turn| Some(TurnId::new(turn.id.clone())));
        assert_eq!(events.len(), 3, "{events:#?}");
        let card = "s:codex:t:a:m:0";
        assert_eq!(output(&events[0], card), json!({"answers":{}}));
        assert_eq!(
            output(&events[1], card),
            json!({"answers":{
                "question_0":{"answers":["Test"]},"question_1":{"answers":["user_note: After lunch"]}
            }})
        );
        assert!(
            matches!(&events[1], AgentEvent::ItemUpsert{item} if item.turn_id==Some(TurnId::new("a")))
        );
        assert!(
            matches!(&events[2], AgentEvent::ItemUpsert{item} if item.id==ItemId::new("s:codex:t:b:m:1"))
        );
        assert!(items.replay_turns("t", &turns, |_| None).is_empty());
        assert_eq!(
            items.rewind_anchor("t", "b"),
            ItemId::new("s:codex:t:b:m:1")
        );
        let restored = items.forget_turns("t", &["b".to_owned()]);
        assert_eq!(restored.len(), 1);
        assert_eq!(output(&restored[0], card), json!({"answers":{}}));
    }

    #[test]
    fn a_joined_question_updates_its_durable_id_and_only_its_thread() {
        let mut items = Items::new("s");
        let cx = ItemCx::new("t", "a", None);
        items.observe(&cx, &question(), true, None);
        let prompt =
            serde_json::from_value(json!({"type":"userMessage","id":"prompt","content":[]}))
                .unwrap();
        items.turn_listed("t", "a", &[prompt, question()]);
        let other = ItemCx::new("other", "a", None);
        let fallback = items.observe(&other, &answer(), true, None);
        let [AgentEvent::ItemUpsert {
            item:
                Item {
                    body: ItemBody::UserMessage { content, .. },
                    ..
                },
        }] = fallback.as_slice()
        else {
            panic!("{fallback:?}")
        };
        assert!(
            matches!(content.as_slice(),[UserBlock::Text{text}] if text=="> Where?\n\nTest\n\n> Any notes?\n\nAfter lunch")
        );
        let update = items.observe(&cx, &answer(), true, None);
        assert_eq!(
            output(&update[0], "s:codex:t:a:m:1")["answers"]["question_0"]["answers"],
            json!(["Test"])
        );
        assert!(items.observe(&cx, &answer(), true, None).is_empty());
        assert!(items.observe(&cx, &question(), true, None).is_empty());
    }

    #[test]
    fn an_answer_interrupting_a_draft_keeps_the_rollout_ordinals() {
        let mut items = Items::new("s");
        let cx = ItemCx::new("t", "a", None);
        items.turn_started("t", "a");
        items.observe(&cx, &question(), true, None);
        let prose = |id: &str, text: &str| {
            serde_json::from_value(json!({"type":"agentMessage", "id":id, "text":text})).unwrap()
        };
        items.observe(&cx, &prose("draft", "Working"), false, None);
        items.observe(&cx, &answer(), true, None);
        let done = prose("next", "Done.");
        items.observe(&cx, &done, true, None);
        // Codex never completes the interrupted draft or writes it to disk.
        let settled = items.settle_turn("t", "a", ItemStatus::Completed);
        let id = |i| ItemId::new(format!("s:codex:t:a:m:{i}"));
        assert!(
            matches!(&settled[0], AgentEvent::ItemClose {item_id, status: ItemStatus::Retracted} if *item_id == id(1))
        );
        assert!(
            matches!(settled.last(), Some(AgentEvent::ItemRebind{from,to}) if *from==id(3) && *to==id(2))
        );
        let replay = [question(), answer(), done];
        assert!(items.turn_listed("t", "a", &replay).is_empty());
        for item in replay {
            assert!(items.observe(&cx, &item, true, None).is_empty());
        }
    }

    #[test]
    fn a_call_id_used_again_asks_a_question_of_its_own() {
        let mut items = Items::new("s");
        let first = ItemCx::new("t", "a", None);
        items.turn_started("t", "a");
        items.observe(&first, &question(), true, None);
        assert!(items.open_question("t", "ask").is_some());
        items.observe(&first, &answer(), true, None);

        let again: ThreadItem = serde_json::from_value(json!({
            "type":"agentMessage", "id":"ask", "delivery":"async", "text":"When?",
            "questions":[{"title":"When?", "options":["Now","Later"]}]
        }))
        .unwrap();
        let second = ItemCx::new("t", "b", None);
        items.turn_started("t", "b");
        let asked = items.observe(&second, &again, true, None);
        assert_eq!(output(&asked[0], "s:codex:t:b:m:0"), json!({"answers":{}}));
        assert!(
            matches!(&asked[0], AgentEvent::ItemUpsert { item } if matches!(&item.body,
            ItemBody::ToolCall(call)
                if call.input.as_ref().unwrap()["questions"][0]["question"] == "When?"))
        );
        assert_eq!(
            items.open_question("t", "ask"),
            Some(ItemId::new("s:codex:t:b:m:0"))
        );
        // Listed again, neither the earlier question nor its answer changes
        // anything.
        assert!(items.observe(&first, &question(), true, None).is_empty());
        assert!(items.observe(&first, &answer(), true, None).is_empty());
    }

    #[test]
    fn a_retracted_draft_leaves_its_place_after_an_answer() {
        let mut items = Items::new("s");
        items.turn_started("t", "a");
        items.observe(&ItemCx::new("t", "a", None), &question(), true, None);
        let cx = ItemCx::new("t", "b", None);
        items.turn_started("t", "b");
        items.observe(&cx, &answer(), true, None);
        items.text_delta(&cx, "agentMessage", "draft", "Working");
        items.retract_drafts("t", "b");
        items.plan_updated(&cx, &[]);
        let steer = serde_json::from_value(json!({"type":"userMessage","id":"steer","content":[]}))
            .unwrap();
        // It gets the draft's number, but the todo list is before it.
        items.observe(&cx, &steer, true, None);
        assert!(items.tracked.contains_key(&ItemId::new("s:codex:t:b:m:1")));
        let todo = items.live_id("t", "b", "todo", super::super::TURN_PLAN_ID);
        assert_eq!(items.rewind_anchor("t", "b"), todo);
    }

    #[test]
    fn joining_after_a_reply_replaces_its_fallback_once() {
        let mut items = Items::new("s");
        let cx = ItemCx::new("t", "a", None);
        let fallback = items.observe(&cx, &answer(), true, None);
        assert!(matches!(&fallback[..], [AgentEvent::ItemUpsert { item }]
            if matches!(item.body, ItemBody::UserMessage { .. })));
        let listed = [question(), answer()];
        let rebinds = items.turn_listed("t", "a", &listed);
        assert!(matches!(&rebinds[..], [AgentEvent::ItemRebind { to, .. }]
            if *to == ItemId::new("s:codex:t:a:m:1")));
        let restored = items.restore_questions(&cx, &listed);
        assert_eq!(restored.len(), 3, "{restored:#?}");
        assert!(matches!(&restored[1],
            AgentEvent::ItemClose { item_id, status: ItemStatus::Retracted }
            if *item_id == ItemId::new("s:codex:t:a:m:1")));
        assert_eq!(
            output(&restored[2], "s:codex:t:a:m:0")["answers"]["question_0"]["answers"],
            json!(["Test"])
        );
        assert!(items.restore_questions(&cx, &listed).is_empty());
        assert!(items.open_question("t", "ask").is_none());
    }

    #[test]
    fn a_literal_prompt_or_an_attachment_never_becomes_a_card_answer() {
        let ThreadItem::UserMessage(mut msg) = answer() else {
            unreachable!()
        };
        msg.client_id = Some("user-op".into());
        assert!(reply_of(&ThreadItem::UserMessage(msg.clone())).is_none());
        msg.client_id = None;
        msg.content.push(
            serde_json::from_value(json!({"type":"image","url":"data:image/png;base64,YQ=="}))
                .unwrap(),
        );
        assert!(reply_of(&ThreadItem::UserMessage(msg)).is_none());
    }
}
