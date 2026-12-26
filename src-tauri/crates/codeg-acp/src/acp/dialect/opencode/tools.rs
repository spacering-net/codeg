//! OpenCode's tool calls as the cards read them: the tool's name, its input
//! in the cards' keys, its result as the history parser shows it, and the
//! facts its completion carries only under `rawOutput.metadata`.

use serde_json::{Map, Value};

use crate::acp::dialect::SharedState;

/// `_meta` key carrying OpenCode's authoritative tool name (see
/// [`stamp_opencode_tool_name`]). Namespaced like every other agent's marker
/// (`claudeCode`, `qoder`, `x.ai/tool`) so it cannot collide with a payload the
/// adapter itself publishes.
pub(crate) const OPENCODE_META_KEY: &str = "opencode";

/// Record the raw tool name of an OpenCode tool call as
/// `_meta.opencode.toolName`, so the frontend classifier has the same identity
/// the history parser reads out of the stored part.
///
/// OpenCode states the tool's name only on the call's OPENING frame. Every
/// later frame titles it by name too, but the completion drops `title`, `kind`
/// and `rawInput` — and the input shape alone cannot tell several of its tools
/// apart (`glob` `{pattern, path}` reads as **grep**, an MCP tool taking
/// `{query}` as **websearch**), each of which the history parser names right.
///
/// OpenCode 2's bridge sends the name as the ACP `ToolCall.name` on every
/// opening frame — live, replayed (`session/load`) and permission-request
/// alike (`packages/cli/src/acp/tool.ts` `pendingToolCall`, 2.2.0) — so that
/// is the name stamped whenever it is present. It matters most for a
/// sub-agent's own calls, whose `title` OpenCode prefixes with the child
/// session's title (`"Explore auth: read"`, `cli/src/acp/child.ts`
/// `prefixTitle`): only `name` still says `read`.
///
/// Without a `name` (1.x), the title of an argument-less `pending` frame is the
/// name, as it was before: a `pending` frame that already carries input is a
/// `session/load` replay, whose title may be a display label, so it goes
/// unstamped rather than wrongly named.
///
/// Merges into whatever `_meta` the adapter sent and never overwrites an
/// existing `opencode` key.
pub(crate) fn stamp_opencode_tool_name(
    status: &str,
    raw_input: &Option<Value>,
    name: Option<&str>,
    title: &str,
    meta: Option<Map<String, Value>>,
) -> Option<Map<String, Value>> {
    let name = match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(name) => name,
        None => {
            let input_is_empty = match raw_input {
                None | Some(Value::Null) => true,
                Some(Value::Object(map)) => map.is_empty(),
                _ => false,
            };
            let name = title.trim();
            if status != "pending" || !input_is_empty || name.is_empty() {
                return meta;
            }
            name
        }
    };
    let mut meta = meta.unwrap_or_default();
    if meta.contains_key(OPENCODE_META_KEY) {
        return Some(meta);
    }
    meta.insert(
        OPENCODE_META_KEY.to_string(),
        serde_json::json!({ "toolName": name }),
    );
    Some(meta)
}

/// Resolve the live `raw_output` string for an OpenCode tool call.
///
/// OpenCode reports a finished tool's result as `content[]` — the text the
/// model was given — beside a `rawOutput` that carries only `{metadata}`, or
/// `{metadata, error}` for a failure; OpenCode 2 puts no `output` there at all
/// (`packages/cli/src/acp/tool.ts` `completedToolUpdate`/`errorToolUpdate`,
/// 2.2.0). Stringifying that object would shadow the clean text, because the
/// live renderer's `raw_output_chunks` win over `content`
/// (`conversation-runtime-store.ts`).
///
/// So the parity rule shared with Grok and pi (see `grok_live_tool_output`)
/// holds: whenever `content` carries anything it IS the result — return `None`
/// and let it render. The exceptions are the tools whose result the history
/// parser reshapes for its card, which the live card must be handed reshaped
/// too, or the call changes face on reload (`parsers::opencode` owns the
/// shared helpers):
///
/// - `read`: the model's `Read file <path>, lines a-b` + `n: ` text becomes the
///   `{start_line, content}` the Read card numbers its lines from; a 1.x
///   `metadata.display` the same.
/// - `skill`: the `<skill_content>` envelope is peeled down to the skill body.
/// - `subagent`: the `<subagent sessionID=…>` wrapper is peeled down to the
///   sub-agent's answer.
/// - `question`: the `{declined, answers}` envelope the question card reads
///   (see [`opencode_question_outcome`]); the sentence OpenCode writes for the
///   model is one no card parser reads.
///
/// With no `content`, the envelope is unwrapped as before (`output`, else the
/// failure `error`, else `metadata.output`), and an unrecognized payload still
/// stringifies, so no result is ever lost.
pub(crate) fn opencode_live_tool_output(
    name: Option<&str>,
    input: Option<&Value>,
    content: Option<&str>,
    raw_output: &Option<Value>,
) -> Option<String> {
    if let Some(structured) = raw_output
        .as_ref()
        .and_then(|raw| crate::parsers::opencode::structure_read_output(raw.get("metadata")))
    {
        return Some(structured);
    }
    let result = content.filter(|c| !c.trim().is_empty());
    match (name, result) {
        (Some("read"), Some(result)) => {
            if let Some(structured) = crate::parsers::opencode::structure_read_output_text(result)
            {
                return Some(structured);
            }
        }
        (Some("skill"), Some(result)) => {
            let body = crate::parsers::opencode::unwrap_skill_content(result);
            if body != result {
                return Some(body);
            }
        }
        (Some("subagent"), Some(result)) => {
            let answer = crate::parsers::opencode::extract_subagent_result(result);
            if answer != result {
                return Some(answer);
            }
        }
        (Some("question"), _) => {
            if let Some(outcome) = opencode_question_outcome(input, raw_output) {
                return Some(outcome);
            }
        }
        _ => {}
    }
    if result.is_some() {
        return None;
    }
    let raw = raw_output.as_ref()?;
    fn text(value: Option<&Value>) -> Option<&str> {
        value.and_then(Value::as_str).filter(|s| !s.trim().is_empty())
    }
    text(raw.get("output"))
        .or_else(|| text(raw.get("error")))
        .or_else(|| text(raw.pointer("/metadata/output")))
        .map(structurize_output)
        .or_else(|| {
            crate::acp::connection::json_value_to_text(raw_output).map(|t| structurize_output(&t))
        })
}

