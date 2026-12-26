//! ACP dialect for ZCode: `zcode-acp-server`, the npm bridge in front of the
//! official ZCode CLI, run on the Node runtime codeg validates for both.
//!
//! What it changes from plain ACP:
//!
//! * **Launch.** The bridge and the official CLI run on one validated Node
//!   ([`crate::acp::zcode::resolve_runtime`]), so the npx launch runs the
//!   bridge's JavaScript entry with that Node instead of its npm shim.
//! * **Handshake.** Audio input stays off (the bridge has no transcription),
//!   `session.compaction` is advertised (its V1 bridge emits that lifecycle
//!   when opted in; notices are left alone so the failure detection below
//!   keeps its text), and `fork` is off even when advertised.
//! * **New sessions.** `session/new` is a lazy placeholder: a mode is
//!   confirmed on it before the first prompt ([`AcpDialect::gate_new_session`]),
//!   announced as the mode, and not replayed afterwards; a mode change goes out
//!   as `session/set_mode` before `session/set_config_option` (only the former
//!   refreshes the bridge's plan-enabled mirror).
//! * **Turns.** Its `_zcode/turnState` frames bill each busy window
//!   ([`crate::acp::zcode_turn`]); a turn the bridge failed but answered
//!   `end_turn` is read as `refusal` ([`turn_failed`]); the terminal compaction
//!   card is written into codeg's transcript, which is ZCode's history.
//! * **Commands** codeg drives itself are not offered in the composer.

use std::path::Path;
use std::time::Duration;

use agent_client_protocol::schema::v1::{
    SessionConfigKind, SessionConfigOption, SessionConfigOptionValue,
    SetSessionConfigOptionRequest, SetSessionConfigOptionResponse,
};
use agent_client_protocol::JsonRpcResponse;
use serde_json::{Map, Value};

use super::selectors::{request_params, set_session_mode};
use super::{
    AcpDialect, AgentRequests, BoxFuture, ClientCapabilityExtras, DialectState, GatedSession,
    InitInfo, Launch, LaunchChannel, LaunchPrep, RawFrame, SelectorFlag, SessionCapability,
    SessionGate, StopContext, TurnFlag,
};
use crate::acp::error::AcpError;
use crate::acp::types::PromptCapabilitiesInfo;
use crate::acp::zcode::ZCodeRuntime;
use crate::acp::zcode_turn::{is_turn_state_method, TurnMetrics, TurnTracker};

pub struct ZCode;

/// How long the new-session gate waits for the bridge to confirm its mode.
pub const INITIAL_MODE_TIMEOUT: Duration = Duration::from_secs(60);

/// The bridge's commands codeg drives itself (the auto loop, goals, fork,
/// rewind, the prompt queue, steering), so the composer does not offer them.
pub const COMMANDS_CODEG_DRIVES: &[&str] = &["auto", "goal", "fork", "rewind", "queue", "steer"];

