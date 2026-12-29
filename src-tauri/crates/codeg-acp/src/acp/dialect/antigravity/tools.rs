//! The live shape of Antigravity's tool calls, moved out of
//! `acp::connection::{tools, updates}`: agy's native tools titled by their own
//! name, their input in the keys the cards read, their output as the history
//! parser shows it, MCP input folded back into its history shape, and a
//! sub-agent's calls linked to the launch that started it.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use crate::acp::dialect::{SharedState, ToolEdit, ToolFrame};

/// What the dialect keeps across one connection's tool frames (in
/// `DialectState`).
#[derive(Debug, Default)]
pub(crate) struct AntigravityMemory {
    /// Child conversation id → the `invoke_subagent` call that launched it,
    /// read off the parent's trajectory (see [`antigravity_live_stamps`]).
    pub(crate) child_launches: HashMap<String, String>,
    /// Children `child_launches` was missing, by when the parent's trajectory
    /// was last read for them (a retry throttle).
    pub(crate) launch_misses: HashMap<String, std::time::Instant>,
    /// Launches whose card already took its launch acknowledgement
    /// ([`antigravity_launch_ack`]): a repeated completion frame must not
    /// write it back over the settled output the watcher gave the card since.
    pub(crate) acked_launches: HashSet<String>,
    /// Calls whose latest native title is the sub-agent launch's `"agent"`:
    /// the title an update without a name of its own still goes by (the
    /// connection records the same title as the call's override).
    pub(crate) launches: HashSet<String>,
}

/// The dialect's edit of one tool-call frame
/// ([`crate::acp::dialect::AcpDialect::tool_frame`]): the tool's own name as
/// the title, a sub-agent launch's input in the Agent card's keys, the result
/// as the history parser shows it, a sub-agent's call linked to its launch,
/// and an MCP call's input in its history shape. Input and output are
/// rewritten in place.
pub(crate) async fn antigravity_tool_frame(
    frame: ToolFrame<'_>,
    state: &SharedState,
    memory: &mut AntigravityMemory,
) -> ToolEdit {
    let ToolFrame {
        tool_call_id,
        opening,
        name,
        title,
        status,
        raw_input,
        raw_output,
        meta,
        ..
    } = frame;
    let mut edit = ToolEdit::default();
    let native = antigravity_native_tool_title(name, title);
    if let Some(input) = antigravity_canonical_raw_input(name, title, raw_input.as_ref()) {
        *raw_input = Some(input);
    }
    if let Some(native) = native.as_deref() {
        if native == "agent" {
            memory.launches.insert(tool_call_id.to_string());
        } else {
            memory.launches.remove(tool_call_id);
        }
    }
    // The opening frame is a launch by its own name; an update by the title
    // the call goes by (this frame's, else the one recorded before).
    let is_launch = if opening {
        native.as_deref() == Some("agent")
    } else {
        memory.launches.contains(tool_call_id)
    };
    edit.title = native;
    antigravity_clean_live_output(raw_output);
    antigravity_launch_ack(
        state,
        memory,
        tool_call_id,
        is_launch,
        status == Some("completed"),
        raw_output,
    )
    .await;
    let terminal = matches!(status, Some("completed" | "failed"));
    antigravity_live_stamps(state, memory, tool_call_id, is_launch, terminal, &mut edit).await;
    let folded = fold_antigravity_mcp_raw_input(meta.as_ref(), raw_input.as_ref());
    if folded.is_some() {
        edit.input_text = crate::acp::connection::json_value_to_text(&folded);
    }
    edit
}

/// Antigravity 1.2's live MCP `rawInput`, folded back into the shape its
/// history takes.
///
/// The server rewrites every MCP dispatch before a client sees it
/// (`tools.py::unwrap_mcp_tool_call`). Through 1.1 that produced
/// `{"arguments": {…}, "prompt": "<sentence>"}`, and `parsers::antigravity`
/// emits exactly that for history. 1.2 ALSO copies each argument onto the top
/// level — for clients that read `rawInput` without knowing about MCP — and
/// moves the sentence into `_meta.prompt`. The dedicated cards peel
/// `arguments` either way, but the generic card lists every top-level key, so
/// each argument would render twice, once flat and once in the `arguments`
/// tree, and the live card would stop matching its history twin. History
/// cannot take the new shape instead: the copy doubles every input against the
/// parser's `TOOL_INPUT_CAP`, and an input cut there is one no card can parse.
///
/// Folds only an EXACT copy — every key beside `arguments` equal to the same
/// key inside it, none missing — on a call whose `_meta` marks it as MCP.
/// Anything else passes through: a 1.1 input is already in this shape, and a
/// tool whose own argument is named `arguments` overwrites the wrapper
/// upstream, leaving no nested copy to fold into.
pub(crate) fn fold_antigravity_mcp_raw_input(
    meta: Option<&Map<String, Value>>,
    raw_input: Option<&Value>,
) -> Option<Value> {
    let meta = meta?;
    if meta.get("is_mcp_tool_call") != Some(&Value::Bool(true)) {
        return None;
    }
    let input = raw_input?.as_object()?;
    let arguments = input.get("arguments")?.as_object()?;
    let flattened_copy = input.len() - 1 == arguments.len()
        && arguments
            .iter()
            .all(|(key, value)| input.get(key) == Some(value));
    if !flattened_copy {
        return None;
    }
    let mut folded = Map::new();
    folded.insert("arguments".to_string(), Value::Object(arguments.clone()));
    let prompt = meta
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty());
    if let Some(prompt) = prompt {
        folded.insert("prompt".to_string(), Value::String(prompt.to_string()));
    }
    Some(Value::Object(folded))
}

