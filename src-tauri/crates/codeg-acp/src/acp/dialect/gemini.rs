//! ACP dialect for gemini-cli (`gemini --acp`).
//!
//! - **Mode switches**: gemini announces an approval-mode change as a prose
//!   chunk, `[MODE_UPDATE] <mode>`, which is turned back into the mode event
//!   it should have been ([`mode_update_chunk`]).
//! - **Tool inputs**: gemini puts no `rawInput` on the wire at all, so the
//!   input of the tools whose title identifies them exactly is rebuilt from
//!   the title and locations ([`synthesize_tool_input`]).
//! - **Retries**: from 0.69.0 on, gemini tells a retry in the reasoning: first
//!   a prose line, which becomes the retry banner ([`retry_notice`]), then,
//!   as the new attempt starts, a chunk marked `_meta.retry`, which voids what
//!   the model request streamed so far ([`RequestText`]). Its history keeps
//!   only the attempt that came through.
//! - **`max_tokens`** means a full context window
//!   ([`TurnFlag::MaxTokensIsFullContext`]).
//! - **Folder**: a launch that runs in a view of the user's folder has its
//!   `GEMINI_CLI_HOME` pointed there ([`run_in_view`]).

use agent_client_protocol::schema::v1::ToolCallLocation;

use super::{
    run_in_view, AcpDialect, BoxFuture, ChunkEdit, ChunkFrame, ChunkStream, DialectState, Launch,
    RawFrame, SharedState, ToolEdit, ToolFrame, TurnFlag,
};
use crate::acp::connection::{json_value_to_text, synthesize_edit_input_from_diffs};
use crate::acp::types::AcpEvent;

pub struct Gemini;

impl AcpDialect for Gemini {
    fn launch_env(&self, launch: &Launch<'_>, env: &mut Vec<(String, String)>) -> bool {
        run_in_view(launch, "GEMINI_CLI_HOME", env)
    }

    fn chunk_frame<'a>(
        &'a self,
        chunk: ChunkFrame<'a>,
        state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, ChunkEdit>> {
        if chunk.stream == ChunkStream::Thought {
            let retried = chunk.meta.and_then(|meta| meta.get("retry")?.as_bool());
            let events = if retried == Some(true) {
                memory.get_or_default::<RequestText>().take_back()
            } else if let Some((error, notice)) = retry_notice(chunk.text) {
                memory.get_or_default::<RequestText>().failed(error);
                vec![notice]
            } else {
                memory.get_or_default::<RequestText>().thought();
                return None;
            };
            return Some(Box::pin(std::future::ready(ChunkEdit {
                drop: true,
                events,
                ..ChunkEdit::default()
            })));
        }
        // Ordinary prose returns here, before touching the lock.
        if mode_update_marker(chunk.text).is_none() {
            memory.get_or_default::<RequestText>().text(chunk.text);
            return None;
        }
        Some(Box::pin(async move {
            match mode_update_chunk(state, chunk.text).await {
                Some(mode_id) => ChunkEdit {
                    drop: true,
                    events: vec![AcpEvent::ModeChanged { mode_id }],
                    ..ChunkEdit::default()
                },
                None => {
                    memory.get_or_default::<RequestText>().text(chunk.text);
                    ChunkEdit::default()
                }
            }
        }))
    }

    /// The rebuilt input, only for a frame that carries no input of its own
    /// and no `Diff` the shared handling rebuilds a better one from
    /// (`synthesize_edit_input_from_diffs`). An update needs both its kind and
    /// its title: gemini repeats title, kind and locations on its SUCCESS
    /// completion frame, which is all a permission-gated call gets before
    /// 0.64.0 (no opening `tool_call`), while the FAILURE frame carries status,
    /// content and kind only.
    fn tool_frame<'a>(
        &'a self,
        frame: ToolFrame<'a>,
        _state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, ToolEdit>> {
        // Calls run once their request came through: what it said stands.
        memory.clear();
        let own_input = json_value_to_text(&*frame.raw_input).filter(|text| !text.trim().is_empty());
        if own_input.is_some() || frame.content.and_then(synthesize_edit_input_from_diffs).is_some() {
            return None;
        }
        let input = synthesize_tool_input(
            frame.kind?,
            frame.title?,
            frame.locations.unwrap_or_default(),
        )?;
        Some(Box::pin(std::future::ready(ToolEdit {
            input_text: Some(input),
            ..ToolEdit::default()
        })))
    }

    fn turn_started(&self, memory: &mut DialectState) {
        memory.clear();
    }

    /// The usage of a model request comes with its last chunk
    /// ([`RequestText::finished`]).
    fn observe_turn_frame(
        &self,
        frame: &RawFrame<'_>,
        _session_id: &str,
        memory: &mut DialectState,
    ) -> bool {
        if frame.session_update_kind() == Some("usage_update") {
            memory.get_or_default::<RequestText>().finished();
        }
        false
    }

