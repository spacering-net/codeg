//! ACP dialect for qodercli (`qoder --acp`).
//!
//! - **Launch**: `--settings` [`QODER_LAUNCH_SETTINGS`] after the recipe's
//!   arguments (npx and uvx launches), and on Windows the real CLI behind the
//!   cmd wrappers `qoder` resolves to ([`crate::acp::qoder`]), so that inline
//!   JSON reaches it untouched.
//! - **Questions**: form elicitation is advertised. qodercli's native
//!   `AskUserQuestion` is the one thing it sends as a form: the question plus
//!   each option's `label: description` in `description`, the header in
//!   `title`, `oneOf` / `items.anyOf` choices, the scope flattened as top-level
//!   `sessionId` / `toolCallId`. It copies whatever value comes back into the
//!   answer, so the card's "Other" input reaches the model as the user's own
//!   text. Without the bit it denies `AskUserQuestion` for the session, so the
//!   model never gets the tool. Verified on the real 1.1.67 wire, MCP tool-call
//!   approvals staying on `session/request_permission`; the same form and
//!   answer handling ship in every release from 1.1.23 through 1.1.75, and
//!   1.1.81 sends the same forms and takes the same answers live, which
//!   matters because codeg launches a `qoder` found on PATH ahead of the
//!   pinned package.
//! - **The ask's own call**: Qoder announces its `AskUserQuestion` as a stream
//!   `tool_call` under the very id the form is scoped to, and completes that
//!   call with the answers itself, so codeg synthesizes no answer card
//!   ([`AcpDialect::answers_questions_in_stream`]); the completion is what
//!   renders the answers ([`ask_live_output`]).
//! - **MCP**: the CLI reads `mcpServers` out of its own `~/.qoder/settings.json`
//!   (a gemini-schema settings file) at startup, which codeg's MCP settings UI
//!   manages directly, so no server is forwarded over the wire (it would be
//!   mounted twice).
//! - **Stop**: a call whose permission request a Stop cancelled is closed by
//!   codeg ([`STOPPED_CALL_RESULT`]).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde_json::{Map, Value};

use super::{
    AcpDialect, BoxFuture, ClientCapabilityExtras, DialectState, HandshakeFlag, Launch,
    LaunchChannel, LaunchPrep, SharedState, ToolEdit, ToolFrame,
};
use crate::acp::connection::args_carry_flag;
use crate::acp::error::AcpError;
use crate::parsers::qoder::{
    qoder_ask_envelope_from_recorded, qoder_ask_envelope_from_reply,
    qoder_ask_envelope_from_result_text, QoderAskQuestion, QODER_ASK_USER_QUESTION_TOOL,
};

/// The settings codeg launches Qoder with, layered over the user's own as
/// Qoder's command-line settings source.
///
/// From 1.1.84 Qoder defers the tools of every MCP server (all but those
/// marked `alwaysLoad`) unless some settings source sets `mcp.lazyLoad`: the
/// model is handed `mcp_list`, `mcp_get` and `mcp_call` instead, and reaches a
/// deferred tool only through `mcp_call`, which carries the real
/// `mcp__<server>__<tool>` name inside its arguments.
/// Everything codeg does with codeg-mcp's tools keys on that name: the cards
/// (`_meta.qoder.toolName`), the automatic answer to the permission request of
/// codeg's own question and result tools (`codeg_tool_auto_allow_option`),
/// and the history parser. So codeg turns lazy loading off, as it was through
/// 1.1.83 (which takes the flag too). An option `qoder --acp` does not know
/// makes it exit, but each release tried from 1.1.0 to 1.2.3 (1.1.0, 1.1.30,
/// 1.1.50, 1.1.64, 1.1.75, 1.1.81, 1.1.83, 1.1.84, 1.1.86, 1.1.87, 1.1.88,
/// 1.1.89, 1.1.91, 1.1.98, 1.1.100, 1.1.103, 1.1.104, 1.1.105, 1.1.106,
/// 1.1.107, 1.1.112, 1.2.1, 1.2.3) takes `--settings`, and 1.1.30 and 1.1.64
/// open sessions with this one as without it.
///
/// It rides as `--settings` with its value inline as JSON on every platform.
/// Inline JSON survives a launch only when argv reaches the CLI verbatim. On
/// Windows that means not going through the cmd wrappers `qoder` resolves to:
/// the official installer's `qoder.cmd` forwards `%*` to a PowerShell `-File`
/// script, whose command-line parser strips the JSON's embedded quotes as
/// string delimiters (reproduced on a live 1.1.84): the CLI receives
/// `{mcp:{lazyLoad:false}}`, calls it invalid JSON, and exits ~1s into the
/// handshake — codeg sees `initialize` fail on a closed transport. So on
/// Windows [`crate::acp::qoder`] resolves the wrapper to the real CLI first
/// (the native `qodercli.exe`, or Node running the npm package's entry) and
/// spawns that directly ([`AcpDialect::launch_program`]), which delivers the
/// JSON as one untouched argv entry.
pub const QODER_LAUNCH_SETTINGS: &str = r#"{"mcp":{"lazyLoad":false}}"#;

