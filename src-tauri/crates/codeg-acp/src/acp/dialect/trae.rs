//! ACP dialect for TRAE CLI (`traecli acp serve`; see [`crate::acp::trae`]).
//!
//! What it changes from plain ACP:
//!
//! * **Sign-in.** A PAT in the launch environment is not read on its own: the
//!   handshake runs TRAE's PAT `authenticate` before the first session request
//!   ([`pat_sign_in`]).
//! * **MCP.** `traecli acp serve` loads the servers in its own `traecli.toml`
//!   and starts the ones `session/new` carries too, so codeg forwards none of
//!   the file's.
//! * **Max Mode.** The long-context variant of a model is no config option of
//!   TRAE's; codeg builds the switch itself ([`trae_max_mode_option`]) and
//!   attaches it to every option list on its way out. `session/load` goes out
//!   untyped so the reply's `models.currentModelId` (the variant in force) can
//!   be read. Its setter and the establishment that replays it ([`selectors`])
//!   run the connection's standard-option pipeline around their own requests.

use std::time::Duration;

use agent_client_protocol::schema::v1::{
    SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory,
    SessionConfigSelectOptions,
};

use super::selectors::MODEL_OPTION_ID;
use super::{
    AcpDialect, BoxFuture, CallLimit, DialectHost, HandshakeAuth, HandshakeFlag, InitInfo, SelectorFlag,
    SelectorSource, SetterOutcome, Spawn,
};
use crate::acp::session_state::SessionState;
use crate::acp::types::{
    SessionConfigKindInfo, SessionConfigOptionInfo, SessionConfigSelectInfo,
    SessionConfigSelectOptionInfo,
};
use crate::drivers::CODEG_MCP_CALL_LIMIT;
use crate::models::agent::AgentType;

pub(crate) mod selectors;

pub struct Trae;

/// How long the handshake waits for TRAE CLI to exchange a PAT. The exchange is
/// one request to TRAE's service; a stalled one must not hold the session
/// hostage, since a login the CLI already stored still serves it.
pub const TRAE_PAT_SIGN_IN_TIMEOUT: Duration = Duration::from_secs(30);

impl AcpDialect for Trae {
    fn seed_session_state(&self, spawn: &Spawn<'_>, state: &mut SessionState) -> bool {
        state.trae_pat_sign_in = crate::acp::trae::pat_sign_in_requested(spawn.knob_env);
        true
    }

    fn handshake_auth(&self, state: &SessionState, advertised: &[&str]) -> Option<HandshakeAuth> {
        pat_sign_in(state.trae_pat_sign_in, advertised)
    }

    fn handshake_flag(
        &self,
        flag: HandshakeFlag,
        _agent: AgentType,
        _init: Option<&InitInfo<'_>>,
    ) -> bool {
        // `traecli acp serve` loads `[mcp_servers]` from
        // `<TRAE_HOME>/traecli.toml` and ALSO starts what `session/new` carries
        // — verified against 0.209.1, where a server from each source reached
        // the model side by side — so forwarding the file's servers would mount
        // every one of them twice. codeg's MCP settings UI manages that file.
        // A custom agent of the family has no file codeg manages for it, so it
        // was sent none either way.
        flag == HandshakeFlag::ReadsOwnMcpConfig
    }

    fn codeg_mcp_call_limit(&self) -> Option<CallLimit> {
        Some(CallLimit::Server(serde_json::Map::from_iter([(
            "tool_timeout_sec".to_owned(),
            CODEG_MCP_CALL_LIMIT.as_secs().into(),
        )])))
    }

    fn selector_flag(&self, flag: SelectorFlag) -> bool {
        // The variant its model runs in is only in the reply's top-level
        // `models`, which the typed `session/load` response drops.
        flag == SelectorFlag::CapturesLoadModels
    }

