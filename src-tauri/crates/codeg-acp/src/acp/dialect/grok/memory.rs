//! What the Grok dialect remembers across frames and turns
//! ([`GrokMemory`], kept in the connection's `DialectState`): the ask-user
//! calls it drops, the `spawn_subagent` lifecycle it pairs with grok's
//! sub-agent notifications, the turns its frames name, and the live usage it
//! last reported.

use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::{Map, Value};

use super::usage::GrokUsage;
use crate::acp::dialect::AgentTurns;
use crate::acp::types::AcpEvent;

/// The Grok dialect's memory for one connection.
#[derive(Debug, Default)]
pub(crate) struct GrokMemory {
    /// Grok tool_call ids whose interactive question already renders via the
    /// `_x.ai/ask_user_question` ext bridge (`handle_grok_ask_user_question`).
    /// The redundant native `tool_call` / `tool_call_update` stream for these
    /// is dropped so the card doesn't double-render; tracked by id because a
    /// later status-only update may drop the `x.ai/tool` meta that first
    /// identified it.
    pub(crate) ask_tool_ids: HashSet<String>,
    /// Grok `spawn_subagent` tool_call ids ever announced on this connection
    /// (dedupe for the pending queue + status tracking on meta-less updates).
    pub(crate) spawn_seen: HashSet<String>,
    /// Announced spawn calls not yet paired with a `subagent_spawned`
    /// notification. Grok's ext notifications carry a `subagent_id` but no
    /// `tool_call_id`, so pairing is by matching `(description, subagent_type)`
    /// captured from the launch `rawInput` against the notification's own
    /// fields, first match in stream order — FIFO in the common in-order case
    /// (mirroring the history parser's pairing), while a DELAYED prior-turn
    /// `subagent_spawned` fails the match against a new turn's differently-
    /// described entry instead of stealing its slot. A spawn that FAILS before
    /// pairing is removed so later pairs can't shift; the queue is cleared at
    /// every turn start (staleness bound).
    pub(crate) pending_spawn_ids: VecDeque<GrokPendingSpawn>,
    /// subagent_id → its launching spawn tool_call id, from `subagent_spawned`.
    /// Routes `subagent_progress` ticks (live meta on the Agent card) and the
    /// `subagent_finished` settle; the entry is dropped at finish. NOT cleared
    /// per turn: a child legitimately outlives the turn that launched it.
    pub(crate) subagent_to_call: HashMap<String, String>,
    /// spawn tool_call id → the child's OWN session id (`child_session_id`, or
    /// the subagent id it always equals in practice). Grok runs each sub-agent
    /// as a standalone session that writes its transcript to disk while it
    /// works, so this is what lets the live Agent card offer "open the child's
    /// session" — the only way to watch a blocking child, whose launch call
    /// carries no output until it finishes. Kept (not just emitted once)
    /// because `upsert_tool_call` REPLACES a block's meta: every later
    /// progress tick must re-send it or the id would be dropped. Entry dropped
    /// at finish, alongside `subagent_to_call`.
    pub(crate) call_child_session: HashMap<String, String>,
    /// spawn tool_call id → what a background row needs that the pairing
    /// throws away: the launch's description and when it paired. Entry
    /// dropped at finish, alongside `subagent_to_call`.
    pub(crate) spawn_identity: HashMap<String, GrokSpawnIdentity>,
    /// Spawn calls that reached a terminal wire status. A `subagent_finished`
    /// for one of these is a BACKGROUND child settling after its launch ack —
    /// the case whose result would otherwise never reach the card live; a
    /// blocking spawn's own completion frame carries the output instead.
    pub(crate) settled_spawn_ids: HashSet<String>,
    /// Spawn calls announced in the CURRENT turn — the only ones whose
    /// `subagent_progress` ticks may emit a live `ToolCallUpdate`. Cleared at
    /// every turn start (with the pending queue): a tick for a PRIOR turn's
    /// background child would otherwise pass the Prompting gate during a later
    /// turn and get appended into that turn's live message as a ghost card
    /// (its real card lives in the promoted history). The settle path
    /// (`subagent_finished` → BackgroundActivity) is unaffected — it targets
    /// promoted turns by design.
    pub(crate) progress_eligible: HashSet<String>,
    /// The turn grok is running on its own, and every turn that is over. Kept
    /// across turns.
    pub(crate) turns: AgentTurns,
    /// The live usage last reported. Kept across turns.
    pub(crate) usage: GrokUsage,
}

/// One announced-but-unpaired Grok `spawn_subagent` call. `description` /
/// `subagent_type` come from the launch `rawInput` and validate the pairing
/// against the `subagent_spawned` notification's own fields (`None` = wildcard,
/// tolerant of older wire shapes).
#[derive(Debug)]
pub(crate) struct GrokPendingSpawn {
    pub(crate) call_id: String,
    pub(crate) description: Option<String>,
    pub(crate) subagent_type: Option<String>,
}

/// See [`GrokMemory::spawn_identity`].
#[derive(Debug, Clone)]
pub(crate) struct GrokSpawnIdentity {
    pub(crate) description: Option<String>,
    pub(crate) started_at_ms: i64,
}

