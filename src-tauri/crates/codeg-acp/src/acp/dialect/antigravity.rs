//! ACP dialect for Google Antigravity (`agy acp`): the panel's launch knobs and
//! credential policy ([`launch`]), the handshake's sign-in, the native tools'
//! live shape (`tools`), and the turn facts read off the CLI's own
//! trajectory store.
//!
//! What stays in `acp::connection` on purpose: the checks keyed on what the
//! running adapter calls itself at `initialize` (`agentInfo.name` /
//! `version`: the native task store, the interaction bridge for a custom agent
//! the family table cannot place, a declined question ending the turn, the
//! mid-turn prompt channel), which reach an agent family dispatch does not;
//! and the transient-failure retry (`AntigravityRetry`), which drives the
//! turn loop's own prompt future and runs under [`TurnFlag::ReadsTurnFailure`].

use std::collections::BTreeMap;
use std::time::Duration;

use super::selectors::{model_selector, MODEL_OPTION_ID};
use super::{
    AcpDialect, BoxFuture, ClientCapabilityExtras, CodegToolSpelling, DialectState, HandshakeAuth,
    HandshakeFlag, InitInfo, Launch, LaunchChannel, SelectorFlag, SharedState, Spawn, ToolEdit,
    ToolFrame, TurnFlag,
};
use crate::acp::question::ElicitationPeer;
use crate::acp::session_state::SessionState;
use crate::acp::types::{AcpEvent, SessionConfigOptionInfo};
use crate::models::agent::AgentType;

mod discard;
pub mod launch;
pub(crate) mod tools;

#[cfg(test)]
mod tests;

/// How long the handshake waits for an API-key `authenticate`. Google sign-in
/// may run the CLI's own browser flow, so it gets
/// [`ANTIGRAVITY_HANDSHAKE_GOOGLE_TIMEOUT`] instead.
pub(crate) const ANTIGRAVITY_HANDSHAKE_AUTH_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the user has for Google's page while a session starts.
pub(crate) const ANTIGRAVITY_HANDSHAKE_GOOGLE_TIMEOUT: Duration = Duration::from_secs(300);

pub struct Antigravity;

impl AcpDialect for Antigravity {
    /// A custom agent's knob view also names the tree the launch really opens
    /// as `GEMINI_HOME`: a recipe-pinned `--gemini-dir`, else what the env
    /// names, else `""` (a custom agent never takes codeg's own inherited
    /// `GEMINI_HOME`, see `launch::antigravity_custom_launch_args`). The
    /// launch flags and the handshake's cached-auth read then agree on one
    /// directory.
    fn launch_knobs(&self, recipe_args: &[&str], knobs: &mut BTreeMap<String, String>) -> bool {
        match crate::acp::connection::recipe_flag_value(recipe_args, "--gemini-dir") {
            Some(dir) => {
                knobs.insert("GEMINI_HOME".to_string(), dir);
            }
            None => {
                knobs.entry("GEMINI_HOME".to_string()).or_default();
            }
        }
        true
    }

    /// The panel's knobs are codeg-side launch flags of the `acp` subcommand,
    /// so every channel carries them: a MANAGED copy needs them exactly as much
    /// as a system install or a custom recipe does. A custom agent's tree comes
    /// from its own env only, so nothing is inherited from codeg's process.
    fn launch_args(&self, launch: &Launch<'_>, args: &mut Vec<String>) -> bool {
        if launch.agent.is_custom() {
            launch::antigravity_custom_launch_args(args, launch.knob_env);
        } else {
            launch::antigravity_launch_args(args, launch.runtime_env);
        }
        true
    }

    /// The panel's auth method decides which credential the CLI may see, and
    /// `GEMINI_HOME` is translated to `--gemini-dir` (the CLI rejects the
    /// variable outright). The `npx` and `uvx` channels run it for a custom
    /// agent only: no built-in ships through them, and they never ran one.
    fn launch_env(&self, launch: &Launch<'_>, env: &mut Vec<(String, String)>) -> bool {
        if matches!(launch.channel, LaunchChannel::Npx | LaunchChannel::Uvx)
            && !launch.agent.is_custom()
        {
            return false;
        }
        launch::apply_antigravity_env_policy(env, launch.knob_env);
        true
    }

    /// The `authenticate` the handshake sends (from the launch's knob view),
    /// and — for the built-in only — the CLI's conversation store for history
    /// readback, which a custom agent does not share (its history is codeg's
    /// own transcript).
    fn seed_session_state(&self, spawn: &Spawn<'_>, state: &mut SessionState) -> bool {
        state.antigravity_auth_method =
            launch::antigravity_handshake_auth_method_for_env(spawn.knob_env);
        if !spawn.agent.is_custom() {
            state.antigravity_sessions_dir = Some(
                crate::parsers::antigravity::resolve_antigravity_sessions_dir_for_env(
                    &crate::parsers::AgentEnv::from_overrides(spawn.runtime_env.clone()),
                ),
            );
        }
        true
    }