/// The flag [`QODER_LAUNCH_SETTINGS`] rides on.
const SETTINGS_FLAG: &str = "--settings";

/// What Qoder records as the result of a tool call whose permission request a
/// Stop cancelled. It is the result 1.1.81 writes into its transcript, and the
/// text 1.1.75 also sent on the call's closing `tool_call_update`.
///
/// Such a call never runs. An agent normally closes it in its last frames for
/// the turn, and those settle the call's card after the turn has ended (the
/// frontend's `ConnectionState.cancelledTurn`). Qoder stopped doing so with the
/// rewrite of its ACP agent in 1.1.76: through 1.1.81 it answers the cancelled
/// prompt without another word about the call, so its card would show it
/// running until the conversation is reloaded. 1.1.75 closed the call `failed`
/// with this result, which codeg sends in its place.
pub const STOPPED_CALL_RESULT: &str = "The user doesn't want to proceed with this tool \
    use. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written \
    to the file). Do not repeat this call; take a different approach, or if you cannot proceed \
    without it, tell the user what you were trying to do and why you need it.";

pub struct Qoder;

impl AcpDialect for Qoder {
    /// `--settings` after the registry's arguments, unless the recipe pins its
    /// own: a custom agent's arguments are hand-edited, and the CLI reads the
    /// LAST occurrence, so appending a second would override what the user
    /// wrote. npx and uvx launches only, as before the dialect.
    fn launch_args(&self, launch: &Launch<'_>, args: &mut Vec<String>) -> bool {
        if !matches!(launch.channel, LaunchChannel::Npx | LaunchChannel::Uvx) {
            return false;
        }
        if !args_carry_flag(args, SETTINGS_FLAG) {
            args.push(SETTINGS_FLAG.to_string());
            args.push(QODER_LAUNCH_SETTINGS.to_string());
        }
        true
    }

    /// On Windows, the real CLI behind the `qoder` wrapper the npx launch
    /// resolved (see [`QODER_LAUNCH_SETTINGS`]). A wrapper codeg cannot place a
    /// CLI behind is a clear error, never a silent fall back onto the fragile
    /// wrapper. Elsewhere, and when nothing was resolved, the launch keeps its
    /// own command.
    fn launch_program(
        &self,
        launch: &Launch<'_>,
        _prep: &mut LaunchPrep,
        _command: &str,
        resolved: Option<&Path>,
        env: &[(String, String)],
    ) -> Option<Result<Vec<String>, AcpError>> {
        if !cfg!(windows) || launch.channel != LaunchChannel::Npx {
            return None;
        }
        let resolved = resolved?;
        let launch_env: BTreeMap<String, String> = env.iter().cloned().collect();
        Some(
            crate::acp::qoder::resolve_launch(resolved, &launch_env)
                .map(|direct| {
                    std::iter::once(direct.program.to_string_lossy().into_owned())
                        .chain(
                            direct
                                .prefix_args
                                .iter()
                                .map(|arg| arg.to_string_lossy().into_owned()),
                        )
                        .collect()
                })
                .map_err(|error| AcpError::SdkNotInstalled(error.to_string())),
        )
    }