    /// gemini-cli sends `max_tokens` only for `ContextWindowWillOverflow`: the
    /// next request would not fit. A reply cut off at the output limit it ends
    /// as a plain `end_turn`.
    fn turn_flag(&self, flag: TurnFlag) -> bool {
        flag == TurnFlag::MaxTokensIsFullContext
    }
}

/// The reply text of the model request under way, one run per text the reply
/// shows (a thought ends a run). A retry sends the whole request again, so
/// none of it stands then.
///
/// The mark is the thought that starts the new attempt. Gemini marks the first
/// reply chunk after it as well (`_meta.reset`), but that one can be late:
/// thoughts come before it, and an attempt that only calls tools has none.
///
/// Gemini can go on after an answer without a call or a prompt between (its
/// next-speaker check, a hook), and no frame says which request a retry is of.
/// So once a request has sent its usage its text stands, unless the retry names
/// one of the [`LAST_CHUNK_ERRORS`]. Where that leaves a doubt the text stays: a
/// text shown twice until the history is read is better than an answer gone.
#[derive(Default)]
struct RequestText {
    runs: Vec<String>,
    /// The request sent its usage.
    ended: bool,
}

/// The errors a request can still fail with after its usage, having said
/// something: they are read off the chunk both come in (`geminiChat.ts`,
/// 0.74.1). A reply without a finish reason never sends a usage, and the other
/// errors of a finished one are for a reply without text.
const LAST_CHUNK_ERRORS: [&str; 2] = ["MALFORMED_FUNCTION_CALL", "UNEXPECTED_TOOL_CALL"];

impl RequestText {
    fn text(&mut self, text: &str) {
        self.begin();
        match self.runs.last_mut() {
            Some(run) => run.push_str(text),
            None => self.runs.push(text.to_string()),
        }
    }

    fn thought(&mut self) {
        self.begin();
        if self.runs.last().is_some_and(|run| !run.is_empty()) {
            self.runs.push(String::new());
        }
    }

    /// A frame of a request that isn't through: a finished one's text stands.
    fn begin(&mut self) {
        if std::mem::take(&mut self.ended) {
            self.runs.clear();
        }
    }

    /// The request sent its usage. A second one with nothing said since is the
    /// next request's, which had no text.
    fn finished(&mut self) {
        self.begin();
        self.ended = true;
    }

    /// An attempt broke off with `error`, and is made again.
    fn failed(&mut self, error: &str) {
        if LAST_CHUNK_ERRORS.contains(&error) {
            self.ended = false;
        } else {
            self.begin();
        }
    }

    /// Take the runs out of the reply, the last one first: each event cuts the
    /// reply's last text.
    fn take_back(&mut self) -> Vec<AcpEvent> {
        self.begin();
        std::mem::take(&mut self.runs)
            .into_iter()
            .rev()
            .filter(|run| !run.trim().is_empty())
            .map(|run| AcpEvent::TurnRetrying {
                message: String::new(),
                error_status: None,
                attempt: None,
                max_retries: None,
                retry_delay_ms: None,
                echoed_in_reply: true,
                echoed_text: Some(run),
            })
            .collect()
    }
}

/// The error and the retry banner for a thought that is gemini's retry line,
/// `[Retry <n>/<max>] <error>. Retrying in <s>s...` (`handleRetryAttempt`,
/// packages/cli/src/acp/acpSession.ts, 0.74.1). `<max>` counts the first
/// attempt too, the banner counts retries.
fn retry_notice(text: &str) -> Option<(&str, AcpEvent)> {
    let (count, rest) = text.strip_prefix("[Retry ")?.split_once("] ")?;
    let (attempt, max_attempts) = count.split_once('/')?;
    let (error, delay) = rest.strip_suffix("s...")?.rsplit_once(". Retrying in ")?;
    let delay_s: u64 = delay.parse().ok()?;
    let notice = AcpEvent::TurnRetrying {
        message: error.to_string(),
        error_status: None,
        attempt: Some(attempt.parse().ok()?),
        max_retries: Some(max_attempts.parse::<u32>().ok()?.saturating_sub(1)),
        retry_delay_ms: Some(delay_s.saturating_mul(1000)),
        echoed_in_reply: false,
        echoed_text: None,
    };
    Some((error, notice))
}

/// The mode id a chunk would carry if it is a whole `[MODE_UPDATE] <mode>`
/// marker, before it is checked against the advertised modes.
fn mode_update_marker(text: &str) -> Option<&str> {
    let mode_id = text.trim().strip_prefix("[MODE_UPDATE] ")?.trim();
    (!mode_id.is_empty()).then_some(mode_id)
}