impl AcpDialect for ZCode {
    fn prepare_launch<'a>(
        &'a self,
        launch: &'a Launch<'a>,
        env: &'a mut Vec<(String, String)>,
    ) -> Option<BoxFuture<'a, Result<LaunchPrep, AcpError>>> {
        if launch.channel != LaunchChannel::Npx {
            return None;
        }
        Some(Box::pin(async move {
            let runtime = crate::acp::zcode::resolve_runtime(launch.knob_env, launch.cwd)
                .await
                .map_err(|error| AcpError::protocol(error.to_string()))?;
            runtime.apply(env);
            Ok::<_, AcpError>(LaunchPrep::carrying(runtime))
        }))
    }

    fn launch_program(
        &self,
        _launch: &Launch<'_>,
        prep: &mut LaunchPrep,
        command: &str,
        _resolved: Option<&Path>,
        _env: &[(String, String)],
    ) -> Option<Result<Vec<String>, AcpError>> {
        let runtime = prep.take::<ZCodeRuntime>()?;
        Some(bridge_program(&runtime, command))
    }

    fn prompt_capabilities(&self, capabilities: PromptCapabilitiesInfo) -> PromptCapabilitiesInfo {
        // The bridge rejects audio blocks (it has no transcription), so audio
        // stays off even if a release starts advertising it.
        PromptCapabilitiesInfo {
            audio: false,
            ..capabilities
        }
    }

    fn client_capabilities(&self, extras: &mut ClientCapabilityExtras) {
        // The V1 bridge emits the standard compaction lifecycle when opted in.
        // Notices stay off, so the failure detection of `stop_reason` keeps
        // reading the bridge's notice text off the reply.
        extras.session_compaction = true;
    }

    fn session_capability(
        &self,
        capability: SessionCapability,
        _init: &InitInfo<'_>,
    ) -> Option<bool> {
        (capability == SessionCapability::Fork).then_some(false)
    }

    fn gate_new_session<'a>(
        &'a self,
        agent: &'a dyn AgentRequests,
        gate: SessionGate<'a>,
    ) -> Option<BoxFuture<'a, Result<GatedSession, agent_client_protocol::Error>>> {
        Some(Box::pin(confirm_initial_mode(agent, gate)))
    }

    fn selector_flag(&self, flag: SelectorFlag) -> bool {
        matches!(
            flag,
            SelectorFlag::AnnouncesGatedMode
                | SelectorFlag::NoModeReplayAfterGate
                | SelectorFlag::ModeAlsoViaSetMode
        )
    }

    fn hides_command(&self, name: &str) -> bool {
        COMMANDS_CODEG_DRIVES.contains(&name)
    }

    fn observe_turn_frame(
        &self,
        frame: &RawFrame<'_>,
        session_id: &str,
        memory: &mut DialectState,
    ) -> bool {
        // The billing reports are per busy window, unlike the standard
        // context-occupancy `usage_update` channel, and one prompt's windows
        // add up (see `zcode_turn`). The connection hands over only the
        // prompt's own drain, so load replay and idle notifications cannot
        // seed the next turn. Both spellings are consumed; the tracker reads
        // only `_zcode/turnState`.
        if !is_turn_state_method(frame.method) {
            return false;
        }
        memory
            .get_or_default::<TurnTracker>()
            .observe(frame.method, frame.params, session_id);
        true
    }

    fn turn_started(&self, memory: &mut DialectState) {
        // A tracker is one prompt's: a cancelled prompt's goes with it, so a
        // late report never bills the next one.
        memory.clear();
    }

    fn turn_metrics<'m>(&self, memory: &'m DialectState) -> Option<&'m TurnMetrics> {
        memory.get::<TurnTracker>().and_then(TurnTracker::metrics)
    }

    fn stop_reason(&self, reason: &'static str, stop: &StopContext<'_>) -> Option<&'static str> {
        turn_failed(reason, stop.meta, stop.last_reply_chunk, stop.earlier_reply)
            .then_some("refusal")
    }

    fn turn_flag(&self, flag: TurnFlag) -> bool {
        matches!(
            flag,
            TurnFlag::TracksLastReplyChunk | TurnFlag::RecordsCompactionCard
        )
    }
}

/// The program the npx launch runs: the validated Node, then the bridge's
/// JavaScript entry behind `command`. Using the same Node for the bridge and
/// the official CLI bypasses npm shims that might pick an older Node on PATH.
fn bridge_program(runtime: &ZCodeRuntime, command: &str) -> Result<Vec<String>, AcpError> {
    let entry = crate::acp::zcode::bridge_entry(Path::new(command)).ok_or_else(|| {
        AcpError::protocol(crate::acp::zcode::bridge_entry_missing_message(command))
    })?;
    Ok(vec![
        runtime.node.to_string_lossy().into_owned(),
        entry.to_string_lossy().into_owned(),
    ])
}

/// Confirm a mode on the lazy new session before the first prompt; loaded
/// sessions do not pass through here. The mode goes out as `session/set_mode`
/// then `session/set_config_option`, and the session may prompt only once the
/// answer's `mode` selector holds it.
async fn confirm_initial_mode(
    agent: &dyn AgentRequests,
    gate: SessionGate<'_>,
) -> Result<GatedSession, agent_client_protocol::Error> {
    let mode = crate::acp::zcode::initial_mode(
        gate.preferred_mode,
        gate.preferred_config,
        gate.available_modes,
    );
    let options = tokio::time::timeout(
        INITIAL_MODE_TIMEOUT,
        set_mode_and_read_options(agent, gate.session_id, &mode),
    )
    .await
    .map_err(|_| {
        agent_client_protocol::util::internal_error(
            "ZCode did not confirm the initial mode within 60 seconds; the session will not send a prompt",
        )
    })??;
    if selected_value(&options, "mode").as_deref() != Some(mode.as_str()) {
        return Err(agent_client_protocol::util::internal_error(
            "ZCode did not confirm the initial mode; the session will not send a prompt",
        ));
    }
    let config_options = serde_json::to_value(&options).map_err(|e| {
        agent_client_protocol::util::internal_error(format!(
            "the confirmed config options do not serialize: {e}"
        ))
    })?;
    let mut preferred_config = gate.preferred_config.clone();
    preferred_config.insert("mode".to_string(), mode);
    Ok(GatedSession {
        config_options: Some(config_options),
        preferred_config,
    })
}