    fn client_capabilities(&self, extras: &mut ClientCapabilityExtras) {
        extras.elicitation_form = true;
    }

    fn handshake_flag(
        &self,
        flag: HandshakeFlag,
        _agent: crate::models::agent::AgentType,
        _init: Option<&super::InitInfo<'_>>,
    ) -> bool {
        flag == HandshakeFlag::ReadsOwnMcpConfig
    }

    fn answers_questions_in_stream(&self) -> bool {
        true
    }

    fn stopped_call_result(&self) -> Option<&'static str> {
        Some(STOPPED_CALL_RESULT)
    }

    /// Track the `AskUserQuestion` calls: the opening frame is the only one
    /// that names the tool (`_meta.qoder.toolName`), so its questions are kept
    /// until the frame that carries the answers, which is read against them
    /// ([`AcpDialect::tool_output`]). The reply codeg sent for the ask
    /// (`SessionState::qoder_ask_replies`) is taken by the update that settles
    /// the call, and shown only if that update completes it.
    fn tool_frame<'a>(
        &'a self,
        frame: ToolFrame<'a>,
        state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, ToolEdit>> {
        let tool_call_id = frame.tool_call_id.to_string();
        let settled = is_settled(frame.status);
        let asks = memory.get_or_default::<QoderAsks>();
        asks.frame = None;
        if frame.opening {
            // Kept until the frame that carries the answers; an id this frame
            // reopens as anything else (or as an ask already settled) has none
            // still to come.
            match ask_opened(frame.meta.as_ref(), frame.raw_input.as_ref()) {
                Some(questions) => {
                    if settled {
                        asks.in_flight.remove(&tool_call_id);
                    } else {
                        asks.in_flight.insert(tool_call_id.clone(), questions.clone());
                    }
                    asks.frame = Some(FrameAsk {
                        tool_call_id,
                        questions,
                        reply: None,
                    });
                }
                None => {
                    asks.in_flight.remove(&tool_call_id);
                }
            }
            return None;
        }
        let known = asks.in_flight.get_mut(&tool_call_id)?;
        // An ask whose questions arrive after its opening frame.
        if let Some(questions) = QoderAskQuestion::list_from(
            frame
                .raw_input
                .as_ref()
                .and_then(|input| input.get("questions")),
        ) {
            *known = questions;
        }
        let takes_reply = matches!(frame.status, Some("completed" | "failed"));
        let completed = frame.status == Some("completed");
        Some(Box::pin(async move {
            let reply = if takes_reply {
                let reply = state.write().await.qoder_ask_replies.remove(&tool_call_id);
                reply.filter(|_| completed)
            } else {
                None
            };
            let asks = memory.get_or_default::<QoderAsks>();
            let questions = if settled {
                asks.in_flight.remove(&tool_call_id)
            } else {
                asks.in_flight.get(&tool_call_id).cloned()
            };
            if let Some(questions) = questions {
                asks.frame = Some(FrameAsk {
                    tool_call_id,
                    questions,
                    reply,
                });
            }
            ToolEdit::default()
        }))
    }

    fn tool_output(
        &self,
        tool_call_id: &str,
        content: Option<&str>,
        raw_output: &Option<Value>,
        memory: &mut DialectState,
    ) -> Option<Option<String>> {
        let ask = memory
            .get_or_default::<QoderAsks>()
            .frame
            .take()
            .filter(|ask| ask.tool_call_id == tool_call_id)?;
        ask_live_output(&ask.questions, ask.reply.as_ref(), raw_output, content).map(Some)
    }

    /// An ask blocks its turn, so one a canceled turn left open is never
    /// completed.
    fn turn_started(&self, memory: &mut DialectState) {
        *memory.get_or_default::<QoderAsks>() = QoderAsks::default();
    }
}