/// Numbered lines (`   115→content`) as `{"start_line":N,"content":"..."}`,
/// the shape every live result takes (`structurize_live_output`).
fn structurize_output(text: &str) -> String {
    crate::parsers::strip_numbered_lines(text).unwrap_or_else(|| text.to_string())
}

/// The `{declined, answers}` envelope the question card reads, for an OpenCode
/// `question` call — the live twin of the history parser's
/// `structure_question_output`. One entry per asked question, in order, with
/// the labels the user picked: OpenCode records them as `metadata.answers`, one
/// array per question (`core/src/tool/plugin/question.ts`, 2.2.0), and writes
/// the model a sentence (`User has answered your questions: "…"="…"`) that no
/// card parser reads.
///
/// A failure whose error says the user dismissed the question is that outcome,
/// not a tool error (see [`opencode_question_dismissed`]). `None` while the
/// call has no result yet.
pub(crate) fn opencode_question_outcome(
    input: Option<&Value>,
    raw_output: &Option<Value>,
) -> Option<String> {
    let answers = raw_output
        .as_ref()
        .and_then(|raw| raw.pointer("/metadata/answers"))
        .and_then(Value::as_array);
    let Some(answers) = answers else {
        return opencode_question_dismissed(raw_output)
            .then(|| serde_json::json!({ "declined": true, "answers": [] }).to_string());
    };
    let questions = input
        .and_then(|input| input.get("questions"))
        .and_then(Value::as_array);
    let field = |index: usize, key: &str| {
        questions
            .and_then(|list| list.get(index))
            .and_then(|question| question.get(key))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let entries: Vec<Value> = answers
        .iter()
        .enumerate()
        .map(|(index, picked)| {
            let selected: Vec<&str> = match picked {
                Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
                Value::String(one) => vec![one.as_str()],
                _ => Vec::new(),
            };
            serde_json::json!({
                "header": field(index, "header"),
                "question": field(index, "question"),
                "selected": selected,
            })
        })
        .collect();
    Some(serde_json::json!({ "declined": false, "answers": entries }).to_string())
}

/// Whether an OpenCode `question` call failed only because the user dismissed
/// it — OpenCode unwinds a dismissal through the tool's error ("The user
/// dismissed this question", `core/src/tool/plugin/question.ts`
/// `CancelledError`). The history parser reports that as an outcome rather
/// than a failure, so the live card does too.
pub(crate) fn opencode_question_dismissed(raw_output: &Option<Value>) -> bool {
    raw_output
        .as_ref()
        .and_then(|raw| raw.get("error"))
        .and_then(Value::as_str)
        .is_some_and(|error| error.to_ascii_lowercase().contains("dismissed"))
}

/// A sub-agent launch's input in OpenCode 2's shape, `{agent, description,
/// prompt, …}` (`core/src/tool/plugin/subagent.ts`). Used only when the call's
/// name is unknown — the name is what identifies the tool.
pub(crate) fn opencode_looks_like_subagent_input(input: Option<&Value>) -> bool {
    let Some(obj) = input.and_then(Value::as_object) else {
        return false;
    };
    ["agent", "description", "prompt"]
        .iter()
        .all(|key| obj.get(*key).is_some_and(Value::is_string))
}

/// Whether a tool call's input carries a non-empty `subagent_type`: the mark
/// of a sub-agent launch (`parsers/opencode.rs`'s `subagent_type → Agent`
/// rewrite), which the card titles `agent`.
pub(crate) fn names_subagent_type(input: &Value) -> bool {
    input
        .get("subagent_type")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
}

/// An OpenCode 2 tool call's input rewritten into the keys codeg's cards read
/// — the rewrites the history parser applies to the stored call, so a card
/// does not change face on reload:
///
/// - `subagent` (`{agent, description, prompt, …}`,
///   `core/src/tool/plugin/subagent.ts`) gains `subagent_type: <agent>`, the
///   key the Agent card names the sub-agent by and `is_subagent_invocation`
///   recognises a launch by (history: `v2_agent_blocks`).
/// - each of `question`'s questions gains `multiSelect` from OpenCode's
///   `multiple` (history: `normalize_question_input`).
///
/// `None` when there is nothing to rewrite.
pub(crate) fn opencode_canonical_input(name: Option<&str>, input: Option<&Value>) -> Option<Value> {
    let obj = input?.as_object()?;
    match name? {
        "subagent" => {
            if obj.contains_key("subagent_type") {
                return None;
            }
            let agent = obj
                .get("agent")
                .and_then(Value::as_str)
                .filter(|agent| !agent.trim().is_empty())?;
            let mut out = obj.clone();
            out.insert(
                "subagent_type".to_string(),
                Value::String(agent.to_string()),
            );
            Some(Value::Object(out))
        }
        "question" => {
            let questions = obj.get("questions")?.as_array()?;
            let mut changed = false;
            let rewritten: Vec<Value> = questions
                .iter()
                .map(|question| {
                    let multiple = question.get("multiple").and_then(Value::as_bool);
                    match (question.as_object(), multiple) {
                        (Some(fields), Some(multiple)) if !fields.contains_key("multiSelect") => {
                            changed = true;
                            let mut fields = fields.clone();
                            fields.insert("multiSelect".to_string(), Value::Bool(multiple));
                            Value::Object(fields)
                        }
                        _ => question.clone(),
                    }
                })
                .collect();
            if !changed {
                return None;
            }
            let mut out = obj.clone();
            out.insert("questions".to_string(), Value::Array(rewritten));
            Some(Value::Object(out))
        }
        _ => None,
    }
}

/// The facts an OpenCode completion carries only under `rawOutput.metadata`,
/// lifted onto the call's `_meta` for its card (see `opencode_metadata_meta`).
pub(crate) fn opencode_completion_meta(
    name: Option<&str>,
    raw_output: &Option<Value>,
) -> Map<String, Value> {
    match (name, raw_output.as_ref().and_then(|raw| raw.get("metadata"))) {
        (Some(name), Some(metadata)) => {
            crate::acp::connection::opencode_metadata_meta(name, metadata)
        }
        _ => Map::new(),
    }
}

/// The `_meta` an OpenCode `tool_call_update` hands the frontend, or `None` to
/// leave the call's `_meta` as it is.
///
/// The frontend (and `SessionState`) REPLACE a call's `_meta` with whatever an
/// update carries, so an update that says something — a sub-agent's frame,
/// which always carries its child session, or a completion with facts lifted
/// out of its `rawOutput.metadata` ([`opencode_completion_meta`]) — must carry
/// everything the call's `_meta` already holds as well: the opening frame's
/// tool name and parent stamps, and anything codeg wrote onto the call since
/// (the delegation broker's `codeg.delegation` on a code-mode delegation). It
/// is rebuilt from the session's copy of the call, with this frame's keys and
/// the stamps on top. A frame that says nothing new leaves it untouched.
pub(crate) async fn opencode_update_meta(
    state: &SharedState,
    tool_call_id: &str,
    frame: Option<Map<String, Value>>,
    name: Option<&str>,
    parent_tool_call_id: Option<&str>,
    extras: Map<String, Value>,
) -> Option<Map<String, Value>> {
    if frame.is_none() && extras.is_empty() {
        return None;
    }
    let mut meta = state
        .read()
        .await
        .active_tool_calls
        .get(tool_call_id)
        .and_then(|call| call.meta.as_ref())
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(frame) = frame {
        meta.extend(frame);
    }
    if let Some(name) = name {
        meta.entry(OPENCODE_META_KEY.to_string())
            .or_insert_with(|| serde_json::json!({ "toolName": name }));
    }
    if let Some(parent) = parent_tool_call_id {
        meta.insert(
            crate::acp::connection::PARENT_TOOL_CALL_META_KEY.to_string(),
            Value::String(parent.to_string()),
        );
    }
    meta.extend(extras);
    Some(meta)
}