    /// The built-in reopening a session the standalone `agy_acp_server` wrote
    /// migrates it into the CLI's tree first.
    fn before_spawn<'a>(&'a self, spawn: &'a Spawn<'a>) -> Option<BoxFuture<'a, ()>> {
        if spawn.agent.is_custom() {
            return None;
        }
        Some(Box::pin(migrate_legacy_session(
            spawn.session_id,
            spawn.runtime_env,
        )))
    }

    /// `agy acp` saves a session as soon as it is opened, and its own app lists
    /// it as an untitled conversation (#1636). `session/close` leaves it there,
    /// and there is no `session/delete` (1.6.7).
    fn discard_session<'a>(
        &'a self,
        spawn: &'a Spawn<'a>,
        session_id: &'a str,
    ) -> Option<BoxFuture<'a, ()>> {
        if spawn.agent.is_custom() {
            return None;
        }
        Some(Box::pin(discard::discard_session(session_id, spawn.runtime_env)))
    }

    /// `agy acp` gates its native `ask_question` elicitation on
    /// `elicitation.form`; without it, it falls back to printing plain-text
    /// `[1] ...` lines and ending the turn.
    fn client_capabilities(&self, extras: &mut ClientCapabilityExtras) {
        extras.elicitation_form = true;
    }

    /// `agy acp` does not switch to a non-OAuth method on the API key / GCP
    /// variables alone: it needs one `authenticate` before `session/new`, as
    /// does a cached method other than the Google sign-in the panel chose
    /// (`launch::antigravity_handshake_auth_method_for_env`, seeded above).
    ///
    /// A Google sign-in that fails must not fall through to `session/new`: the
    /// CLI would then run on whatever method it had cached (another account, or
    /// an API key the launch has scrubbed), and its own refusal ("No browser is
    /// available here…", a declined consent, a Gemini Enterprise sign-in with
    /// no plan picked) is the useful message. An API-key `authenticate` falls
    /// through: `session/new` then reports the missing credential.
    fn handshake_auth(&self, state: &SessionState, advertised: &[&str]) -> Option<HandshakeAuth> {
        let method = state.antigravity_auth_method?;
        if !advertised.contains(&method) {
            return None;
        }
        let google = method == "oauth-personal";
        Some(HandshakeAuth {
            method_id: method.to_string(),
            timeout: if google {
                ANTIGRAVITY_HANDSHAKE_GOOGLE_TIMEOUT
            } else {
                ANTIGRAVITY_HANDSHAKE_AUTH_TIMEOUT
            },
            required: google,
        })
    }

    fn handshake_flag(
        &self,
        flag: HandshakeFlag,
        agent: AgentType,
        _init: Option<&InitInfo<'_>>,
    ) -> bool {
        match flag {
            // A custom agent that launches the AGY CLI is running the very
            // adapter whose `interaction_<hex>` questions the bridge answers,
            // whether or not the registry id says so.
            HandshakeFlag::BridgesInteractionQuestions => true,
            // agy 1.5.26 loads a client's MCP servers lazily unless the entry
            // opts out (`keep_antigravity_codeg_mcp_eager`).
            HandshakeFlag::EagerCodegMcp => true,
            // `agy acp` reads `<GEMINI_HOME>/config/mcp_config.json`, the file
            // codeg's MCP page manages for the BUILT-IN. A custom agent's tree
            // is its own, so its servers keep riding the wire.
            HandshakeFlag::ReadsOwnMcpConfig => !agent.is_custom(),
            _ => false,
        }
    }

    /// agy opens a session without any model when its request for the list
    /// fails (`fetchAvailableModels`, a Google sign-in), and refuses the saved
    /// one with "Unknown model ID". Being set a model makes it ask again, so
    /// the saved one is set until agy has it (1.6.5). A turn doesn't, and
    /// fails with "plan model not specified" also once the list is back: a
    /// model has to have been set.
    fn models_to_ask_for(
        &self,
        _state: &SessionState,
        saved: &BTreeMap<String, String>,
        options: &[SessionConfigOptionInfo],
    ) -> Vec<String> {
        if model_selector(options).is_some() {
            return Vec::new();
        }
        saved.get(MODEL_OPTION_ID).cloned().into_iter().collect()
    }

    /// See `models_to_ask_for`. A custom agent may run a server that offers no
    /// choice of model at all.
    fn needs_a_model(&self, agent: AgentType) -> bool {
        !agent.is_custom()
    }

    fn selector_flag(&self, flag: SelectorFlag) -> bool {
        // 1.4.0's flat `models` list still takes the thinking-level variants
        // its `model` selector stopped listing (`session_model_list_offers`).
        matches!(flag, SelectorFlag::ModelListOffersValues)
    }

    fn tool_frame<'a>(
        &'a self,
        frame: ToolFrame<'a>,
        state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, ToolEdit>> {
        Some(Box::pin(async move {
            let memory = memory.get_or_default::<tools::AntigravityMemory>();
            tools::antigravity_tool_frame(frame, state, memory).await
        }))
    }

    /// OpenCode-style `codeg-mcp_<tool>` from the ACP server, and agy's
    /// (1.5.20) `mcp_codeg-mcp_<tool>`, titled `Run <name>`.
    fn codeg_tool_spelling(&self) -> Option<CodegToolSpelling> {
        Some(CodegToolSpelling {
            joined_prefixes: &["codeg-mcp_", "mcp_codeg-mcp_"],
            title_prefix: Some("run "),
        })
    }

    /// Its `ask_question` forms have their own shape, and the answered card
    /// codeg synthesizes for one keeps agy's trailing frames off it
    /// (`SessionState::antigravity_answered_elicitations`).
    fn elicitation_peer(&self) -> Option<ElicitationPeer> {
        Some(ElicitationPeer::Antigravity)
    }

    fn quiet_turn_card<'a>(
        &'a self,
        state: &'a SharedState,
        session_id: &'a str,
        turn_started_at_ms: u64,
    ) -> Option<BoxFuture<'a, Option<AcpEvent>>> {
        Some(Box::pin(antigravity_turn_compaction(
            state,
            session_id,
            turn_started_at_ms,
        )))
    }

    fn turn_flag(&self, flag: TurnFlag) -> bool {
        // agy tells a failed turn as a reply chunk and an `end_turn`; its
        // trajectory holds the typed account, matched against the last chunks.
        matches!(flag, TurnFlag::KeepsReplyTail | TurnFlag::ReadsTurnFailure)
    }
}