/// The mode id carried by a `[MODE_UPDATE] <mode>` chunk, if this chunk IS
/// one.
///
/// gemini-cli announces approval-mode changes as PROSE rather than as the
/// `current_mode_update` the protocol has for it: `handleApprovalModeChanged`
/// pushes an `agent_message_chunk` whose entire content is
/// `[MODE_UPDATE] ${payload.mode}` (packages/cli/src/acp/acpSession.ts, 0.60.0).
/// Rendered as-is that is a literal assistant bubble, and codeg's own mode
/// selector never follows the switch the user just made in the agent.
///
/// Two guards keep this from eating real prose:
///
/// - the marker is matched against the WHOLE trimmed chunk, never as a
///   substring, so an assistant paragraph that happens to quote the marker
///   mid-sentence still renders;
/// - the id must be one the agent ADVERTISED for this session, not a mode name
///   we hardcoded. That is both tighter and self-maintaining: `plan` only
///   exists when `isPlanEnabled()` (`buildAvailableModes`), so at a session
///   without it a user typing `[MODE_UPDATE] plan` gets their own text back
///   instead of a silent swallow, and a mode gemini adds later needs no change
///   here. Before the modes handshake lands there is nothing to match against
///   and this returns `None` — prose, which is the safe direction: showing one
///   ugly literal beats eating a reply.
///
/// Residual risk, accepted knowingly: gemini emits one chunk per model stream
/// event with boundaries it chooses, so a reply that DISCUSSES the marker could
/// in principle split so that one whole chunk is exactly `[MODE_UPDATE] yolo`.
/// That would both swallow the line and desync codeg's mode selector (the event
/// is latched into `modes.current_mode_id`) until the next real switch. There
/// is no signal on the wire that separates that chunk from a genuine one, and
/// the alternative — rendering the literal on every real mode switch — is the
/// common case rather than the pathological one.
///
/// NOT consulted by `is_agent_output_update`, which is sync and has no
/// session state to read the advertised modes from. Same call as the pi banner
/// makes, for the same reason: counting one of these as output is the safe
/// direction, and the turn it would have to mislabel — one carrying a mode
/// update and nothing else — does not occur, since the mid-turn switch gemini
/// makes (`exit_plan_mode`) always lands alongside its own tool call.
async fn mode_update_chunk(state: &SharedState, text: &str) -> Option<String> {
    let mode_id = mode_update_marker(text)?;
    state
        .read()
        .await
        .modes
        .as_ref()?
        .available_modes
        .iter()
        .any(|mode| mode.id == mode_id)
        .then(|| mode_id.to_string())
}