    /// The standard establishment, then the variant the user asked for (see
    /// [`selectors::establish_trae_selectors`]).
    fn establish_selectors<'a>(
        &'a self,
        host: &'a dyn DialectHost,
        source: SelectorSource<'a>,
    ) -> Option<BoxFuture<'a, ()>> {
        Some(Box::pin(selectors::establish_trae_selectors(host, source)))
    }

    /// The Max Mode switch on `session/set_model`; any other option the
    /// standard way, with the max variant sent again after it (see
    /// [`selectors::set_trae_config_option`]).
    fn set_config_option<'a>(
        &'a self,
        host: &'a dyn DialectHost,
        session_id: &'a str,
        config_id: &'a str,
        value_id: &'a str,
    ) -> Option<BoxFuture<'a, Result<SetterOutcome, agent_client_protocol::Error>>> {
        Some(Box::pin(selectors::set_trae_config_option(
            host, session_id, config_id, value_id,
        )))
    }

    fn shape_config_options(
        &self,
        state: &mut SessionState,
        visible: &[SessionConfigOption],
        mut options: Vec<SessionConfigOptionInfo>,
        _update: bool,
    ) -> Option<Vec<SessionConfigOptionInfo>> {
        attach_trae_max_mode(state, visible, &mut options);
        Some(options)
    }
}

/// The `authenticate` a TRAE CLI connection runs before `session/new`, or
/// `None` when there is nothing to do.
///
/// TRAE CLI keeps its login in its own store (`traecli login`), which the ACP
/// server reuses; a `TRAECLI_PERSONAL_ACCESS_TOKEN` in its environment is NOT
/// read on its own — `session/new` still answers `Authentication required` —
/// until the PAT method runs through ACP `authenticate` (verified against
/// 0.209.1, where it attempts the token exchange). So codeg sends it when the
/// launch carries a PAT and the server advertises the method; a server that
/// stops advertising it gets nothing it would reject.
///
/// A failed or stalled exchange is logged and the handshake carries on
/// (`required: false`): an existing `traecli login` may still serve the
/// session, and when it does not, `session/new` answers `authRequired`, which
/// already reaches the user as "sign in from the agent's settings".
pub fn pat_sign_in(pat_configured: bool, advertised: &[&str]) -> Option<HandshakeAuth> {
    let method = crate::acp::trae::TRAE_PAT_AUTH_METHOD;
    (pat_configured && advertised.contains(&method)).then(|| HandshakeAuth {
        method_id: method.to_string(),
        timeout: TRAE_PAT_SIGN_IN_TIMEOUT,
        required: false,
    })
}

/// TRAE CLI's Max Mode switch (#1503): the long-context backend variant of a
/// model (`max`: 1M tokens where the standard variant has 200K), which
/// `traecli` itself takes as `model_backend_variant = "max"` in
/// `traecli.toml` or as `/model … --context-window=max`.
///
/// Its ACP server keeps the variant out of `configOptions`: the `model`
/// selector lists bare models and marks the ones that have the variant with
/// `_meta.trae.supportsMaxMode` (beside `contextWindow` / `maxContextWindow`),
/// and the variant is reachable only through the legacy session-model API —
/// the session reply's `models.availableModels` lists `<model>/<effort>` and
/// `<model>/max/<effort>`, its `currentModelId` names the one in force (the
/// `max` one when `traecli.toml` asks for it), and `session/set_model` takes
/// either (verified against 0.223.0). So codeg builds the switch itself, after
/// the reasoning-effort selector, sends it as `session/set_model`, and keeps
/// the session's variant in [`SessionState::trae_max_mode`].
pub const TRAE_MAX_MODE_OPTION_ID: &str = "max_mode";
pub const TRAE_MAX_MODE_ON: &str = "on";
pub const TRAE_MAX_MODE_OFF: &str = "off";
/// The variant segment of a TRAE session-model id.
pub const TRAE_MAX_VARIANT: &str = "max";

/// TRAE CLI's own context-window (variant) selector, from 0.225.0: values
/// `standard` and [`TRAE_MAX_VARIANT`].
pub const TRAE_CONTEXT_WINDOW_OPTION_ID: &str = "context_window";
pub const TRAE_STANDARD_CONTEXT_WINDOW: &str = "standard";

/// The parts of a TRAE session-model id the composer's selectors hold: the
/// bare model, and the reasoning effort when the model takes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraeModelSelection {
    pub model: String,
    pub effort: Option<String>,
}