/// Qoder's memory for one connection.
#[derive(Default)]
struct QoderAsks {
    /// `AskUserQuestion` calls in flight → the questions they were opened
    /// with. Qoder names the tool only on the opening `tool_call`
    /// (`_meta.qoder.toolName`), and its completion carries the answers only as
    /// the sentence handed to the model; these questions are what both the
    /// reply codeg sent (keyed `q<n>`) and that sentence are read against.
    /// Dropped at a final status, and cleared at turn start.
    in_flight: HashMap<String, Vec<QoderAskQuestion>>,
    /// The ask the frame being handled belongs to, from
    /// [`AcpDialect::tool_frame`] to [`AcpDialect::tool_output`].
    frame: Option<FrameAsk>,
}

struct FrameAsk {
    tool_call_id: String,
    questions: Vec<QoderAskQuestion>,
    /// The reply codeg sent, when this frame completes the call.
    reply: Option<Map<String, Value>>,
}

/// The statuses after which a call has nothing still to come.
fn is_settled(status: Option<&str>) -> bool {
    matches!(status, Some("completed" | "failed" | "cancelled" | "error"))
}

/// How many asks are in flight, for the connection's tests.
#[cfg(test)]
pub(crate) fn asks_in_flight(memory: &DialectState) -> usize {
    memory
        .get::<QoderAsks>()
        .map_or(0, |asks| asks.in_flight.len())
}

/// The questions of the `AskUserQuestion` call an opening `tool_call`
/// announces, or `None` when it announces anything else. Qoder states the
/// tool's name only there (`_meta.qoder.toolName`); the questions may be empty
/// if `rawInput` has not arrived yet, and a later frame that carries it fills
/// them in.
fn ask_opened(
    meta: Option<&Map<String, Value>>,
    raw_input: Option<&Value>,
) -> Option<Vec<QoderAskQuestion>> {
    let names_ask = meta
        .and_then(|m| m.get("qoder"))
        .and_then(|q| q.get("toolName"))
        .and_then(Value::as_str)
        == Some(QODER_ASK_USER_QUESTION_TOOL);
    names_ask.then(|| {
        QoderAskQuestion::list_from(raw_input.and_then(|input| input.get("questions")))
            .unwrap_or_default()
    })
}