/// A mode change, the bridge's way: `session/set_mode` first, then the
/// `session/set_config_option` whose answer lists the options. Both go out as
/// the typed requests serialize, and both answers are decoded through their
/// typed responses, so a malformed answer fails exactly as on the typed
/// exchange (and an option this build cannot read is skipped one entry at a
/// time).
async fn set_mode_and_read_options(
    agent: &dyn AgentRequests,
    session_id: &str,
    mode: &str,
) -> Result<Vec<SessionConfigOption>, agent_client_protocol::Error> {
    const SET_CONFIG_OPTION: &str = "session/set_config_option";
    set_session_mode(agent, session_id, mode).await?;
    let set_option = SetSessionConfigOptionRequest::new(
        session_id.to_string(),
        "mode",
        SessionConfigOptionValue::value_id(mode.to_string()),
    );
    let answer = agent
        .request(SET_CONFIG_OPTION, request_params(SET_CONFIG_OPTION, &set_option)?)
        .await?;
    let answer =
        <SetSessionConfigOptionResponse as JsonRpcResponse>::from_value(SET_CONFIG_OPTION, answer)?;
    Ok(answer.config_options)
}

/// The value the select option `id` currently holds.
fn selected_value(options: &[SessionConfigOption], id: &str) -> Option<String> {
    options
        .iter()
        .find(|option| option.id.to_string() == id)
        .and_then(|option| match &option.kind {
            SessionConfigKind::Select(select) => Some(select.current_value.to_string()),
            _ => None,
        })
}

/// The notices `zcode-acp-server` sends as the turn's last reply chunk when it
/// ends a failed turn `end_turn` instead of failing the prompt, as (start, end,
/// failed only when it is the turn's sole reply) in each language its messages
/// come in (`src/i18n.ts`: `turnFailed`, `contentBlocked`, `requestFailed`).
/// The failure detail sits between start and end. The content-safety notice
/// also ends a prompt whose reply was done when the background follow-up the
/// bridge held it open for is refused (`heldFollowUpFailed`'s place), which the
/// bridge counts as completed; only a turn that streamed no reply before it
/// failed.
pub const ZCODE_FAILED_TURN_NOTICES: &[(&str, &str, bool)] = &[
    (
        "[Turn failed: ",
        "This reply was not completed — resolve the cause above, then resend.]",
        false,
    ),
    (
        "[回合失败：",
        "本次回复未完成——请先处理上述问题，再重新发送。]",
        false,
    ),
    (
        "[Request blocked by the provider's content-safety check: ",
        "or continue in a new conversation.]",
        true,
    ),
    (
        "[请求被模型服务商的内容安全检查拦截：",
        "或新开会话继续。]",
        true,
    ),
    (
        "[Request failed: ",
        "The session is still usable — please resend.]",
        false,
    ),
    ("[请求失败：", "会话仍可用，请重新发送消息重试。]", false),
];