/// The Grok background children still running — paired spawns whose launch
/// call already settled — whole, oldest first: `BackgroundActivity`'s
/// `outstanding_tasks`, keyed by the subagent id their settle carries.
pub(crate) fn grok_outstanding_tasks(
    memory: &GrokMemory,
) -> Vec<crate::acp::types::BackgroundOutstandingTask> {
    let mut out: Vec<_> = memory
        .subagent_to_call
        .iter()
        .filter(|(_, call_id)| memory.settled_spawn_ids.contains(*call_id))
        .map(|(subagent_id, call_id)| {
            let identity = memory.spawn_identity.get(call_id);
            crate::acp::types::BackgroundOutstandingTask {
                task_id: subagent_id.clone(),
                kind: crate::acp::types::BackgroundTaskKind::Agent,
                tool_use_id: Some(call_id.clone()),
                description: identity.and_then(|i| i.description.clone()),
                started_at_ms: identity.map_or(0, |i| i.started_at_ms),
            }
        })
        .collect();
    out.sort_by(|a, b| {
        a.started_at_ms
            .cmp(&b.started_at_ms)
            .then_with(|| a.task_id.cmp(&b.task_id))
    });
    out
}

/// `BackgroundActivity` with no turns and no settle: just the Grok background
/// set as it stands, count and rows together.
pub(crate) fn grok_background_accounting(
    session_id: String,
    memory: &GrokMemory,
    settled: Vec<crate::acp::types::BackgroundSettledInfo>,
) -> AcpEvent {
    let outstanding_tasks = grok_outstanding_tasks(memory);
    AcpEvent::BackgroundActivity {
        session_id,
        turns: Vec::new(),
        outstanding: u32::try_from(outstanding_tasks.len()).unwrap_or(u32::MAX),
        outstanding_tasks,
        settled,
        watermark: 0,
    }
}

/// True when a Grok tool call's ACP `_meta` identifies it as the native
/// `spawn_subagent` launcher (`_meta["x.ai/tool"].name`). Present on the very
/// first frame (verified against real captures), unlike `subagent_type` which
/// rides `rawInput`. Only the Grok dialect asks, so the namespaced key can't
/// affect other agents.
pub(crate) fn grok_meta_marks_spawn_subagent(meta: Option<&Map<String, Value>>) -> bool {
    meta.and_then(|m| m.get("x.ai/tool"))
        .and_then(|t| t.get("name"))
        .and_then(|n| n.as_str())
        == Some("spawn_subagent")
}

/// Track a Grok `spawn_subagent` call's lifecycle for the subagent-notification
/// pairing (see [`GrokMemory`]). `is_spawn` is the precomputed meta marker; a
/// status-only update that lost the meta still tracks via the seen-set.
/// `raw_input` (the launch input, when this frame carries it) supplies the
/// `(description, subagent_type)` the pairing validates against. No-op for
/// other tools by construction (`is_spawn` false + id never seen).
pub(crate) fn track_grok_spawn_call(
    memory: &mut GrokMemory,
    is_spawn: bool,
    status: Option<&str>,
    tool_call_id: &str,
    raw_input: &Option<String>,
) {
    if is_spawn && memory.spawn_seen.insert(tool_call_id.to_string()) {
        let (description, subagent_type) = raw_input
            .as_deref()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
            .map(|input| {
                let field = |key: &str| {
                    input
                        .get(key)
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                };
                (field("description"), field("subagent_type"))
            })
            .unwrap_or((None, None));
        memory.pending_spawn_ids.push_back(GrokPendingSpawn {
            call_id: tool_call_id.to_string(),
            description,
            subagent_type,
        });
        // Announced in the current turn → its progress ticks may render live.
        memory.progress_eligible.insert(tool_call_id.to_string());
    }
    if !memory.spawn_seen.contains(tool_call_id) {
        return;
    }
    match status {
        Some("completed") => {
            memory.settled_spawn_ids.insert(tool_call_id.to_string());
        }
        Some("failed") => {
            memory.settled_spawn_ids.insert(tool_call_id.to_string());
            // Never spawned a child (depth-limit / config error): drop it from
            // the pairing queue so the next spawn doesn't inherit its slot.
            memory
                .pending_spawn_ids
                .retain(|pending| pending.call_id != tool_call_id);
        }
        _ => {}
    }
}

/// True when a tool call's ACP `_meta` marks it as grok's native
/// `ask_user_question` (`x.ai/tool.kind == "ask_user"`). Codeg answers grok's
/// blocking `_x.ai/ask_user_question` ext request by rendering the interactive
/// `AskQuestionCard` (see `handle_grok_ask_user_question`), so the parallel
/// `tool_call` stream grok emits for the same call is redundant — it is dropped
/// live so the question doesn't render twice (once answerable, once inert).
pub(crate) fn grok_meta_marks_ask_user(meta: Option<&Map<String, Value>>) -> bool {
    meta.and_then(|m| m.get("x.ai/tool"))
        .and_then(|t| t.get("kind"))
        .and_then(|k| k.as_str())
        == Some("ask_user")
}