/// The `raw_output` an `AskUserQuestion` frame should carry: its answers, as
/// the envelope the question card reads, when the frame is the answered
/// result. `None` leaves the frame's own output alone (a rejection, anything
/// that is not an answered shape).
///
/// Qoder answers the ask over `elicitation/create` but announces and completes
/// it as its own tool call, and nothing it streams for that call is something
/// the card can read:
///
/// - a live call's completion carries the sentence handed to the model — in
///   `rawOutput`, and again as `content`. When codeg answered the form itself,
///   `reply` is what it sent (`SessionState::qoder_ask_replies`), which is
///   exact and wins; otherwise the sentence is read back against the questions
///   the call opened with (`parsers::qoder::qoder_ask_envelope_from_result_text`);
/// - a `session/load` replay sends the call once, already completed, with the
///   recorded `{questions, answers}` object as `rawOutput`, read the way the
///   history parser reads the transcript's copy of that object
///   (`parsers::qoder::qoder_ask_envelope_from_recorded`).
///
/// Without this, a question the user just answered shows nothing selected.
fn ask_live_output(
    questions: &[QoderAskQuestion],
    reply: Option<&Map<String, Value>>,
    raw_output: &Option<Value>,
    content: Option<&str>,
) -> Option<String> {
    if let Some(answers) = reply.and_then(|reply| qoder_ask_envelope_from_reply(questions, reply))
    {
        return Some(answers);
    }
    match raw_output {
        Some(recorded @ Value::Object(_)) => qoder_ask_envelope_from_recorded(recorded),
        raw_output => {
            let text = raw_output.as_ref().and_then(Value::as_str).or(content)?;
            qoder_ask_envelope_from_result_text(questions, text)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::sync::RwLock;

    use super::*;
    use crate::acp::dialect::{dialect_for, Generic};
    use crate::acp::session_state::SessionState;
    use crate::models::agent::AgentType;

    fn launch_on(channel: LaunchChannel, env: &BTreeMap<String, String>) -> Launch<'_> {
        Launch {
            agent: AgentType::Qoder,
            family: AgentType::Qoder,
            channel,
            knob_env: env,
            runtime_env: env,
            cwd: Path::new("/work/project"),
        }
    }

    #[test]
    fn the_built_in_and_its_family_speak_qoder() {
        assert_eq!(
            dialect_for(AgentType::Qoder).name(),
            std::any::type_name::<Qoder>()
        );
    }

    /// Qoder 1.1.84 hides every MCP server's tools behind `mcp_call` unless a
    /// settings source sets `mcp.lazyLoad`, so codeg launches it with lazy
    /// loading off, right after the registry's `--acp`.
    #[test]
    fn qoder_launches_with_mcp_lazy_loading_off() {
        let env = BTreeMap::new();
        for channel in [LaunchChannel::Npx, LaunchChannel::Uvx] {
            let mut args = vec!["--acp".to_string()];
            assert!(Qoder.launch_args(&launch_on(channel, &env), &mut args));
            assert_eq!(args, ["--acp", "--settings", QODER_LAUNCH_SETTINGS]);
        }
        let settings: Value =
            serde_json::from_str(QODER_LAUNCH_SETTINGS).expect("the settings are JSON");
        assert_eq!(settings, serde_json::json!({"mcp": {"lazyLoad": false}}));
        // No other dialect adds it.
        let mut args = vec!["--acp".to_string()];
        assert!(!Generic.launch_args(&launch_on(LaunchChannel::Npx, &env), &mut args));
        assert!(!dialect_for(AgentType::Gemini)
            .launch_args(&launch_on(LaunchChannel::Npx, &env), &mut args));
        assert_eq!(args, ["--acp"]);
    }

    /// A custom recipe that pins its own `--settings` keeps it, in either
    /// spelling; the binary and system launches never got the flag.
    #[test]
    fn a_recipe_pinned_settings_flag_is_kept() {
        let env = BTreeMap::new();
        let launch = launch_on(LaunchChannel::Npx, &env);
        let mut args = vec!["--acp".to_string(), "--settings".to_string(), "{}".to_string()];
        assert!(Qoder.launch_args(&launch, &mut args));
        assert_eq!(args, ["--acp", "--settings", "{}"]);
        let mut args = vec!["--acp".to_string(), "--settings={}".to_string()];
        assert!(Qoder.launch_args(&launch, &mut args));
        assert_eq!(args, ["--acp", "--settings={}"]);
        // A look-alike flag is not the settings flag.
        let mut args = vec!["--settings-file".to_string()];
        assert!(Qoder.launch_args(&launch, &mut args));
        assert_eq!(args, ["--settings-file", "--settings", QODER_LAUNCH_SETTINGS]);
        for channel in [LaunchChannel::Binary, LaunchChannel::System] {
            let mut args = vec!["--acp".to_string()];
            assert!(!Qoder.launch_args(&launch_on(channel, &env), &mut args));
            assert_eq!(args, ["--acp"]);
        }
    }

    /// Only Windows swaps the wrapper for the real CLI.
    #[cfg(not(windows))]
    #[test]
    fn the_launch_keeps_its_command_outside_windows() {
        let env = BTreeMap::new();
        let mut prep = LaunchPrep::default();
        assert!(Qoder
            .launch_program(
                &launch_on(LaunchChannel::Npx, &env),
                &mut prep,
                "qoder",
                Some(Path::new("/usr/local/bin/qoder")),
                &[],
            )
            .is_none());
    }

    #[test]
    fn qoder_is_advertised_form_elicitation_and_nothing_else() {
        let mut extras = ClientCapabilityExtras::default();
        Qoder.client_capabilities(&mut extras);
        assert_eq!(
            extras,
            ClientCapabilityExtras {
                elicitation_form: true,
                ..Default::default()
            }
        );
    }

    #[test]
    fn qoder_reads_its_own_mcp_config_and_takes_wire_servers() {
        for (flag, expected) in [
            (HandshakeFlag::ReadsOwnMcpConfig, true),
            (HandshakeFlag::NoWireMcp, false),
            (HandshakeFlag::EagerCodegMcp, false),
        ] {
            assert_eq!(
                Qoder.handshake_flag(flag, AgentType::Qoder, None),
                expected,
                "{flag:?}"
            );
        }
    }

    #[test]
    fn qoder_streams_its_own_answers_and_has_its_stop_result() {
        assert!(Qoder.answers_questions_in_stream());
        assert_eq!(Qoder.stopped_call_result(), Some(STOPPED_CALL_RESULT));
        assert!(!Generic.answers_questions_in_stream());
        assert!(Generic.stopped_call_result().is_none());
    }

    fn ask_meta() -> Option<Map<String, Value>> {
        serde_json::json!({"qoder": {"toolName": "AskUserQuestion"}})
            .as_object()
            .cloned()
    }

    fn ask_questions() -> Value {
        serde_json::json!({"questions": [
            {"question": "Pick A or B?", "header": "Choice", "multiSelect": false,
             "options": [{"label": "A", "description": "Option A."},
                         {"label": "B", "description": "Option B."}]},
        ]})
    }

    fn shared_state() -> SharedState {
        Arc::new(RwLock::new(SessionState::new(
            "conn-qoder-dialect".to_string(),
            AgentType::Qoder,
            None,
            "main".to_string(),
            None,
        )))
    }

    /// Run one frame through `tool_frame` then `tool_output`, as the
    /// connection does, and return the output the card gets.
    async fn frame_output(
        state: &SharedState,
        memory: &mut DialectState,
        opening: bool,
        status: &str,
        mut raw_input: Option<Value>,
        mut meta: Option<Map<String, Value>>,
        raw_output: Option<Value>,
    ) -> Option<Option<String>> {
        let mut wire_output = raw_output.clone();
        if let Some(edit) = Qoder.tool_frame(
            ToolFrame {
                agent: AgentType::Qoder,
                tool_call_id: "toolu_1",
                opening,
                name: None,
                title: None,
                kind: Some("other"),
                status: Some(status),
                content: None,
                locations: None,
                raw_input: &mut raw_input,
                raw_output: &mut wire_output,
                meta: &mut meta,
            },
            state,
            memory,
        ) {
            let edit = edit.await;
            assert!(!edit.drop && edit.events.is_empty() && edit.input_text.is_none());
        }
        Qoder.tool_output("toolu_1", None, &raw_output, memory)
    }

    const ANSWERED: &str = "Your questions have been answered: \"Pick A or B?\"=\"B\". \
        You can now continue with these answers in mind.";

    /// An opened ask is kept until its completion, which reads the sentence
    /// back against the questions; the settled ask is forgotten.
    #[tokio::test]
    async fn an_ask_is_kept_from_its_opening_to_its_completion() {
        let state = shared_state();
        let mut memory = DialectState::default();
        let opened = frame_output(
            &state,
            &mut memory,
            true,
            "pending",
            Some(ask_questions()),
            ask_meta(),
            None,
        )
        .await;
        assert_eq!(opened, None, "an open ask has no answers yet");
        assert_eq!(asks_in_flight(&memory), 1);

        let done = frame_output(
            &state,
            &mut memory,
            false,
            "completed",
            None,
            None,
            Some(Value::String(ANSWERED.to_string())),
        )
        .await
        .expect("the answers")
        .expect("an envelope");
        let envelope: Value = serde_json::from_str(&done).unwrap();
        assert_eq!(envelope["answers"][0]["selected"], serde_json::json!(["B"]));
        assert_eq!(asks_in_flight(&memory), 0, "settled asks are forgotten");
    }

    /// The reply codeg sent is taken by the completion and wins over the
    /// sentence; a failed call drops it and keeps its own output.
    #[tokio::test]
    async fn the_reply_codeg_sent_is_shown_only_by_its_completion() {
        let state = shared_state();
        let mut memory = DialectState::default();
        frame_output(&state, &mut memory, true, "pending", Some(ask_questions()), ask_meta(), None)
            .await;
        state.write().await.qoder_ask_replies.insert(
            "toolu_1".to_string(),
            serde_json::json!({"q0": "A"}).as_object().unwrap().clone(),
        );
        // An update that does not settle the call leaves the reply owed.
        frame_output(&state, &mut memory, false, "inprogress", None, None, None).await;
        assert_eq!(state.read().await.qoder_ask_replies.len(), 1);

        let done = frame_output(
            &state,
            &mut memory,
            false,
            "completed",
            None,
            None,
            Some(Value::String(ANSWERED.to_string())),
        )
        .await
        .expect("the answers")
        .expect("an envelope");
        let envelope: Value = serde_json::from_str(&done).unwrap();
        assert_eq!(envelope["answers"][0]["selected"], serde_json::json!(["A"]));
        assert!(state.read().await.qoder_ask_replies.is_empty(), "taken");

        // A failed ask: the reply is dropped, the output left alone.
        frame_output(&state, &mut memory, true, "pending", Some(ask_questions()), ask_meta(), None)
            .await;
        state.write().await.qoder_ask_replies.insert(
            "toolu_1".to_string(),
            serde_json::json!({"q0": "A"}).as_object().unwrap().clone(),
        );
        let failed = frame_output(
            &state,
            &mut memory,
            false,
            "failed",
            None,
            None,
            Some(Value::String("Error: the question tool failed.".to_string())),
        )
        .await;
        assert_eq!(failed, None);
        assert!(state.read().await.qoder_ask_replies.is_empty(), "dropped");
        assert_eq!(asks_in_flight(&memory), 0);
    }

    /// Another Qoder tool is no ask, and a call never seen opening as one is
    /// left to the shared handling.
    #[tokio::test]
    async fn only_an_ask_is_read() {
        let state = shared_state();
        let mut memory = DialectState::default();
        let bash = serde_json::json!({"qoder": {"toolName": "Bash"}})
            .as_object()
            .cloned();
        frame_output(&state, &mut memory, true, "pending", Some(ask_questions()), bash, None)
            .await;
        assert_eq!(asks_in_flight(&memory), 0);
        let done = frame_output(
            &state,
            &mut memory,
            false,
            "completed",
            None,
            None,
            Some(Value::String(ANSWERED.to_string())),
        )
        .await;
        assert_eq!(done, None);
    }

    /// A `session/load` replay opens the ask already completed, with the
    /// recorded `{questions, answers}` object as its output.
    #[tokio::test]
    async fn a_replayed_ask_reads_its_recorded_answers_and_is_not_kept() {
        let state = shared_state();
        let mut memory = DialectState::default();
        let recorded = serde_json::json!({
            "questions": ask_questions()["questions"].clone(),
            "answers": {"Pick A or B?": "B"},
        });
        let replayed = frame_output(
            &state,
            &mut memory,
            true,
            "completed",
            Some(ask_questions()),
            ask_meta(),
            Some(recorded),
        )
        .await
        .expect("the answers")
        .expect("an envelope");
        let envelope: Value = serde_json::from_str(&replayed).unwrap();
        assert_eq!(envelope["answers"][0]["selected"], serde_json::json!(["B"]));
        assert_eq!(asks_in_flight(&memory), 0);
    }

    /// A new turn forgets an ask the canceled one never completed.
    #[tokio::test]
    async fn a_new_turn_forgets_open_asks() {
        let state = shared_state();
        let mut memory = DialectState::default();
        frame_output(&state, &mut memory, true, "pending", Some(ask_questions()), ask_meta(), None)
            .await;
        assert_eq!(asks_in_flight(&memory), 1);
        Qoder.turn_started(&mut memory);
        assert_eq!(asks_in_flight(&memory), 0);
    }
}
