//! Item-ID mapping for ZCode, for its native driver and its history.
//!
//! Proven against the ZCode 4.2.1 recordings
//! (`codeg-acp/tests/recordings/zcode/4.2.1/`): the rows a conversation is
//! shown as, and the database it left (`transcript/zcode-db.json`), which is
//! what [`crate::parsers::zcode`] reads.
//!
//! # Format
//!
//! `<segment>:zcode:<session>:<ref>`. `<session>` is the ZCode session the item
//! belongs to (`sess_…`; a sub-agent's items use its own session's id), `<ref>`
//! one of:
//!
//! | `<ref>` | item | live row | history |
//! |---|---|---|---|
//! | `<msg>` | a user message | `userInput`, its `entityId` | `message.id` |
//! | `<msg>:text:<n>` | the `n`-th text of a reply | `assistantText`, its `entityId`, and how many of that message's come before it | the `text` part's place among the message's |
//! | `<msg>:reasoning:<n>` | its `n`-th reasoning | `reasoning`, the same | the `reasoning` part's place |
//! | `tool:<call>` | a tool call | `toolCall`, its `toolCallId` | the `tool` part's `callID` |
//! | `compact:<operation>` | a compaction | the `compact` marker's `entityId` | the part's `operationId` |
//! | `goal:<card>` | a goal's card, see [`crate::parsers::zcode::rows`] | derived from the rows and the goal | the same |
//! | `<turn>:error` | what ended the turn | the turn's `turnHeader` | the failed reply's `error` |
//! | `job:<work>@<ms>` | background work, live only | its `workId` and start | never |
//!
//! `<turn>` is ZCode's name for the turn: the id of the message that began it.
//! A compaction the user asked for has none, so ZCode calls its turn `turn_…`,
//! which the database doesn't say of it: history takes the id of the message the
//! compaction is in.
//!
//! Why these references:
//! - `message.id` is a primary key. A fork copies its parent's messages under
//!   new ids, and gives the calls new ones, too.
//! - A reply may have several texts, with calls between them, and each is a row
//!   of its own. A row has no number among them, but its message's rows come in
//!   the order of its parts. An empty part has no row; one of only whitespace has
//!   one, and counts, but makes no item.
//! - When the model hits its output limit in the middle of a text, ZCode has it go
//!   on, and shows what the next message begins with in the same row, which then
//!   is that next message's. The item goes along (`item.rebind`), so it ends up
//!   under the last message on both sides.
//! - The reply an error ended isn't named by any row, but its turn is.
//!
//! An item needs content: an empty or blank text makes none on either side.

use codeg_protocol::agent::ItemId;

/// What an item is, by ZCode's own ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemRef<'a> {
    User { message_id: &'a str },
    Text { message_id: &'a str, nth: usize },
    Reasoning { message_id: &'a str, nth: usize },
    Call { call_id: &'a str },
    Compaction { operation_id: &'a str },
    Goal { card: &'a str },
    Error { turn: &'a str },
}

/// The id of an item of `session`, in the segment `segment`.
pub fn item_id(segment: &str, session: &str, item: ItemRef<'_>) -> ItemId {
    let reference = match item {
        ItemRef::User { message_id } => message_id.to_owned(),
        ItemRef::Text { message_id, nth } => format!("{message_id}:text:{nth}"),
        ItemRef::Reasoning { message_id, nth } => format!("{message_id}:reasoning:{nth}"),
        ItemRef::Call { call_id } => format!("tool:{call_id}"),
        ItemRef::Compaction { operation_id } => format!("compact:{operation_id}"),
        ItemRef::Goal { card } => format!("goal:{card}"),
        ItemRef::Error { turn } => format!("{turn}:error"),
    };
    ItemId::new(format!("{segment}:zcode:{session}:{reference}"))
}

/// The id of background work. The same work may run again under its name, and
/// is another item then: `started_ms` tells them apart.
pub fn job_item_id(segment: &str, session: &str, work_id: &str, started_ms: i64) -> ItemId {
    ItemId::new(format!("{segment}:zcode:{session}:job:{work_id}@{started_ms}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_names_the_segment_the_session_and_the_row() {
        let id = |item| item_id("s0", "sess_a", item);
        let expected = [
            (ItemRef::User { message_id: "msg_1" }, "msg_1"),
            (ItemRef::Text { message_id: "msg_2", nth: 1 }, "msg_2:text:1"),
            (
                ItemRef::Reasoning {
                    message_id: "msg_2",
                    nth: 0,
                },
                "msg_2:reasoning:0",
            ),
            (ItemRef::Call { call_id: "toolu_1" }, "tool:toolu_1"),
            (ItemRef::Compaction { operation_id: "cmp_1" }, "compact:cmp_1"),
            (ItemRef::Goal { card: "msg_1" }, "goal:msg_1"),
            (ItemRef::Error { turn: "msg_1" }, "msg_1:error"),
        ];
        for (item, reference) in expected {
            assert_eq!(id(item).as_str(), format!("s0:zcode:sess_a:{reference}"));
        }
        let job = job_item_id("s0", "sess_a", "exec_1", 17);
        assert_eq!(job.as_str(), "s0:zcode:sess_a:job:exec_1@17");
    }
}