/// The notices `zcode-acp-server` streams as reply chunks of its own besides
/// the failure ones above (`src/i18n.ts` at 0.118.5, every message there that
/// is one bracketed line, in each language): retries, recoveries, queued
/// prompts, sandbox and filesystem-permission hints, sub-agent status lines.
/// As (start, end), the text around the message's placeholders (the sub-agent
/// lines end on their counts, so only their start is matched). They can come
/// before the attempt whose reply follows, so they are not the model's reply.
pub const ZCODE_BRIDGE_NOTICES: &[(&str, &str)] = &[
    // backendRecovered (en)
    ("[Backend process was interrupted; it has been restarted and the session restored — continuing the task (", ")…]"),
    // backendRecovered (zh)
    ("[后端进程异常中断，已重启并恢复会话，自动继续刚才的任务 (", ")…]"),
    // fsPermDeniedHint (en)
    ("[A command was denied by filesystem permissions (Permission denied): ", ". This is not a sandbox block and cannot be granted via popup — check the directory's permissions (chmod/chown) or macOS privacy settings, or steer the agent to a path it may access. (One-time notice per path.)]"),
    // fsPermDeniedHint (zh)
    ("[命令被文件系统权限拒绝(Permission denied):", "。这不是沙箱拦截,弹窗无法放行——请检查该目录的权限(chmod/chown)或 macOS 隐私设置,或让 Agent 改用有权限的路径。(同一路径仅提示一次。)]"),
    // goalBackendRecovered (en)
    ("[Backend process was interrupted; the auto task recovered automatically and is continuing…]", "]"),
    // goalBackendRecovered (zh)
    ("[后端进程异常中断，auto 任务已自动恢复并继续…]", "]"),
    // heldFollowUpFailed (en)
    ("[A background follow-up turn failed; its partial result stays in the conversation — send a message to continue.]", "]"),
    // heldFollowUpFailed (zh)
    ("[后台跟进回合失败；已完成的结果仍保留在对话中——发送一条消息即可继续。]", "]"),
    // messageSwallowedByTurn (en)
    ("[The message was merged into a still-generating turn and will be dropped; please resend it.]", "]"),
    // messageSwallowedByTurn (zh)
    ("[消息被并入仍在生成的回合，将被丢弃，请重新发送]", "]"),
    // networkRetry (en)
    ("[Network error, retrying (", ")…]"),
    // networkRetry (zh)
    ("[网络异常，正在重试 (", ")…]"),
    // promptQueuedBehindTurn (en)
    ("[The previous reply is still generating; sending once it finishes…]", "]"),
    // promptQueuedBehindTurn (zh)
    ("[上一个回复仍在生成，等待结束后发送…]", "]"),
    // sandboxAskUndeliveredContinuation (en)
    ("[The sandbox grant request for ", " could not be delivered (client error or connection drop) — no user decision was obtained; the write stays denied. Write inside already-granted directories, or adjust the plan and continue the task.]"),
    // sandboxAskUndeliveredContinuation (zh)
    ("[沙箱授权请求未能送达(客户端错误或连接中断),未获得用户决定:", " 的写入仍被沙箱拒绝。请改在已授权的目录内完成写入,或调整方案后继续任务。]"),
    // sandboxAskUndeliveredHint (en)
    ("[The sandbox grant request for ", " could not be delivered (client error or connection drop); it is treated as ungranted for now — no decision was saved, and the same write will ask again after the cooldown.]"),
    // sandboxAskUndeliveredHint (zh)
    ("[沙箱授权请求未能送达客户端(客户端错误或连接中断):", " 暂按未授权处理;未保存任何决定,冷却后同类写入会再次询问。]"),
    // sandboxContinuationFailed (en)
    ("[Sandbox granted, but the automatic continuation failed: ", ". Resend a message (e.g. \"continue the previous task\") to resume the work.]"),
    // sandboxContinuationFailed (zh)
    ("[沙箱已放行,但自动续接失败:", "。请重新发送一条消息(例如\"继续刚才的任务\")以恢复工作。]"),
    // sandboxContinuationPrompt (en)
    ("[Sandbox granted ", "; please continue the previous task.]"),
    // sandboxContinuationPrompt (zh)
    ("[沙箱已放行 ", ",请继续刚才的任务。]"),
    // sandboxDeniedContinuationFailed (en)
    ("[Sandbox grant declined, but the automatic continuation failed: ", ". Resend a message (e.g. \"continue the previous task\") to carry on.]"),
    // sandboxDeniedContinuationFailed (zh)
    ("[已拒绝沙箱放行,但自动续接失败:", "。请重新发送一条消息(例如\"继续刚才的任务\")以继续。]"),
    // sandboxDenyListedHint (en)
    ("[", " (you chose \"Always reject\" earlier). Edit that file's deny array to undo.]"),
    // sandboxDenyListedHint (zh)
    ("[", " 的 deny 列表中(你之前选择过始终拒绝)。要撤销,编辑该文件的 deny 数组即可。]"),
    // sandboxGenericDenialHint (en)
    ("[The sandbox denied a write outside the whitelist. To grant a directory: choose Allow in the popup, or edit ~/.config/zcode-acp/sandbox.json and restart the session.]", "]"),
    // sandboxGenericDenialHint (zh)
    ("[沙箱拒绝了白名单外的写入。可放行目录:在弹窗中选择允许,或编辑 ~/.config/zcode-acp/sandbox.json 后重启会话。]", "]"),
    // sandboxOverBroadHint (en)
    ("[", " is too broad ($HOME or an ancestor) for a popup grant; to allow it, edit the allow list in ~/.config/zcode-acp/sandbox.json by hand.]"),
    // sandboxOverBroadHint (zh)
    ("[", " 范围过宽($HOME 或其上级),沙箱不会弹窗放行;确需放行请手动编辑 ~/.config/zcode-acp/sandbox.json 的 allow 列表。]"),
    // sandboxProtectedHint (en)
    ("[This path is sandbox-protected (the global config dir ~/.config/zcode-acp/, a workspace's own .zcode/acp/ config dir, or .git under strictGit) and cannot be granted via popup. strictGit can be disabled in ~/.config/zcode-acp/sandbox.json.]", "]"),
    // sandboxProtectedHint (zh)
    ("[该路径受沙箱保护(全局配置目录 ~/.config/zcode-acp/、工作区自身的配置目录 .zcode/acp/ 或 strictGit 的 .git),不能通过弹窗放行。strictGit 可在 ~/.config/zcode-acp/sandbox.json 中关闭。]", "]"),
    // sandboxRejectAlwaysPersisted (en)
    ("[Recorded as always-rejected: ", ", editable to undo).]"),
    // sandboxRejectAlwaysPersisted (zh)
    ("[已记入始终拒绝 ", " 的 deny 列表,可编辑撤销)。]"),
    // sandboxRejectAlwaysUnpersisted (en)
    ("[Rejected ", " (config not writable, nothing persisted; the same write will ask again.)]"),
    // sandboxRejectAlwaysUnpersisted (zh)
    ("[已拒绝 ", "(配置不可写,未持久化,同类写入下次仍会询问。)]"),
    // sandboxRejectContinuation (en)
    ("[The user rejected the sandbox write grant for ", "; the sandbox is unchanged. Write inside already-granted directories, or adjust the plan and continue the task.]"),
    // sandboxRejectContinuation (zh)
    ("[用户拒绝了对 ", " 的沙箱写入授权,沙箱保持原样。请改在已授权的目录内完成写入,或调整方案后继续任务。]"),
    // sandboxRejectOnceHint (en)
    ("[Sandbox grant rejected for ", "; no decision was saved and the same write will ask again. To grant, edit the allow list in ~/.config/zcode-acp/sandbox.json (bridge-written, not agent-writable).]"),
    // sandboxRejectOnceHint (zh)
    ("[已拒绝沙箱放行 ", ",未保存任何决定,同类写入会再次询问;如需放行,可编辑 ~/.config/zcode-acp/sandbox.json 的 allow 列表(由桥写入,Agent 不可改)。]"),
    // sandboxRestartHint (en)
    ("[Sandbox granted ", "; the backend restarts in a few seconds to apply it (approvals meanwhile join the same restart). If the task does not auto-continue after the restart, resend a message (e.g. \"continue the previous task\").]"),
    // sandboxRestartHint (zh)
    ("[沙箱已放行 ", ",数秒内将合并重启后端以应用新权限;若重启后任务未自动继续,请重新发送一条消息(例如\"继续刚才的任务\")。]"),
    // sandboxResumedStatus (en)
    ("[Sandbox backend restarted, session restored; continuing the task…]", "]"),
    // sandboxResumedStatus (zh)
    ("[沙箱后端已重启,会话已恢复,自动继续刚才的任务…]", "]"),
    // sandboxUnattendedTimeoutContinuation (en)
    ("[The sandbox grant request for ", " timed out unanswered; for the rest of this automated run it counts as denied (no further asks). Write inside already-granted directories, or adjust the plan and continue the task.]"),
    // sandboxUnattendedTimeoutContinuation (zh)
    ("[沙箱授权请求未获答复已超时:", " 在本次自动运行期间视同拒绝,不会再弹窗询问。请改在已授权的目录内完成写入,或调整方案后继续任务。]"),
    // sandboxUnattendedTimeoutHint (en)
    ("[Sandbox ask for ", " timed out while unattended (auto run / workflow): it counts as denied for the rest of this run; the task continues, writing only inside granted directories.]"),
    // sandboxUnattendedTimeoutHint (zh)
    ("[无人值守(auto/工作流)中沙箱授权请求超时:", " 在本次自动运行期间视同拒绝;任务将继续,相关写入仅限已授权目录。]"),
    // subagentEndedLine (en)
    ("[subagents finished] ", ""),
    // subagentEndedLine (zh)
    ("[子代理完成] ", ""),
    // subagentStatusLine (en)
    ("[subagents] ", ""),
    // subagentStatusLine (zh)
    ("[子代理] ", ""),
];