/// The tool an Antigravity native call is, for the live title.
///
/// agy (1.5.20) titles every native tool it has no display title for as
/// `"Run <name>"` (`Run update_steps`, `Run invoke_subagent`, `Run
/// send_message`, …) and repeats the bare name in a non-standard top-level
/// `name` field on every frame. The frontend classifies by title, so the
/// sentence made every one of them a generic "Run …" row, while the history
/// parser — which reads the bare name out of the trajectory — got the right
/// card. The bare name restores parity; a sub-agent launch takes the `"agent"`
/// sentinel instead, which the history parser's `Agent` rename matches.
///
/// Titles agy did write for the call (a command line, a file path) are kept:
/// they are what the card shows.
pub(crate) fn antigravity_native_tool_title(
    name: Option<&str>,
    title: Option<&str>,
) -> Option<String> {
    let title = title.map(str::trim).unwrap_or_default();
    let name = name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .or_else(|| {
            title.strip_prefix("Run ").filter(|rest| {
                !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            })
        })?;
    if name == crate::parsers::antigravity::INVOKE_SUBAGENT_TOOL_NAME {
        return Some("agent".to_string());
    }
    (title.is_empty() || title.strip_prefix("Run ") == Some(name)).then(|| name.to_string())
}

/// A live Antigravity native tool's input in the keys its card reads, as the
/// history parser rewrites the same arguments: an `invoke_subagent` launch in
/// the Agent card's (`parsers::antigravity::canonical_subagent_input`), the
/// file tools' PascalCase in the Read / Write / Edit cards'
/// (`parsers::antigravity::canonical_file_tool_input`). `None` for any other
/// call, which keeps its input.
pub(crate) fn antigravity_canonical_raw_input(
    name: Option<&str>,
    title: Option<&str>,
    raw_input: Option<&Value>,
) -> Option<Value> {
    let raw_input = raw_input?;
    if antigravity_native_tool_title(name, title).as_deref() == Some("agent") {
        return crate::parsers::antigravity::canonical_subagent_input(raw_input);
    }
    crate::parsers::antigravity::canonical_file_tool_input(name?.trim(), raw_input)
}

/// The sub-agent conversation a live Antigravity tool call ran in.
///
/// agy streams a sub-agent's own tool calls on the PARENT session, each id
/// prefixed with the child conversation's id (`<child uuid>:call_…`), and with
/// nothing else linking them to the `invoke_subagent` call that started the
/// child — that launch has long since completed (the child runs on
/// asynchronously). Rendered as they come they interleave with the parent's
/// own calls as if the parent had made them.
pub(crate) fn antigravity_child_conversation(tool_call_id: &str) -> Option<&str> {
    let (child, rest) = tool_call_id.split_once(':')?;
    // A conversation id is a hyphenated UUID (8-4-4-4-12); anything else
    // before a colon is some other tool's id scheme.
    let is_uuid = child.len() == 36
        && child.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        });
    (!rest.is_empty() && is_uuid).then_some(child)
}

/// Load every sub-agent launch the parent's trajectory has recorded so far
/// (the launch's result names the child it created) into the connection's
/// cache: child conversation id → the `invoke_subagent` call id.
///
/// `missing_child` is the child the caller could not place. A miss is retried
/// on a later frame, but for the same child at most once a second: a nested
/// sub-agent's calls (launched by the child, so recorded in the child's
/// trajectory rather than this one) would otherwise re-read it on every frame.
/// A launch's own lookup is not throttled — it has two or three frames in all,
/// and its completion is the one its result is most likely on disk for.
pub(crate) async fn antigravity_load_child_launches(
    state: &SharedState,
    memory: &mut AntigravityMemory,
    missing_child: Option<&str>,
    terminal: bool,
) {
    if let Some(child) = missing_child {
        let now = std::time::Instant::now();
        // A call's terminal frame is its last chance to be placed, so it
        // always looks: skipping it would leave the call on the main timeline
        // for good.
        if !terminal
            && memory
                .launch_misses
                .get(child)
                .is_some_and(|at| now.duration_since(*at) < std::time::Duration::from_secs(1))
        {
            return;
        }
        memory.launch_misses.insert(child.to_string(), now);
    }
    let Some((dir, session)) = ({
        let state = state.read().await;
        state
            .antigravity_sessions_dir
            .clone()
            .zip(state.external_id.clone())
    }) else {
        return;
    };
    let Ok(launches) = tokio::task::spawn_blocking(move || {
        crate::parsers::antigravity::subagent_launches(&dir, &session)
    })
    .await
    else {
        return;
    };
    for (call, child) in launches {
        memory.launch_misses.remove(&child);
        memory.child_launches.insert(child, call);
    }
}