/// Rebuild a tool call's `raw_input` from its kind (lowercased, as the events
/// spell it), title and locations.
///
/// gemini-cli puts NO `rawInput` on the ACP wire at all: a call arrives as
/// title + kind + locations + content and nothing else (`acpSession.ts`,
/// 0.60.0). codeg classifies a live call by the SHAPE of its input, so with
/// none of it every gemini tool lands on the generic card named after its own
/// title — no Bash card, no file card, no diff header.
///
/// This is a whitelist of exact title formats and NOT a match on `kind`,
/// because `kind` cannot identify the tool: `search` covers glob, grep AND web
/// search, and every MCP tool is hardcoded to `other` (`DiscoveredMCPTool`).
/// Synthesizing off `kind` alone would actively mislabel calls — codeg reads a
/// bare `pattern` as grep and a bare `query` as web search, so a guessed
/// `{"pattern": title}` would turn every glob into a grep. Not synthesizing
/// costs a generic card; guessing wrong invents a card that states something
/// untrue, so anything unrecognized returns `None` on purpose. Two formats are
/// deliberately left out for exactly that reason:
///
/// - glob and grep can both title themselves a bare `'<pattern>'`. Note it is
///   `grep.ts` that collides with `glob.ts`, NOT the `ripGrep.ts` that normally
///   serves this kind: ripgrep appends ` within …` unconditionally (its
///   `dir_path` defaults to `"."`), while glob and the plain-grep fallback both
///   append it only when `dir_path` is set. So the collision only happens on
///   machines without ripgrep — which is exactly the kind of "usually fine"
///   that makes guessing here a bad trade.
/// - web-fetch's prompt variant carries a `prompt`, not a `url`, so there is no
///   honest shape to emit; above 100 chars it is truncated to 97 + `...` as
///   well.
///
/// Every format below is the tool's own `getDisplayTitle()`, which the ACP
/// layer prefers over `getDescription()`. That preference is what makes the
/// `execute` rule exact: shell overrides `getDisplayTitle()` to return
/// `params.command` verbatim, so the title IS the command. (`getDescription()`
/// is the one that swaps in the model's prose description for commands over
/// 150 chars — it feeds the CLI's own TUI and never reaches the wire. Reading
/// that function instead would have made this rule render a Bash card whose
/// `$ …` line was an English sentence.)
fn synthesize_tool_input(
    kind: &str,
    title: &str,
    locations: &[ToolCallLocation],
) -> Option<String> {
    let title = title.trim();
    let input = match kind {
        "execute" if !title.is_empty() => serde_json::json!({ "command": title }),
        // NOTE: no `edit`/write-file rule on purpose. gemini ships the edit as a
        // `diff` content block on both the permission and completion frames
        // (`acpSession.ts`), so `synthesize_edit_input_from_diffs` — which the
        // shared handling runs instead of this — already rebuilds a real
        // `{old_string, new_string}` for it. A `{file_path}` here could only
        // ever fire on a frame that carries NO diff, and there it would make
        // things worse, not better: `inferFromInput` sees a path plus
        // `kind: edit` and returns "edit", which renders through EditToolInput
        // and shows BLANK because the old/new strings it reads are absent. A
        // generic card beats an empty edit card.
        //
        // read-file reports exactly one location, carrying the resolved
        // absolute path and `params.start_line` (`read-file.ts
        // toolLocations()`). One location is a sound discriminator because
        // `toolLocations()` is overridden by only three tools in the whole
        // tree — read-file, write-file and edit — and everything else inherits
        // `tools.ts`'s `return []`. So every OTHER Read-kind tool
        // (read_many_files, read-mcp-resource, the shell-background and
        // tracker tools) reports ZERO, not several.
        //
        // The line becomes `offset`, which is the key codeg's file card reads
        // (`content-parts-renderer.tsx`, `FileToolInput`); `start_line` is not
        // in its vocabulary and would render nothing.
        "read" if locations.len() == 1 => {
            let location = &locations[0];
            match location.line {
                Some(line) => serde_json::json!({ "file_path": location.path, "offset": line }),
                None => serde_json::json!({ "file_path": location.path }),
            }
        }
        "search" => serde_json::json!({
            "query": title
                .strip_prefix("Searching the web for: \"")?
                .strip_suffix('"')?,
        }),
        "fetch" => serde_json::json!({
            "url": title.strip_prefix("Fetching content from: ")?,
        }),
        _ => return None,
    };
    Some(input.to_string())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::Arc;

    use agent_client_protocol::schema::v1::{Diff, ToolCallContent};
    use codeg_protocol::agent::{AgentEvent, ItemBody, TurnId, TurnOrigin};
    use serde_json::{json, Value};
    use tokio::sync::RwLock;

    use super::*;
    use crate::acp::dialect::{dialect_for, LaunchChannel};
    use crate::acp::items::ItemMapper;
    use crate::acp::session_state::{LiveContentBlock, SessionState, Transcript};
    use crate::acp::types::{ConnectionStatus, SessionModeInfo, SessionModeStateInfo};
    use crate::agents::home_view;
    use crate::models::agent::AgentType;

    #[test]
    fn a_launch_in_a_view_opens_it_as_its_home() {
        let launched = |runtime: &BTreeMap<String, String>| {
            let mut env: Vec<(String, String)> = runtime.clone().into_iter().collect();
            let launch = Launch {
                agent: AgentType::Gemini,
                family: AgentType::Gemini,
                channel: LaunchChannel::Npx,
                knob_env: runtime,
                runtime_env: runtime,
                cwd: Path::new("/work"),
            };
            let changed = dialect_for(AgentType::Gemini).launch_env(&launch, &mut env);
            (changed, env)
        };
        let own = "/home/own".to_string();
        let mut runtime = BTreeMap::from([("GEMINI_CLI_HOME".to_string(), own)]);
        let own = vec![("GEMINI_CLI_HOME".to_string(), "/home/own".to_string())];
        assert_eq!(launched(&runtime), (false, own));
        runtime.insert(home_view::LAUNCH_KEY.to_string(), "/data/view".to_string());
        let view = vec![("GEMINI_CLI_HOME".to_string(), "/data/view".to_string())];
        assert_eq!(launched(&runtime), (true, view));
    }

    fn gemini_state() -> SharedState {
        Arc::new(RwLock::new(SessionState::new(
            "conn-gemini-dialect".to_string(),
            AgentType::Gemini,
            None,
            "main".to_string(),
            None,
        )))
    }

    /// A session WITHOUT plan mode, which is what `isPlanEnabled() == false`
    /// advertises.
    async fn advertise_modes(state: &SharedState) {
        state.write().await.modes = Some(SessionModeStateInfo {
            current_mode_id: "default".to_string(),
            available_modes: ["default", "autoEdit", "yolo"]
                .into_iter()
                .map(|id| SessionModeInfo {
                    id: id.to_string(),
                    name: id.to_string(),
                    description: None,
                })
                .collect(),
        });
    }

    #[test]
    fn the_built_in_speaks_gemini() {
        assert_eq!(
            dialect_for(AgentType::Gemini).name(),
            std::any::type_name::<Gemini>()
        );
    }

    /// gemini-cli announces an approval-mode switch as a prose chunk reading
    /// `[MODE_UPDATE] <mode>` (`handleApprovalModeChanged`,
    /// packages/cli/src/acp/acpSession.ts 0.60.0). The ids are the four
    /// `ApprovalMode` values, and `plan` is only advertised when
    /// `isPlanEnabled()` (`buildAvailableModes`, packages/cli/src/acp/acpUtils.ts).
    #[tokio::test]
    async fn gemini_mode_update_marker_is_recognized_only_as_a_whole_chunk() {
        let state = gemini_state();

        assert_eq!(
            mode_update_chunk(&state, "[MODE_UPDATE] yolo").await,
            None,
            "before the modes handshake there is nothing to match against: prose"
        );

        advertise_modes(&state).await;

        assert_eq!(
            mode_update_chunk(&state, "[MODE_UPDATE] yolo").await,
            Some("yolo".to_string()),
            "the real marker is the whole chunk and nothing else"
        );
        assert_eq!(
            mode_update_chunk(&state, "  [MODE_UPDATE] autoEdit\n").await,
            Some("autoEdit".to_string()),
            "surrounding whitespace is not prose"
        );

        assert_eq!(
            mode_update_chunk(&state, "[MODE_UPDATE] plan").await,
            None,
            "plan is not advertised by this session, so this is the user's text"
        );
        assert_eq!(
            mode_update_chunk(&state, "[MODE_UPDATE] ").await,
            None,
            "an empty id matches no advertised mode"
        );
        assert_eq!(
            mode_update_chunk(
                &state,
                "Run it again and you'll see [MODE_UPDATE] yolo in the output.",
            )
            .await,
            None,
            "a reply that QUOTES the marker mid-sentence must still render"
        );
        assert_eq!(
            mode_update_chunk(&state, "[MODE_UPDATE] yolo\n\nSwitched. Want me to continue?")
                .await,
            None,
            "the marker never arrives glued to prose; matching a prefix would eat the reply"
        );
    }

    async fn chunk_edit(state: &SharedState, stream: ChunkStream, text: &str) -> Option<ChunkEdit> {
        let mut memory = DialectState::default();
        let read = Gemini.chunk_frame(
            ChunkFrame {
                agent: AgentType::Gemini,
                stream,
                text,
                message_id: None,
                meta: None,
            },
            state,
            &mut memory,
        )?;
        Some(read.await)
    }

    /// The hook drops the marker chunk for the mode event, leaves prose and
    /// the reasoning stream alone, and never takes the lock for prose.
    #[tokio::test]
    async fn a_mode_update_chunk_becomes_the_mode_event() {
        let state = gemini_state();
        advertise_modes(&state).await;

        let edit = chunk_edit(&state, ChunkStream::Message, "[MODE_UPDATE] yolo")
            .await
            .expect("a marker is read");
        assert!(edit.drop);
        assert!(
            matches!(edit.events.as_slice(), [AcpEvent::ModeChanged { mode_id }] if mode_id == "yolo"),
            "{:?}",
            edit.events
        );

        let unadvertised = chunk_edit(&state, ChunkStream::Message, "[MODE_UPDATE] plan")
            .await
            .expect("a marker is read");
        assert!(!unadvertised.drop && unadvertised.events.is_empty());

        assert!(chunk_edit(&state, ChunkStream::Message, "Hello there.").await.is_none());
        assert!(chunk_edit(&state, ChunkStream::Thought, "[MODE_UPDATE] yolo").await.is_none());
    }

    fn said(text: &str) -> Value {
        json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": text},
        })
    }

    fn thought(text: &str) -> Value {
        json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": {"type": "text", "text": text},
        })
    }

    /// The last chunk's usage, once a request is through.
    fn usage() -> Value {
        json!({"sessionUpdate": "usage_update", "used": 10, "size": 100})
    }

    /// What gemini 0.74.1 sends for a retry: the line when an attempt fails
    /// with `error`, then, the wait over, the thought that starts the next one.
    fn retry(error: &str) -> [Value; 2] {
        [
            thought(&format!("[Retry 1/4] {error}. Retrying in 1s...")),
            json!({
                "sessionUpdate": "agent_thought_chunk",
                "content": {
                    "type": "text",
                    "text": "_[Stream interrupted. Retrying response...]_",
                },
                "_meta": {"retry": true},
            }),
        ]
    }

    /// The first reply chunk after a retry.
    fn said_again(text: &str) -> Value {
        json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": text},
            "_meta": {"retry": true, "reset": true},
        })
    }

    /// The events a turn's updates become, read as the connection reads them.
    async fn turn_events(updates: impl IntoIterator<Item = Value>) -> Vec<AcpEvent> {
        let state = gemini_state();
        let mut memory = DialectState::default();
        let mut events = Vec::new();
        Gemini.turn_started(&mut memory);
        for update in updates {
            let params = json!({ "update": update });
            let frame = RawFrame {
                method: "session/update",
                params: &params,
            };
            assert!(!Gemini.observe_turn_frame(&frame, "s1", &mut memory));
            let stream = match frame.session_update_kind() {
                Some("agent_message_chunk") => ChunkStream::Message,
                Some("agent_thought_chunk") => ChunkStream::Thought,
                _ => continue,
            };
            let text = update["content"]["text"].as_str().expect("a text chunk");
            let chunk = ChunkFrame {
                agent: AgentType::Gemini,
                stream,
                text,
                message_id: None,
                meta: update["_meta"].as_object(),
            };
            let edit = match Gemini.chunk_frame(chunk, &state, &mut memory) {
                Some(edit) => edit.await,
                None => ChunkEdit::default(),
            };
            events.extend(edit.events);
            if edit.drop {
                continue;
            }
            let text = text.to_string();
            events.push(match stream {
                ChunkStream::Message => AcpEvent::ContentDelta {
                    text,
                    parent_tool_use_id: None,
                    message_id: None,
                },
                ChunkStream::Thought => AcpEvent::Thinking {
                    text,
                    parent_tool_use_id: None,
                    message_id: None,
                },
            });
        }
        events
    }

    /// The reply's texts after `events`, which the live message, the
    /// transcript's items and a personal assistant's reply must agree on.
    fn reply_texts(events: &[AcpEvent]) -> Vec<String> {
        let now = chrono::Utc::now();
        let turn = TurnId::new("t1");
        let mut live = SessionState::new(
            "conn-gemini-dialect".to_string(),
            AgentType::Gemini,
            None,
            "main".to_string(),
            None,
        );
        live.turn_in_flight = true;
        live.apply_event(&AcpEvent::StatusChanged {
            status: ConnectionStatus::Prompting,
        });
        live.reply_turns.open("reply".to_string());
        let mut mapper = ItemMapper::new(AgentType::Gemini, "seg");
        let mut told = vec![AgentEvent::TurnStarted {
            turn_id: turn.clone(),
            attempt: 1,
            origin: TurnOrigin::Prompt,
        }];
        for event in events {
            live.apply_event(event);
            told.extend(mapper.map(event, Some(&turn), now));
        }
        let mut transcript = Transcript::new();
        for (seq, event) in (1..).zip(&told) {
            transcript.apply_event(seq, event, now);
        }

        let shown: Vec<String> = live
            .live_message
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(|block| match block {
                LiveContentBlock::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        let items: Vec<String> = transcript
            .items()
            .filter_map(|item| match &item.body {
                ItemBody::AssistantText { text } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(items, shown);
        let reply = live.reply_turns.snapshot("reply").expect("the reply");
        let runs: Vec<&str> = reply.texts.iter().map(|run| run.text.as_str()).collect();
        let shown_runs: Vec<&str> = shown.iter().map(|text| text.trim()).collect();
        assert_eq!(runs, shown_runs);
        shown
    }

    /// A reply that broke off and was asked for again shows once, and the wait
    /// before it is the retry banner, not reasoning.
    #[tokio::test]
    async fn a_reply_after_a_retry_shows_once() {
        let [failed, again] = retry("NO_FINISH_REASON");
        let mut updates = vec![
            thought("**Plan**\nAnswer it"),
            said("The answer "),
            said("is"),
            failed,
        ];
        let events = turn_events(updates.clone()).await;
        assert!(
            matches!(
                events.last(),
                Some(AcpEvent::TurnRetrying {
                    message,
                    attempt: Some(1),
                    max_retries: Some(3),
                    retry_delay_ms: Some(1000),
                    echoed_in_reply: false,
                    ..
                }) if message == "NO_FINISH_REASON"
            ),
            "{events:?}"
        );
        assert_eq!(reply_texts(&events), ["The answer is"]);

        updates.extend([again, said_again("The answer "), said("is 42.")]);
        let events = turn_events(updates).await;
        assert_eq!(reply_texts(&events), ["The answer is 42."]);
        let thoughts = events
            .iter()
            .filter(|event| matches!(event, AcpEvent::Thinking { .. }))
            .count();
        assert_eq!(thoughts, 1, "{events:?}");
    }

    /// Everything the request said goes, however its thoughts split it, and an
    /// attempt can break off more than once.
    #[tokio::test]
    async fn a_retry_takes_back_every_text_of_its_request() {
        let mut updates = vec![said("One. "), thought("**Next**\nThe rest"), said("Two")];
        updates.extend(retry("NO_FINISH_REASON"));
        updates.extend([thought("**Again**\nFrom the start"), said_again("One")]);
        updates.extend(retry("fetch failed"));
        updates.push(said_again("One. Two."));
        assert_eq!(reply_texts(&turn_events(updates).await), ["One. Two."]);
    }

    /// A reply that ended in a malformed call sent its usage before it failed.
    /// It goes all the same, and what the request before it said stays.
    #[tokio::test]
    async fn a_retry_takes_back_a_reply_that_ended_in_a_malformed_call() {
        let mut updates = vec![said("Now b"), usage()];
        updates.extend(retry("MALFORMED_FUNCTION_CALL"));
        updates.push(said_again("Then b."));
        assert_eq!(
            reply_texts(&turn_events(updates.clone()).await),
            ["Then b."]
        );

        let mut after_another = vec![said("Done with a."), usage()];
        after_another.extend(updates);
        assert_eq!(
            reply_texts(&turn_events(after_another).await),
            ["Done with a.\n\nThen b."]
        );
    }

    /// Gemini goes on by itself after a whole answer, and that request breaks
    /// off before it said anything: the retry is not the answer's.
    #[tokio::test]
    async fn a_retry_leaves_a_finished_answer_alone() {
        for error in ["NO_FINISH_REASON", "NO_RESPONSE_TEXT", "fetch failed"] {
            let mut updates = vec![said("Done with a. "), usage()];
            updates.extend(retry(error));
            updates.push(said_again("Now b"));
            updates.extend(retry(error));
            updates.push(said_again("Then b."));
            assert_eq!(
                reply_texts(&turn_events(updates).await),
                ["Done with a.\n\nThen b."],
                "{error}"
            );
        }

        // The second usage is that of the request that failed.
        let mut updates = vec![said("Done with a. "), usage(), usage()];
        updates.extend(retry("MALFORMED_FUNCTION_CALL"));
        updates.push(said_again("Then b."));
        assert_eq!(
            reply_texts(&turn_events(updates).await),
            ["Done with a. Then b."]
        );
    }

    /// Once a call runs, or another turn, there is nothing to take back.
    #[tokio::test]
    async fn a_call_or_a_new_turn_settles_the_text_before_it() {
        let mut memory = DialectState::default();
        memory.get_or_default::<RequestText>().text("Listing.");
        frame_input_with(&mut memory, Some("ls"), Some("execute"), None, None).await;
        let left = memory.get_or_default::<RequestText>().take_back();
        assert!(left.is_empty(), "{left:?}");

        memory.get_or_default::<RequestText>().text("Two files.");
        Gemini.turn_started(&mut memory);
        let left = memory.get_or_default::<RequestText>().take_back();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn only_the_whole_retry_line_is_a_retry_notice() {
        let quota = "You exceeded your quota. Please wait. Retrying in 20s. [429]";
        match retry_notice(&format!("[Retry 2/10] {quota}. Retrying in 21s...")) {
            Some((
                error,
                AcpEvent::TurnRetrying {
                    message,
                    attempt,
                    max_retries,
                    retry_delay_ms,
                    ..
                },
            )) => {
                assert_eq!((error, message.as_str()), (quota, quota));
                assert_eq!((attempt, max_retries), (Some(2), Some(9)));
                assert_eq!(retry_delay_ms, Some(21_000));
            }
            other => panic!("not read: {other:?}"),
        }
        for prose in [
            "**Retry**\nRetrying in 1s...",
            "[Retry 1/4] It failed.",
            "[Retry later] It failed. Retrying in 1s...",
            "I saw [Retry 1/4] It failed. Retrying in 1s...",
        ] {
            assert!(retry_notice(prose).is_none(), "{prose}");
        }
    }

    fn gemini_location(path: &str, line: Option<u32>) -> ToolCallLocation {
        ToolCallLocation::new(path).line(line)
    }

    /// gemini ships no `rawInput`, so the arguments have to come back out of the
    /// title. Titles below are the tools' own `getDisplayTitle()` in 0.60.0.
    ///
    /// The negative half is the point of the whitelist: synthesizing the wrong
    /// shape is worse than synthesizing nothing, because codeg classifies on
    /// shape and would render a card that names the wrong tool.
    #[test]
    fn gemini_tool_input_is_synthesized_only_from_identifying_titles() {
        let synth = synthesize_tool_input;

        // shell: `getDisplayTitle()` returns `params.command` verbatim, so a
        // command over the 150-char `getDescription()` threshold still arrives
        // whole rather than as the model's prose description.
        assert_eq!(
            synth("execute", "pnpm eslint .", &[]),
            Some(r#"{"command":"pnpm eslint ."}"#.to_string())
        );
        let long = format!("echo {}", "x".repeat(200));
        assert_eq!(
            synth("execute", &long, &[]),
            Some(serde_json::json!({ "command": long }).to_string()),
            "the wire title is the raw command at any length"
        );
        assert_eq!(synth("execute", "   ", &[]), None);

        // write-file is deliberately NOT synthesized: gemini ships a `diff`
        // block that `synthesize_edit_input_from_diffs` turns into a real edit
        // input, and a bare `{file_path}` under `kind: edit` would render an
        // EditToolInput card with nothing in it.
        assert_eq!(
            synth(
                "edit",
                "Writing to src/main.rs",
                &[gemini_location("/repo/src/main.rs", None)],
            ),
            None,
            "the diff path owns edits; a path-only input renders a blank edit card"
        );

        // read-file reports exactly one location; read_many_files shares the
        // kind but reports several.
        assert_eq!(
            synth(
                "read",
                "src/lib.rs",
                &[gemini_location("/repo/src/lib.rs", Some(42))],
            ),
            Some(r#"{"file_path":"/repo/src/lib.rs","offset":42}"#.to_string()),
            "the line is reported as `offset` — the key the file card actually reads"
        );
        assert_eq!(
            synth("read", "2 files", &[]),
            None,
            "read_many_files inherits `toolLocations() -> []`, so a Read with no \
             location is what it actually looks like on the wire"
        );

        assert_eq!(
            synth("search", "Searching the web for: \"rust borrow\"", &[]),
            Some(r#"{"query":"rust borrow"}"#.to_string())
        );
        assert_eq!(
            synth("fetch", "Fetching content from: https://example.com", &[]),
            Some(r#"{"url":"https://example.com"}"#.to_string())
        );

        // The deliberate omissions. glob and grep are BOTH `'<pattern>'` under
        // kind `search`, so a `{"pattern": …}` guess would render every glob as
        // a grep; web-fetch's prompt variant has already truncated its argument.
        assert_eq!(
            synth("search", "'**/*.rs'", &[]),
            None,
            "a bare pattern is glob, or grep on a machine without ripgrep — do not guess"
        );
        assert_eq!(
            synth("search", "'TODO' within ./", &[]),
            None,
            "ripgrep's ` within …` shape is still a pattern search, not a web search"
        );
        assert_eq!(
            synth(
                "fetch",
                "Processing URLs and instructions from prompt: \"summarize http://a...\"",
                &[],
            ),
            None,
            "the prompt variant is truncated to 97 chars; the argument is already gone"
        );
        // Every MCP tool is hardcoded to `other` (`DiscoveredMCPTool`), and its
        // `getDisplayTitle()` returns a `command` PARAM when the server happens
        // to define one — which would look exactly like a shell call.
        assert_eq!(
            synth("other", "rm -rf /tmp/cache", &[]),
            None,
            "an MCP tool's title can impersonate a command; never synthesize for `other`"
        );
    }

    /// The input the hook hands the card for one frame.
    async fn frame_input(
        title: Option<&str>,
        kind: Option<&str>,
        content: Option<&[ToolCallContent]>,
        raw_input: Option<Value>,
    ) -> Option<String> {
        let mut memory = DialectState::default();
        frame_input_with(&mut memory, title, kind, content, raw_input).await
    }

    async fn frame_input_with(
        memory: &mut DialectState,
        title: Option<&str>,
        kind: Option<&str>,
        content: Option<&[ToolCallContent]>,
        mut raw_input: Option<Value>,
    ) -> Option<String> {
        let state = gemini_state();
        let mut raw_output = None;
        let mut meta = None;
        let edit = Gemini.tool_frame(
            ToolFrame {
                agent: AgentType::Gemini,
                tool_call_id: "t1",
                opening: false,
                name: None,
                title,
                kind,
                status: Some("completed"),
                content,
                locations: None,
                raw_input: &mut raw_input,
                raw_output: &mut raw_output,
                meta: &mut meta,
            },
            &state,
            memory,
        )?;
        edit.await.input_text
    }

    /// The rebuilt input stands in only where the agent sent none and no
    /// `Diff` rebuilds a better one; an update without a title (gemini's
    /// failure frame) gets none.
    #[tokio::test]
    async fn the_input_is_rebuilt_only_for_a_frame_without_one() {
        assert_eq!(
            frame_input(Some("ls -la"), Some("execute"), None, None).await,
            Some(r#"{"command":"ls -la"}"#.to_string())
        );
        assert_eq!(
            frame_input(Some("ls -la"), Some("execute"), None, Some(Value::from("  "))).await,
            Some(r#"{"command":"ls -la"}"#.to_string()),
            "a blank input is no input"
        );
        assert_eq!(
            frame_input(
                Some("ls -la"),
                Some("execute"),
                None,
                Some(serde_json::json!({"command": "ls"})),
            )
            .await,
            None,
            "the agent's own input stays"
        );
        let diff = [ToolCallContent::Diff(Diff::new("/repo/a.rs", "new\n"))];
        assert_eq!(
            frame_input(Some("ls -la"), Some("execute"), Some(&diff), None).await,
            None,
            "a Diff rebuilds the input in the shared handling"
        );
        assert_eq!(frame_input(None, Some("execute"), None, None).await, None);
        assert_eq!(frame_input(Some("ls -la"), None, None, None).await, None);
    }
}
