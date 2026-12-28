//! claude driver: a compaction of the session's context, as an item.
//!
//! The CLI says `system/status{status: "compacting"}` when one starts,
//! `system/status{compact_result}` when it is over, then (when it worked) the
//! `system/compact_boundary` its transcript records and the summary it goes on
//! from, as a synthetic `user` frame. History makes one item of the boundary
//! and the summary. The bodies of a finished compaction are built here by the
//! same parser and converter, so a live session and the transcript read back
//! show one divider under one id.
//!
//! [`super::items::Items`] keeps the open one and gives it its ids.

use std::path::PathBuf;

use codeg_history::history_events::{events_from_messages, NativeIds, NoHooks};
use codeg_history::models::ContentBlock;
use codeg_history::parsers::claude::{
    extract_user_content, ClaudeRecordAccumulator, CONTEXT_CONTINUATION_PREFIX,
};
use codeg_protocol::agent::{AgentEvent, Item, ItemBody};
use codeg_protocol::models::agent::AgentType;
use serde_json::{json, Value};

/// The frame name history gives a compaction.
const FRAME: &str = "context_compaction";

/// The session's latest compaction, until its turn ends or its summary came.
#[derive(Debug)]
pub(super) struct Compaction {
    pub(super) item: Item,
    /// The CLI said it worked; its boundary follows.
    pub(super) succeeded: bool,
    /// Its `compact_boundary` frame, once that came: the item is settled, and
    /// only its summary is still to come.
    pub(super) boundary: Option<Value>,
}

impl Compaction {
    /// Neither its boundary nor its failure came yet.
    pub(super) fn is_open(&self) -> bool {
        self.boundary.is_none()
    }
}

/// The body of a compaction with no boundary: running, or, with `outcome`,
/// over without one (`("error", <why>)`, `("cancelled", true)`).
pub(super) fn unfinished(outcome: Option<(&str, Value)>) -> ItemBody {
    let mut compaction = json!({ "version": 1 });
    if let Some((key, value)) = outcome {
        compaction[key] = value;
    }
    ItemBody::Unmodelled {
        frame: FRAME.to_string(),
        payload: Some(json!({ "meta": { "contextCompaction": compaction } })),
        truncated: false,
    }
}

/// The body history gives the compaction `boundary` (a `compact_boundary`
/// frame) records, with the summary the `user` frame `summary` carries.
pub(super) fn finished(boundary: &Value, summary: Option<&Value>) -> Option<ItemBody> {
    let field = |key: &str| boundary.pointer(&format!("/compact_metadata/{key}"));
    // The transcript's record of the same boundary.
    let mut records = ClaudeRecordAccumulator::new(PathBuf::new());
    records.feed_value(json!({
        "type": "system",
        "subtype": "compact_boundary",
        "uuid": boundary.get("uuid"),
        "compactMetadata": {
            "trigger": field("trigger"),
            "preTokens": field("pre_tokens"),
            "postTokens": field("post_tokens"),
            "durationMs": field("duration_ms"),
        },
    }));
    if let Some(summary) = summary {
        records.feed_value(json!({
            "type": "user",
            "uuid": summary.get("uuid"),
            "isCompactSummary": true,
            "message": summary.get("message"),
        }));
    }
    let kind = AgentType::ClaudeCode;
    events_from_messages(kind, "", "", &records.messages, &NativeIds { kind }, &NoHooks)
        .into_iter()
        .find_map(|event| match event {
            AgentEvent::ItemUpsert { item } if is_compaction(&item.body) => Some(item.body),
            _ => None,
        })
}

fn is_compaction(body: &ItemBody) -> bool {
    matches!(body, ItemBody::Unmodelled { frame, .. } if frame == FRAME)
}

/// Whether the `user` frame `raw` is the summary a compaction goes on from.
pub(super) fn is_summary(raw: &Value) -> bool {
    extract_user_content(raw).iter().any(|block| match block {
        ContentBlock::Text { text } => text.starts_with(CONTEXT_CONTINUATION_PREFIX),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The frames the CLI wrote around a `/compact` (2.1.358).
    fn recorded() -> Vec<Value> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/recordings/claude/2.1.358/compaction/wire.ndjson");
        std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|record| record["dir"] == "a2c")
            .map(|record| record["line"].clone())
            .collect()
    }

    #[test]
    fn a_recorded_compaction_gives_its_boundary_and_its_summary() {
        let frames = recorded();
        let at = |found: &dyn Fn(&Value) -> bool| frames.iter().position(found).unwrap();
        let over = at(&|frame| frame["compact_result"] == "success");
        let boundary = at(&|frame| frame["subtype"] == "compact_boundary");
        let summary = at(&is_summary);
        assert!(over < boundary && boundary < summary);
        assert_eq!(frames.iter().filter(|frame| is_summary(frame)).count(), 1);

        let body = finished(&frames[boundary], Some(&frames[summary]));
        let Some(ItemBody::Unmodelled {
            frame,
            payload: Some(payload),
            ..
        }) = body
        else {
            panic!("not a compaction: {body:?}");
        };
        assert_eq!(frame, FRAME);
        let compaction = &payload["meta"]["contextCompaction"];
        assert_eq!(compaction["trigger"], "manual");
        assert_eq!(compaction["preTokens"], 20943);
        assert_eq!(compaction["postTokens"], 3200);
        assert!(payload.to_string().contains("HERON-7"), "the summary");
    }
}