/// Whether a reply chunk (trimmed) is one of [`ZCODE_BRIDGE_NOTICES`]: the
/// bridge's own words, not the model's reply. The turn probe asks it for each
/// reply chunk it keeps under [`TurnFlag::TracksLastReplyChunk`].
pub fn is_bridge_notice(chunk: &str) -> bool {
    ZCODE_BRIDGE_NOTICES
        .iter()
        .any(|(start, end)| chunk.starts_with(start) && chunk.ends_with(end))
}

/// A ZCode turn that failed, told as `refusal`, the stop reason codeg reads as
/// a turn that ended badly.
///
/// From bridge 0.96.3 a backend turn failure the bridge does not retry (an
/// exceeded context window, a missing model, the provider's content-safety
/// refusal) no longer rejects the prompt with -32603 "ZCode turn failed: …":
/// the bridge streams a notice saying so and answers a bare `end_turn` (its
/// own "degraded after failure" mark is a non-enumerable property that never
/// reaches the wire), as it already did for a transient failure that ran out
/// of retries. Read as it comes, such a turn completed, with the notice as
/// its reply, so an automation run, a delegation or an assistant's job would
/// count it as done. Such a turn is recognised by both of what the bridge does
/// then: its last reply chunk is one of [`ZCODE_FAILED_TURN_NOTICES`] whole
/// (`earlier_reply`: the turn streamed reply text before it other than
/// [`ZCODE_BRIDGE_NOTICES`]), and the
/// response carries no `_meta.zcode.usage`, which every turn that ran to its
/// end reports. The notice stays in the conversation as it was shown.
pub fn turn_failed(
    reason: &str,
    meta: Option<&Map<String, Value>>,
    last_reply_chunk: Option<&str>,
    earlier_reply: bool,
) -> bool {
    if reason != "end_turn" {
        return false;
    }
    let reported_usage = meta
        .and_then(|meta| meta.get("zcode"))
        .and_then(|zcode| zcode.get("usage"))
        .is_some_and(|usage| !usage.is_null());
    let failure_notice = last_reply_chunk.is_some_and(|chunk| {
        ZCODE_FAILED_TURN_NOTICES.iter().any(|(start, end, alone)| {
            chunk.starts_with(start) && chunk.ends_with(end) && !(*alone && earlier_reply)
        })
    });
    failure_notice && !reported_usage
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::dialect::{dialect_for, Generic};
    use crate::models::agent::AgentType;
    use agent_client_protocol::schema::v1::SetSessionModeResponse;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    #[test]
    fn a_zcode_agent_speaks_this_dialect() {
        assert_eq!(dialect_for(AgentType::ZCode).name(), ZCode.name());
        assert_ne!(ZCode.name(), Generic.name());
    }

    #[test]
    fn audio_stays_off_and_the_rest_is_kept() {
        let advertised = PromptCapabilitiesInfo {
            image: true,
            audio: true,
            embedded_context: true,
        };
        assert_eq!(
            ZCode.prompt_capabilities(advertised),
            PromptCapabilitiesInfo {
                image: true,
                audio: false,
                embedded_context: true,
            }
        );
        let none = PromptCapabilitiesInfo {
            image: false,
            audio: false,
            embedded_context: false,
        };
        assert_eq!(ZCode.prompt_capabilities(none.clone()), none);
    }

    #[test]
    fn compaction_is_asked_for_and_notices_are_not() {
        let mut extras = ClientCapabilityExtras::default();
        ZCode.client_capabilities(&mut extras);
        assert!(extras.session_compaction);
        assert!(!extras.session_notices);
        assert!(!extras.elicitation_form);
        assert!(extras.meta.is_empty());
    }

    #[test]
    fn fork_is_off_and_rewind_is_left_to_the_agent() {
        let init = InitInfo {
            agent: AgentType::ZCode,
            agent_name: Some("zcode-acp-server"),
            agent_version: Some("0.118.3"),
            meta: None,
            capabilities_meta: None,
        };
        assert_eq!(
            ZCode.session_capability(SessionCapability::Fork, &init),
            Some(false)
        );
        assert_eq!(
            ZCode.session_capability(SessionCapability::Rewind, &init),
            None
        );
    }

    #[test]
    fn the_gate_flags_and_the_set_mode_channel_are_zcodes() {
        for flag in [
            SelectorFlag::AnnouncesGatedMode,
            SelectorFlag::NoModeReplayAfterGate,
            SelectorFlag::ModeAlsoViaSetMode,
        ] {
            assert!(ZCode.selector_flag(flag), "{flag:?}");
        }
        for flag in [
            SelectorFlag::ReadsSessionMeta,
            SelectorFlag::CapturesLoadModels,
            SelectorFlag::ModelListOffersValues,
        ] {
            assert!(!ZCode.selector_flag(flag), "{flag:?}");
        }
        for flag in [TurnFlag::TracksLastReplyChunk, TurnFlag::RecordsCompactionCard] {
            assert!(ZCode.turn_flag(flag), "{flag:?}");
        }
        for flag in [
            TurnFlag::JournalsTurnTimings,
            TurnFlag::ResendsWhenBusy,
            TurnFlag::StopLeavesTail,
            TurnFlag::HoldsCancel,
            TurnFlag::KeepsReplyTail,
            TurnFlag::ReadsTurnFailure,
        ] {
            assert!(!ZCode.turn_flag(flag), "{flag:?}");
        }
    }

    #[test]
    fn the_commands_codeg_drives_are_hidden() {
        for name in ["auto", "goal", "fork", "rewind", "queue", "steer"] {
            assert!(ZCode.hides_command(name), "{name}");
        }
        for name in ["init", "review", "compact", "Goal"] {
            assert!(!ZCode.hides_command(name), "{name}");
        }
    }

    fn frame<'a>(method: &'a str, params: &'a Value) -> RawFrame<'a> {
        RawFrame { method, params }
    }

    #[test]
    fn turn_state_frames_are_tracked_per_prompt_and_consumed() {
        let mut memory = DialectState::default();
        let start = serde_json::json!({"sessionId": "s1", "running": true});
        let end = serde_json::json!({
            "sessionId": "s1", "running": false, "turnMs": 4200,
            "usage": {"inputTokens": 180, "outputTokens": 350}
        });
        assert!(ZCode.observe_turn_frame(&frame("_zcode/turnState", &start), "s1", &mut memory));
        assert!(ZCode.observe_turn_frame(&frame("_zcode/turnState", &end), "s1", &mut memory));
        // The `$/` spelling is consumed too, and bills nothing.
        assert!(ZCode.observe_turn_frame(&frame("$/zcode/turnState", &start), "s1", &mut memory));
        let other = serde_json::json!({"update": {"sessionUpdate": "usage_update"}});
        assert!(!ZCode.observe_turn_frame(&frame("session/update", &other), "s1", &mut memory));
        // Read back for the recorded turn end.
        let metrics = ZCode.turn_metrics(&memory).expect("one window closed");
        assert_eq!(metrics.duration_ms, Some(4200));
        assert_eq!(metrics.usage.as_ref().unwrap()["inputTokens"], 180);
        // The next prompt starts from nothing.
        ZCode.turn_started(&mut memory);
        assert!(ZCode.turn_metrics(&memory).is_none());
    }

    #[test]
    fn a_failed_turn_the_bridge_ended_end_turn_is_a_refusal() {
        fn stop(last: Option<&str>, earlier: bool) -> StopContext<'_> {
            StopContext {
                meta: None,
                last_reply_chunk: last,
                earlier_reply: earlier,
                finished: true,
            }
        }
        let notice = "[Turn failed: context_window_exceeded 400. This reply was not completed — resolve the cause above, then resend.]";
        assert_eq!(ZCode.stop_reason("end_turn", &stop(Some(notice), false)), Some("refusal"));
        assert_eq!(ZCode.stop_reason("end_turn", &stop(Some(notice), true)), Some("refusal"));
        assert_eq!(ZCode.stop_reason("cancelled", &stop(Some(notice), false)), None);
        assert_eq!(ZCode.stop_reason("end_turn", &stop(Some("Done."), false)), None);
        assert_eq!(ZCode.stop_reason("end_turn", &stop(None, false)), None);
        // A turn that ran to its end reports usage.
        let usage = serde_json::json!({"zcode": {"usage": {"inputTokens": 1}}});
        let with_usage = StopContext {
            meta: usage.as_object(),
            ..stop(Some(notice), false)
        };
        assert_eq!(ZCode.stop_reason("end_turn", &with_usage), None);
        // The content-safety notice fails only a turn with no reply before it.
        let blocked = "[Request blocked by the provider's content-safety check: 1301. Resending the same content will be blocked again — if this keeps happening in this conversation, the conversation context itself trips the check: switch to a model from another provider, or continue in a new conversation.]";
        assert_eq!(ZCode.stop_reason("end_turn", &stop(Some(blocked), false)), Some("refusal"));
        assert_eq!(ZCode.stop_reason("end_turn", &stop(Some(blocked), true)), None);
    }

    #[test]
    fn the_bridges_own_notices_are_not_reply() {
        assert!(is_bridge_notice("[Network error, retrying (1/6)…]"));
        assert!(is_bridge_notice("[subagents] 1 running · 1 waiting"));
        assert!(!is_bridge_notice("Partial reply."));
        assert!(!is_bridge_notice("[]"));
    }

    #[test]
    fn a_prep_without_a_runtime_launches_the_registry_command() {
        let env = BTreeMap::new();
        let launch = Launch {
            agent: AgentType::ZCode,
            family: AgentType::ZCode,
            channel: LaunchChannel::Npx,
            knob_env: &env,
            runtime_env: &env,
            cwd: Path::new("/work/project"),
        };
        let mut prep = LaunchPrep::default();
        assert!(ZCode
            .launch_program(&launch, &mut prep, "zcode-acp-server", None, &[])
            .is_none());
        // Only the npx launch validates a runtime.
        let binary = Launch {
            channel: LaunchChannel::Binary,
            ..launch
        };
        let mut launch_env = Vec::new();
        assert!(ZCode.prepare_launch(&binary, &mut launch_env).is_none());
        assert!(launch_env.is_empty());
    }

    #[test]
    fn a_bridge_without_a_javascript_entry_is_a_clear_error() {
        let runtime = ZCodeRuntime {
            cli: "/opt/zcode/zcode.cjs".into(),
            node: "/opt/node/bin/node".into(),
        };
        let missing = "/nowhere/zcode-acp-server-missing";
        let error = bridge_program(&runtime, missing).expect_err("no entry");
        assert!(error.to_string().contains(missing), "{error}");
    }

    /// The agent side of the gate: records each request, and answers
    /// `session/set_config_option` with the `mode` selector at `confirms`
    /// (or with `malformed`, when set, for the request it names).
    struct FakeBridge {
        sent: Mutex<Vec<(String, Value)>>,
        confirms: &'static str,
        reject_mode: bool,
        malformed: Option<(&'static str, Value)>,
    }

    impl AgentRequests for FakeBridge {
        fn request<'a>(
            &'a self,
            method: &'a str,
            params: Value,
        ) -> BoxFuture<'a, Result<Value, agent_client_protocol::Error>> {
            self.sent.lock().unwrap().push((method.to_string(), params));
            Box::pin(async move {
                if let Some((malformed, answer)) = &self.malformed {
                    if *malformed == method {
                        return Ok(answer.clone());
                    }
                }
                match method {
                    "session/set_mode" if self.reject_mode => {
                        Err(agent_client_protocol::Error::invalid_params().data("mode rejected"))
                    }
                    "session/set_mode" => Ok(serde_json::json!({})),
                    _ => Ok(serde_json::json!({"configOptions": [{
                        "id": "mode", "name": "Mode", "category": "mode", "type": "select",
                        "currentValue": self.confirms,
                        "options": [
                            {"value": "build", "name": "Build"},
                            {"value": "plan", "name": "Plan"},
                            {"value": "yolo", "name": "Yolo"}
                        ]
                    }]})),
                }
            })
        }
    }

    fn bridge(confirms: &'static str, reject_mode: bool) -> FakeBridge {
        FakeBridge {
            sent: Mutex::new(Vec::new()),
            confirms,
            reject_mode,
            malformed: None,
        }
    }

    async fn gate(
        bridge: &FakeBridge,
        preferred_mode: Option<&str>,
        preferred_config: &BTreeMap<String, String>,
    ) -> Result<GatedSession, agent_client_protocol::Error> {
        let modes = ["build", "plan", "yolo"].map(String::from);
        let gate = SessionGate {
            session_id: "zcode-test",
            available_modes: &modes,
            preferred_mode,
            preferred_config,
        };
        ZCode
            .gate_new_session(bridge, gate)
            .expect("ZCode gates a new session")
            .await
    }

    #[tokio::test]
    async fn the_gate_sets_the_mode_both_ways_and_hands_back_the_confirmed_list() {
        let fake = bridge("plan", false);
        let prefs = BTreeMap::from([("model".to_string(), "glm".to_string())]);
        let gated = gate(&fake, Some("plan"), &prefs).await.expect("confirmed");
        assert_eq!(
            gated.preferred_config,
            BTreeMap::from([
                ("mode".to_string(), "plan".to_string()),
                ("model".to_string(), "glm".to_string()),
            ])
        );
        let options: Vec<SessionConfigOption> =
            serde_json::from_value(gated.config_options.expect("the gate's list")).unwrap();
        assert_eq!(selected_value(&options, "mode").as_deref(), Some("plan"));
        let sent = fake.sent.lock().unwrap().clone();
        assert_eq!(
            sent,
            [
                (
                    "session/set_mode".to_string(),
                    serde_json::json!({"sessionId": "zcode-test", "modeId": "plan"})
                ),
                (
                    "session/set_config_option".to_string(),
                    serde_json::json!({
                        "sessionId": "zcode-test",
                        "configId": "mode",
                        "value": "plan"
                    })
                ),
            ]
        );
    }

    #[tokio::test]
    async fn an_unknown_preference_falls_back_to_build() {
        let fake = bridge("build", false);
        let gated = gate(&fake, Some("turbo"), &BTreeMap::new()).await.expect("confirmed");
        assert_eq!(gated.preferred_config["mode"], "build");
    }

    #[tokio::test]
    async fn a_contradicting_or_rejected_confirmation_blocks_prompting() {
        let fake = bridge("yolo", false);
        let error = gate(&fake, None, &BTreeMap::new()).await.expect_err("contradicted");
        assert!(error.to_string().contains("did not confirm the initial mode"), "{error}");

        let fake = bridge("build", true);
        gate(&fake, None, &BTreeMap::new()).await.expect_err("rejected");
        // Nothing goes out after a rejected `session/set_mode`.
        assert_eq!(fake.sent.lock().unwrap().len(), 1);
    }

    /// A `session/set_mode` answer the typed response cannot read fails the
    /// gate with the typed decode's own error, and nothing goes out after it.
    #[tokio::test]
    async fn a_malformed_set_mode_answer_fails_as_the_typed_exchange_does() {
        let answer = serde_json::json!("not an object");
        let typed = <SetSessionModeResponse as JsonRpcResponse>::from_value(
            "session/set_mode",
            answer.clone(),
        )
        .expect_err("a string is no SetSessionModeResponse");
        let fake = FakeBridge {
            malformed: Some(("session/set_mode", answer)),
            ..bridge("build", false)
        };
        let error = gate(&fake, None, &BTreeMap::new()).await.expect_err("malformed");
        assert_eq!(error, typed);
        assert_eq!(fake.sent.lock().unwrap().len(), 1);
    }

    /// The typed `session/set_config_option` decode is tolerant (an unreadable
    /// list is empty); the gate then finds no confirmed mode, as on the base.
    #[tokio::test]
    async fn an_unreadable_option_list_is_read_as_the_typed_response_reads_it() {
        let answer = serde_json::json!({"configOptions": "not a list"});
        let typed = <SetSessionConfigOptionResponse as JsonRpcResponse>::from_value(
            "session/set_config_option",
            answer.clone(),
        )
        .expect("the typed response tolerates it");
        assert!(typed.config_options.is_empty());
        let fake = FakeBridge {
            malformed: Some(("session/set_config_option", answer)),
            ..bridge("build", false)
        };
        let error = gate(&fake, None, &BTreeMap::new()).await.expect_err("no mode");
        assert!(error.to_string().contains("did not confirm the initial mode;"), "{error}");
    }
}