/// Stamp a live Antigravity frame onto `edit`: the launch a sub-agent's call
/// belongs to (`ToolEdit::parent_tool_call_id`, so the frontend nests it in
/// that Agent card), and — on a launch — the child it created (so the card can
/// open the child's transcript). Nothing when there is nothing to stamp.
///
/// The link is read off the parent's trajectory, and a miss is retried on a
/// later frame: the launch's result can land on disk a moment after the child
/// starts working, or after the launch's own completion frame.
///
/// A launch is stamped on every frame, child known or not: the key alone tells
/// the frontend this Agent card takes only the calls that name it, never the
/// ones that merely arrive while it runs (`conversation-runtime-store.ts`'s
/// positional fallback). agy runs a launch alongside the rest of its batch, so
/// the parent's own calls arrive in that window too.
pub(crate) async fn antigravity_live_stamps(
    state: &SharedState,
    memory: &mut AntigravityMemory,
    tool_call_id: &str,
    is_launch: bool,
    terminal: bool,
    edit: &mut ToolEdit,
) {
    let child_of = |memory: &AntigravityMemory| {
        memory
            .child_launches
            .iter()
            .find(|(_, call)| call.as_str() == tool_call_id)
            .map(|(child, _)| child.clone())
    };
    if let Some(child) = antigravity_child_conversation(tool_call_id) {
        if !memory.child_launches.contains_key(child) {
            antigravity_load_child_launches(state, memory, Some(child), terminal).await;
        }
        if let Some(launch) = memory.child_launches.get(child) {
            edit.parent_tool_call_id = Some(launch.clone());
        }
    } else if is_launch {
        let mut launched = child_of(memory);
        if launched.is_none() {
            antigravity_load_child_launches(state, memory, None, terminal).await;
            launched = child_of(memory);
        }
        edit.meta.insert(
            crate::parsers::antigravity::SUBAGENT_META_KEY.to_string(),
            launched
                .map(|child| crate::parsers::antigravity::subagent_meta(&child))
                .unwrap_or_else(|| serde_json::json!({})),
        );
    }
}

/// A live sub-agent launch's output: agy's own launch receipt, which the Agent
/// card reads as "running in background" (`isAsyncLaunchAckText`) until the
/// child's report settles it. agy completes a launch at once with no output at
/// all — a bare success the card would draw as a sub-agent already done.
///
/// Only a launch's first completion takes it, and only while the call has no
/// output yet: the watcher (`parsers::antigravity::background`) writes the
/// settled lifecycle marker over it — possibly before this frame is read, as
/// the trajectory poll runs ahead of queued updates — which a completion frame
/// must leave alone.
pub(crate) async fn antigravity_launch_ack(
    state: &SharedState,
    memory: &mut AntigravityMemory,
    tool_call_id: &str,
    is_launch: bool,
    completed: bool,
    raw_output: &mut Option<Value>,
) {
    if !is_launch || !completed || raw_output.is_some() {
        return;
    }
    let settled = state
        .read()
        .await
        .active_tool_calls
        .get(tool_call_id)
        .is_some_and(|call| call.output.is_some());
    if memory.acked_launches.insert(tool_call_id.to_string()) && !settled {
        *raw_output = Some(Value::String(
            crate::parsers::antigravity::SUBAGENT_LAUNCH_ACK.to_string(),
        ));
    }
}

/// A live Antigravity tool result in the form the history parser shows it.
///
/// The harness hands an ACP client the model-facing text: every result opens
/// with clock lines (`parsers::antigravity::strip_tool_timing_header`), and a
/// command's with `Command exited with code N.\n\nCommand output:\n` before
/// the output itself — the exit code already rides `rawOutput.exit_code`. The
/// trajectory keeps the bare output (`CommandResult.output`), which is what a
/// reload shows; without this the same terminal card read differently live.
pub(crate) fn antigravity_clean_live_output(raw_output: &mut Option<Value>) {
    let Some(output) = raw_output.as_mut().and_then(|raw| raw.get_mut("output")) else {
        return;
    };
    let Some(text) = output.as_str() else {
        return;
    };
    let mut cleaned = crate::parsers::antigravity::strip_tool_timing_header(text);
    if let Some(rest) = cleaned.strip_prefix("Command exited with code ") {
        if let Some((code, body)) = rest.split_once(".\n\nCommand output:\n") {
            if !code.is_empty() && code.trim_start_matches('-').chars().all(|c| c.is_ascii_digit())
            {
                cleaned = body;
            }
        }
    }
    if cleaned.len() != text.len() {
        *output = Value::String(cleaned.to_string());
    }
}