impl TraeModelSelection {
    /// Read off the selectors: the model selector's value and the
    /// thought-level selector's, if there is one.
    pub fn from_options(options: &[SessionConfigOptionInfo]) -> Option<Self> {
        let current = |option: &SessionConfigOptionInfo| match &option.kind {
            SessionConfigKindInfo::Select(select) => {
                Some(select.current_value.clone()).filter(|value| !value.is_empty())
            }
            SessionConfigKindInfo::Boolean(_) => None,
        };
        let model = options
            .iter()
            .find(|o| o.id == MODEL_OPTION_ID || o.category.as_deref() == Some("model"))
            .and_then(current)?;
        let effort = options
            .iter()
            .find(|o| o.category.as_deref() == Some("thought_level"))
            .and_then(current);
        Some(Self { model, effort })
    }

    /// The `session/set_model` id of this selection in the standard or the
    /// max variant: `<model>[/max][/<effort>]`.
    pub fn session_model_id(&self, max: bool) -> String {
        let mut id = self.model.clone();
        if max {
            id.push('/');
            id.push_str(TRAE_MAX_VARIANT);
        }
        if let Some(effort) = &self.effort {
            id.push('/');
            id.push_str(effort);
        }
        id
    }

    /// The `session/set_model` id that runs this selection's model in its max
    /// variant, and the effort it runs at there (#1541). TRAE lists a max id
    /// only for the efforts the variant takes — its catalog keeps those apart
    /// from the standard variant's (`max_supported_reasoning_levels`), so a
    /// model can offer `xhigh` but have no `<model>/max/xhigh` — and answers an
    /// id it does not list with `{}` while changing nothing. So an effort the
    /// variant lacks moves to the nearest one it has (the lower on a tie), as
    /// TRAE's own variant switch does. `None` when `listed` holds no max id for
    /// the model; with nothing listed at all, the id is built as is.
    pub fn max_session_model(&self, listed: &[String]) -> Option<(String, Option<String>)> {
        let exact = self.session_model_id(true);
        if listed.is_empty() || listed.contains(&exact) {
            return Some((exact, self.effort.clone()));
        }
        let prefix = format!("{}/{TRAE_MAX_VARIANT}/", self.model);
        let efforts: Vec<&str> = listed
            .iter()
            .filter_map(|id| id.strip_prefix(prefix.as_str()))
            .filter(|effort| !effort.is_empty() && !effort.contains('/'))
            .collect();
        let wanted = self.effort.as_deref().and_then(trae_effort_rank);
        // `min_by_key` keeps the first of equals, and TRAE lists efforts
        // lowest first.
        let effort = efforts.iter().copied().min_by_key(|effort| {
            match (wanted, trae_effort_rank(effort)) {
                (Some(wanted), Some(rank)) => rank.abs_diff(wanted),
                _ => usize::MAX,
            }
        })?;
        Some((format!("{prefix}{effort}"), Some(effort.to_string())))
    }

    /// Whether `current_model_id` (the reply's `models.currentModelId`) runs
    /// this selection's model in its max variant.
    pub fn runs_max(&self, current_model_id: &str) -> bool {
        let Some(rest) = current_model_id
            .strip_prefix(self.model.as_str())
            .and_then(|rest| rest.strip_prefix('/'))
        else {
            return false;
        };
        match rest.split_once('/') {
            Some((variant, _effort)) => variant == TRAE_MAX_VARIANT,
            // A lone `max` is the variant only for a model without an effort;
            // with one it is the standard variant at effort `max`.
            None => self.effort.is_none() && rest == TRAE_MAX_VARIANT,
        }
    }
}

/// Whether an advertised option IS the model selector: the `model` category
/// or the conventional `model` id (the connection's `is_model_config_option`).
fn is_model_option(option: &SessionConfigOption) -> bool {
    matches!(option.category, Some(SessionConfigOptionCategory::Model))
        || option.id.to_string() == MODEL_OPTION_ID
}

/// TRAE's reasoning efforts, lowest first, as its catalog orders them.
const TRAE_EFFORT_ORDER: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];

fn trae_effort_rank(effort: &str) -> Option<usize> {
    TRAE_EFFORT_ORDER
        .iter()
        .position(|known| known.eq_ignore_ascii_case(effort))
}