/// 旧版独立 `agy_acp_server` 将会话写在 `<GEMINI_HOME>/antigravity-acp/conversations/`，
/// 原生 `agy acp` 仅读写 `<GEMINI_HOME>/antigravity-cli/conversations/`。
/// 打开已有会话前按需迁移目标轨迹库，避免 `session/resume` 与 `session/load` 返回 -32002。
async fn migrate_legacy_session(session_id: Option<&str>, runtime_env: &BTreeMap<String, String>) {
    let (Some(sid), Some(gemini_home)) = (
        session_id,
        launch::resolve_antigravity_launch_gemini_home(runtime_env),
    ) else {
        return;
    };
    let sid_owned = sid.to_string();
    match tokio::task::spawn_blocking(move || {
        crate::parsers::antigravity::migrate_legacy_session_to_cli(&gemini_home, &sid_owned)
    })
    .await
    {
        Ok(Ok(true)) => {
            tracing::info!(target: "codeg_lib::acp::connection",
                "[ACP][Antigravity] 已将旧版会话 {sid} 从 antigravity-acp 迁移至 antigravity-cli"
            );
        }
        Ok(Ok(false)) => {}
        Ok(Err(err)) => {
            tracing::warn!(target: "codeg_lib::acp::connection",
                "[ACP][Antigravity] 迁移旧版会话 {sid} 失败: {err}"
            );
        }
        Err(err) => {
            tracing::warn!(target: "codeg_lib::acp::connection",
                "[ACP][Antigravity] 迁移旧版会话 {sid} 任务异常: {err}"
            );
        }
    }
}

/// The compaction card for an Antigravity turn that compacted the context.
///
/// agy 1.5.20 answers `/compact` with one `usage_update` and `end_turn` —
/// nothing a user can see — so codeg took the turn for one that "sent only
/// status updates" and reported it failed, though the conversation WAS
/// summarized. The `CHECKPOINT` step the compaction stores
/// (`parsers::antigravity::newest_round_compaction`, on disk before the
/// response is sent) is shown as the shared compaction card, as a reopened
/// session shows it.
pub(crate) async fn antigravity_turn_compaction(
    state: &SharedState,
    session_id: &str,
    turn_started_at_ms: u64,
) -> Option<AcpEvent> {
    let dir = state.read().await.antigravity_sessions_dir.clone()?;
    let since = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(
        i64::try_from(turn_started_at_ms).ok()?,
    )?;
    let session = session_id.to_string();
    let position = tokio::task::spawn_blocking(move || {
        crate::parsers::antigravity::newest_round_compaction(&dir, &session, since)
    })
    .await
    .ok()??;
    Some(antigravity_compaction_card(session_id, position))
}

/// The compaction card [`antigravity_turn_compaction`] emits for the
/// `CHECKPOINT` step at `position`: the bare versioned marker, since agy
/// records no token counts on the step.
pub(crate) fn antigravity_compaction_card(session_id: &str, position: usize) -> AcpEvent {
    AcpEvent::ToolCall {
        tool_call_id: format!("antigravity:{session_id}:{position}:compaction"),
        title: "Context compaction".to_string(),
        kind: "other".to_string(),
        status: "completed".to_string(),
        content: None,
        raw_input: None,
        raw_output: None,
        locations: None,
        meta: Some(serde_json::json!({ "contextCompaction": { "version": 1 } })),
        images: None,
    }
}