/// The max variant's context window when the model the session's `model`
/// selector holds offers one (`_meta.trae.supportsMaxMode`); `None` when it
/// does not, or the agent is not TRAE CLI. The inner `None` is a window the
/// agent did not state.
pub fn trae_max_mode_support(options: &[SessionConfigOption]) -> Option<Option<u64>> {
    // TRAE CLI 0.225.0 offers the variant itself, as a `context_window`
    // select (`standard` 200K / `max` 1M): that one is the composer's, and a
    // second switch beside it could only disagree with it.
    if options
        .iter()
        .any(|option| option.id.to_string() == TRAE_CONTEXT_WINDOW_OPTION_ID)
    {
        return None;
    }
    let select = options.iter().find_map(|option| match &option.kind {
        SessionConfigKind::Select(select) if is_model_option(option) => Some(select),
        _ => None,
    })?;
    let current = select.current_value.to_string();
    let row = match &select.options {
        SessionConfigSelectOptions::Ungrouped(rows) => {
            rows.iter().find(|row| row.value.to_string() == current)
        }
        SessionConfigSelectOptions::Grouped(groups) => groups
            .iter()
            .flat_map(|group| group.options.iter())
            .find(|row| row.value.to_string() == current),
        _ => None,
    }?;
    let trae = row.meta.as_ref()?.get("trae")?;
    if trae.get("supportsMaxMode").and_then(serde_json::Value::as_bool) != Some(true) {
        return None;
    }
    Some(trae.get("maxContextWindow").and_then(serde_json::Value::as_u64))
}

/// A token count the way TRAE's model picker writes it: `1M`, `256K`.
pub fn short_token_count(tokens: u64) -> String {
    if tokens >= 1_000_000 && tokens.is_multiple_of(1_000_000) {
        format!("{}M", tokens / 1_000_000)
    } else if tokens >= 1_000 {
        format!("{}K", tokens / 1_000)
    } else {
        tokens.to_string()
    }
}

/// The Max Mode switch: an `on`/`off` select, which the composer shows as a
/// switch (as it does Claude's and Codex's fast mode).
pub fn trae_max_mode_option(on: bool, max_context_window: Option<u64>) -> SessionConfigOptionInfo {
    let choice = |value: &str, name: &str| SessionConfigSelectOptionInfo {
        value: value.to_string(),
        name: name.to_string(),
        description: None,
        reasoning_efforts: None,
    };
    let description = match max_context_window {
        Some(tokens) => format!(
            "Long-context variant of the model, up to {} tokens",
            short_token_count(tokens)
        ),
        None => "Long-context variant of the model".to_string(),
    };
    SessionConfigOptionInfo {
        id: TRAE_MAX_MODE_OPTION_ID.to_string(),
        name: "Max mode".to_string(),
        description: Some(description),
        category: None,
        kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
            current_value: if on { TRAE_MAX_MODE_ON } else { TRAE_MAX_MODE_OFF }.to_string(),
            options: vec![
                choice(TRAE_MAX_MODE_ON, "On"),
                choice(TRAE_MAX_MODE_OFF, "Off"),
            ],
            groups: Vec::new(),
        }),
        recommended_value: None,
    }
}

/// Append the Max Mode switch to a TRAE option list on its way out, or — when
/// the model now in the list has no max variant — record that the session
/// runs the standard one, as TRAE CLI itself falls back to it.
pub fn attach_trae_max_mode(
    state: &mut SessionState,
    raw: &[SessionConfigOption],
    options: &mut Vec<SessionConfigOptionInfo>,
) {
    match trae_max_mode_support(raw) {
        Some(max_context_window) => {
            options.push(trae_max_mode_option(state.trae_max_mode, max_context_window));
        }
        None => state.trae_max_mode = false,
    }
}

/// The session-model ids TRAE lists for the models the tests offer: one per
/// effort each variant takes (its catalog's
/// `standard_`/`max_supported_reasoning_levels`, verified against
/// 0.223.0 and 0.225.0). MiniMax-M4's max variant takes `high` alone.
#[cfg(test)]
pub(crate) const TRAE_LISTED_MODELS: &[&str] = &[
    "DeepSeek-V4.1-Flash-1214/high",
    "DeepSeek-V4.1-Flash-1214/xhigh",
    "DeepSeek-V4.1-Flash-1214/max/high",
    "DeepSeek-V4.1-Flash-1214/max/xhigh",
    "Doubao-Seed-3/high",
    "Doubao-Seed-3/xhigh",
    "MiniMax-M4/high",
    "MiniMax-M4/xhigh",
    "MiniMax-M4/max/high",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::dialect::dialect_for;
    use agent_client_protocol::schema::v1::InitializeResponse;
    use std::collections::BTreeMap;
    use std::path::Path;

    /// TRAE CLI 0.223.0's `configOptions` (trimmed) on `model` / `effort`:
    /// bare models, the ones with a max variant marked in `_meta.trae`.
    fn trae_options(model: &str, effort: &str) -> Vec<SessionConfigOption> {
        let row = |value: &str, max: bool| {
            serde_json::json!({
                "value": value,
                "name": value,
                "_meta": {"trae": {
                    "contextWindow": 200000,
                    "maxContextWindow": if max { 1_000_000 } else { 200_000 },
                    "supportsMaxMode": max
                }}
            })
        };
        serde_json::from_value(serde_json::json!([
            {"id": "mode", "name": "Mode", "category": "mode", "type": "select",
             "currentValue": "default",
             "options": [{"value": "default", "name": "Workspace Edit"}]},
            {"id": "model", "name": "Model", "category": "model", "type": "select",
             "currentValue": model,
             "options": [row("DeepSeek-V4.1-Flash-1214", true), row("Doubao-Seed-3", false)]},
            {"id": "reasoning_effort", "name": "Reasoning effort",
             "category": "thought_level", "type": "select", "currentValue": effort,
             "options": [{"value": "high", "name": "High"},
                         {"value": "xhigh", "name": "Xhigh"}]}
        ]))
        .expect("TRAE config options")
    }

    fn session_state(agent: AgentType) -> SessionState {
        SessionState::new("conn-trae".to_string(), agent, None, "trae".to_string(), None)
    }

    /// The `initialize` result `traecli acp serve` 0.209.1 sends, trimmed to
    /// what the PAT gate reads.
    fn trae_initialize() -> InitializeResponse {
        serde_json::from_value(serde_json::json!({
            "protocolVersion": 1,
            "agentCapabilities": {"loadSession": true},
            "authMethods": [
                {
                    "id": "trae-tob-browser",
                    "name": "Sign in with Enterprise SSO",
                    "description": "Open your TRAE enterprise browser login"
                },
                {
                    "id": "trae-tob-pat",
                    "name": "Sign in with Personal Access Token",
                    "description": "Requires `TRAECLI_PERSONAL_ACCESS_TOKEN` to be set before starting TRAE CLI."
                }
            ],
            "agentInfo": {"name": "traecli-acp", "title": "TRAE CLI", "version": "0.209.1"}
        }))
        .expect("traecli 0.209.1 initialize parses")
    }

    /// The method ids an `initialize` advertises, as the handshake hands them
    /// to `handshake_auth`.
    fn advertised(init: &InitializeResponse) -> Vec<&str> {
        init.auth_methods.iter().map(|method| &*method.id().0).collect()
    }

    #[test]
    fn a_configured_pat_signs_trae_in_with_the_advertised_method() {
        let init = trae_initialize();
        let mut state = session_state(AgentType::Trae);
        state.trae_pat_sign_in = true;
        assert_eq!(
            Trae.handshake_auth(&state, &advertised(&init)),
            Some(HandshakeAuth {
                method_id: "trae-tob-pat".to_string(),
                timeout: TRAE_PAT_SIGN_IN_TIMEOUT,
                required: false,
            })
        );
    }

    #[test]
    fn no_pat_means_no_sign_in_and_the_stored_login_is_left_alone() {
        let init = trae_initialize();
        let state = session_state(AgentType::Trae);
        assert!(!state.trae_pat_sign_in);
        assert_eq!(Trae.handshake_auth(&state, &advertised(&init)), None);
    }

    #[test]
    fn a_server_without_the_method_and_other_agents_get_no_authenticate() {
        let init = trae_initialize();
        let mut state = session_state(AgentType::Trae);
        state.trae_pat_sign_in = true;
        let browser_only: Vec<&str> = advertised(&init)
            .into_iter()
            .filter(|id| *id != "trae-tob-pat")
            .collect();
        assert_eq!(Trae.handshake_auth(&state, &browser_only), None);
        // Another agent advertising a same-named method is not TRAE: its
        // dialect asks for no sign-in.
        for agent_type in [
            AgentType::Kiro,
            AgentType::Codex,
            AgentType::custom("trae").unwrap(),
        ] {
            assert_eq!(
                dialect_for(agent_type).handshake_auth(&state, &advertised(&init)),
                None,
                "{agent_type}"
            );
        }
    }

    #[test]
    fn the_launch_seeds_the_pat_sign_in_from_its_knobs() {
        let cwd = Path::new("/work/project");
        let with_pat = BTreeMap::from([(
            crate::acp::trae::TRAE_PAT_ENV.to_string(),
            "pat-123".to_string(),
        )]);
        // Blanked in the settings: codeg's own environment is not inherited.
        let blanked = BTreeMap::from([(crate::acp::trae::TRAE_PAT_ENV.to_string(), String::new())]);
        for (knobs, expected) in [(&with_pat, true), (&blanked, false)] {
            let spawn = Spawn {
                agent: AgentType::Trae,
                family: AgentType::Trae,
                knob_env: knobs,
                runtime_env: knobs,
                cwd,
                session_id: None,
            };
            let mut state = session_state(AgentType::Trae);
            state.trae_pat_sign_in = !expected;
            assert!(Trae.seed_session_state(&spawn, &mut state));
            assert_eq!(state.trae_pat_sign_in, expected, "{knobs:?}");
        }
    }

    #[test]
    fn trae_reads_its_own_mcp_file_and_captures_load_models() {
        assert!(Trae.handshake_flag(HandshakeFlag::ReadsOwnMcpConfig, AgentType::Trae, None));
        assert!(!Trae.handshake_flag(HandshakeFlag::NoWireMcp, AgentType::Trae, None));
        assert!(Trae.selector_flag(SelectorFlag::CapturesLoadModels));
    }

    #[test]
    fn a_session_model_id_names_the_variant_between_model_and_effort() {
        let selection = TraeModelSelection {
            model: "DeepSeek-V4.1-Flash-1214".to_string(),
            effort: Some("xhigh".to_string()),
        };
        assert_eq!(selection.session_model_id(true), "DeepSeek-V4.1-Flash-1214/max/xhigh");
        assert_eq!(selection.session_model_id(false), "DeepSeek-V4.1-Flash-1214/xhigh");
        assert!(selection.runs_max("DeepSeek-V4.1-Flash-1214/max/xhigh"));
        assert!(!selection.runs_max("DeepSeek-V4.1-Flash-1214/xhigh"));
        assert!(!selection.runs_max("Doubao-Seed-3/max/xhigh"));
        // With an effort, a lone `max` is the standard variant at effort `max`.
        assert!(!selection.runs_max("DeepSeek-V4.1-Flash-1214/max"));
        let no_effort = TraeModelSelection {
            model: "m".to_string(),
            effort: None,
        };
        assert_eq!(no_effort.session_model_id(true), "m/max");
        assert!(no_effort.runs_max("m/max"));
        assert!(!no_effort.runs_max("m"));
    }

    // #1541: TRAE answers an id it does not list with `{}` and changes
    // nothing, so the max id is one it lists — the nearest effort the variant
    // takes when it lacks the one picked.
    #[test]
    fn the_max_id_is_one_trae_lists() {
        let listed: Vec<String> = TRAE_LISTED_MODELS.iter().map(|id| id.to_string()).collect();
        let pick = |model: &str, effort: Option<&str>| TraeModelSelection {
            model: model.to_string(),
            effort: effort.map(str::to_string),
        };
        assert_eq!(
            pick("DeepSeek-V4.1-Flash-1214", Some("xhigh")).max_session_model(&listed),
            Some((
                "DeepSeek-V4.1-Flash-1214/max/xhigh".to_string(),
                Some("xhigh".to_string())
            ))
        );
        assert_eq!(
            pick("MiniMax-M4", Some("xhigh")).max_session_model(&listed),
            Some(("MiniMax-M4/max/high".to_string(), Some("high".to_string())))
        );
        assert_eq!(pick("Doubao-Seed-3", Some("high")).max_session_model(&listed), None);
        // Nearest by TRAE's order, the lower on a tie; an effort it does not
        // rank takes the first listed.
        let listed: Vec<String> = ["m/low", "m/max/low", "m/max/xhigh"]
            .iter()
            .map(|id| id.to_string())
            .collect();
        let max_effort = |effort: Option<&str>| {
            pick("m", effort)
                .max_session_model(&listed)
                .and_then(|(_, effort)| effort)
        };
        assert_eq!(max_effort(Some("high")).as_deref(), Some("xhigh"));
        assert_eq!(max_effort(Some("medium")).as_deref(), Some("low"));
        assert_eq!(max_effort(Some("custom")).as_deref(), Some("low"));
        assert_eq!(max_effort(None).as_deref(), Some("low"));
        let tie = ["m/max/low".to_string(), "m/max/high".to_string()];
        assert_eq!(
            pick("m", Some("medium")).max_session_model(&tie),
            Some(("m/max/low".to_string(), Some("low".to_string())))
        );
        // Nothing listed: the id is built as is.
        assert_eq!(
            pick("m", Some("high")).max_session_model(&[]),
            Some(("m/max/high".to_string(), Some("high".to_string())))
        );
    }

    // TRAE CLI 0.225.0 carries the variant as its own `context_window`
    // select; codeg adds no switch of its own beside it.
    #[test]
    fn trae_s_own_context_window_option_replaces_the_switch() {
        let mut options = trae_options("DeepSeek-V4.1-Flash-1214", "high");
        options.push(
            serde_json::from_value(serde_json::json!({
                "id": "context_window", "name": "Context Window",
                "category": "model_config", "type": "select",
                "currentValue": "standard",
                "options": [{"value": "standard", "name": "200K"},
                            {"value": "max", "name": "1M"}]
            }))
            .expect("TRAE 0.225.0 context window option"),
        );
        assert_eq!(trae_max_mode_support(&options), None);
    }

    #[test]
    fn only_a_model_marked_with_max_mode_offers_the_switch() {
        assert_eq!(
            trae_max_mode_support(&trae_options("DeepSeek-V4.1-Flash-1214", "high")),
            Some(Some(1_000_000))
        );
        assert_eq!(trae_max_mode_support(&trae_options("Doubao-Seed-3", "high")), None);
        let option = trae_max_mode_option(true, Some(1_000_000));
        assert_eq!(option.id, "max_mode");
        assert_eq!(
            option.description.as_deref(),
            Some("Long-context variant of the model, up to 1M tokens")
        );
        let SessionConfigKindInfo::Select(select) = option.kind else {
            panic!("select expected");
        };
        assert_eq!(select.current_value, "on");
        let values: Vec<_> = select.options.iter().map(|o| o.value.as_str()).collect();
        assert_eq!(values, ["on", "off"]);
        assert_eq!(short_token_count(256_000), "256K");
        assert_eq!(short_token_count(1_000_000), "1M");
        assert_eq!(short_token_count(512), "512");
    }

    /// The switch rides the list on its way out with the session's variant;
    /// a model without the variant drops it and puts the session back on the
    /// standard one.
    #[test]
    fn the_switch_is_attached_with_the_sessions_variant() {
        let mut state = session_state(AgentType::Trae);
        state.trae_max_mode = true;
        let max = trae_options("DeepSeek-V4.1-Flash-1214", "high");
        let shaped = Trae
            .shape_config_options(&mut state, &max, Vec::new(), true)
            .expect("TRAE shapes its list");
        assert_eq!(shaped, [trae_max_mode_option(true, Some(1_000_000))]);
        assert!(state.trae_max_mode);

        let standard = trae_options("Doubao-Seed-3", "high");
        let shaped = Trae
            .shape_config_options(&mut state, &standard, Vec::new(), false)
            .expect("TRAE shapes its list");
        assert!(shaped.is_empty());
        assert!(!state.trae_max_mode);

        let shaped = Trae
            .shape_config_options(&mut state, &max, Vec::new(), true)
            .expect("TRAE shapes its list");
        assert_eq!(shaped, [trae_max_mode_option(false, Some(1_000_000))]);
    }

    /// Its setter is the dialect's too, so a custom agent of the family gets a
    /// switch that works.
    #[test]
    fn a_custom_agent_of_the_family_gets_the_switch() {
        let mut state = session_state(AgentType::custom("my-trae").unwrap());
        state.trae_max_mode = true;
        let max = trae_options("DeepSeek-V4.1-Flash-1214", "high");
        let shaped = Trae
            .shape_config_options(&mut state, &max, Vec::new(), true)
            .expect("TRAE shapes its list");
        assert_eq!(shaped, [trae_max_mode_option(true, Some(1_000_000))]);
    }
}
