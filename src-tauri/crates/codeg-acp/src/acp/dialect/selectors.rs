//! What the dialects that build selectors of their own share: the ids the
//! composer knows them by, the legacy `models` / `modes` of a session reply as
//! selectors, the requests that move them, and the edit of a list already on
//! screen.

use std::collections::HashSet;

use agent_client_protocol::schema::v1::{
    SessionModeState, SetSessionModeRequest, SetSessionModeResponse,
};
use agent_client_protocol::JsonRpcResponse;
use serde_json::Value;

use super::{AgentRequests, SessionEvents};
use crate::acp::session_state::SessionState;
use crate::acp::types::{
    AcpEvent, SessionConfigKindInfo, SessionConfigOptionInfo, SessionConfigSelectInfo,
    SessionConfigSelectOptionInfo,
};

/// The conventional id of a model selector. ACP reserves none — `category:
/// "model"` is the spec-level signal — but every agent codeg drives spells the
/// id this way, and the frontend's `isModelConfigOption` accepts either.
pub(crate) const MODEL_OPTION_ID: &str = "model";

/// The id of a reasoning-effort selector codeg builds itself: one id for the
/// control, so a saved effort means the same thing across agents.
pub(crate) const EFFORT_OPTION_ID: &str = "reasoning_effort";

const SET_MODEL: &str = "session/set_model";
const SET_MODE: &str = "session/set_mode";

/// The model ids a session-establishing answer lists in its raw top-level
/// `models` (`availableModels[].modelId`), the session-model state that predates
/// config options. Empty when the answer carries no such list; an entry without
/// a non-empty string id is skipped.
pub(crate) fn session_model_ids(models: Option<&Value>) -> Vec<&str> {
    models
        .and_then(|models| models.get("availableModels"))
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.get("modelId")?.as_str())
                .filter(|id| !id.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// A session reply's legacy `models` (`{"currentModelId", "availableModels":
/// [{"modelId", "name", "description"}, …]}`) as the composer's model selector,
/// under the shared `model` id. `None` when the reply names no usable model; an
/// unknown `currentModelId` falls back to the first model rather than naming
/// one the list lacks.
pub(crate) fn session_model_state_option(
    models: Option<&Value>,
) -> Option<SessionConfigOptionInfo> {
    let models = models?;
    let mut seen = HashSet::new();
    let options: Vec<SessionConfigSelectOptionInfo> = models
        .get("availableModels")?
        .as_array()?
        .iter()
        .filter_map(|model| {
            let id = model.get("modelId")?.as_str()?.trim();
            if id.is_empty() || !seen.insert(id.to_string()) {
                return None;
            }
            let name = model
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(id);
            Some(SessionConfigSelectOptionInfo {
                value: id.to_string(),
                name: name.to_string(),
                description: model
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                reasoning_efforts: None,
            })
        })
        .collect();
    let first = options.first()?.value.clone();
    let current_value = models
        .get("currentModelId")
        .and_then(Value::as_str)
        .filter(|current| options.iter().any(|o| o.value == *current))
        .map(str::to_string)
        .unwrap_or(first);
    Some(SessionConfigOptionInfo {
        id: MODEL_OPTION_ID.to_string(),
        name: "Model".to_string(),
        description: None,
        category: Some("model".to_string()),
        kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
            current_value,
            options,
            groups: Vec::new(),
        }),
        recommended_value: None,
    })
}

/// Switch the model with `session/set_model {sessionId, modelId}`, for the
/// agents that list their models in the legacy `models`: Kiro (in its own ACP
/// method table, answered `{}` by 2.24.1), Hermes (answered `{}` once the
/// session runs on the new model) and TRAE CLI's variants. The stable ACP
/// schema no longer carries the method (the unstable session-model API was
/// dropped in favour of config options), so it goes out by name.
pub(crate) async fn set_session_model<A: AgentRequests + ?Sized>(
    agent: &A,
    session_id: &str,
    model_id: &str,
) -> Result<(), agent_client_protocol::Error> {
    let params = serde_json::json!({
        "sessionId": session_id,
        "modelId": model_id,
    });
    agent.request(SET_MODEL, params).await?;
    Ok(())
}

/// Switch the mode with the standard `session/set_mode`, the request alone:
/// Kiro's agent config, Hermes' edit-approval mode, or the first half of
/// ZCode's. The caller keeps the selectors and the session's mode up to date.
pub(crate) async fn set_session_mode<A: AgentRequests + ?Sized>(
    agent: &A,
    session_id: &str,
    mode_id: &str,
) -> Result<(), agent_client_protocol::Error> {
    let request = SetSessionModeRequest::new(session_id.to_string(), mode_id.to_string());
    let answer = agent
        .request(SET_MODE, request_params(SET_MODE, &request)?)
        .await?;
    <SetSessionModeResponse as JsonRpcResponse>::from_value(SET_MODE, answer)?;
    Ok(())
}

/// A typed request's params, failing with the text the typed send fails with.
pub(crate) fn request_params(
    method: &str,
    request: &impl serde::Serialize,
) -> Result<Value, agent_client_protocol::Error> {
    serde_json::to_value(request).map_err(|error| {
        agent_client_protocol::util::internal_error(format!(
            "failed to create untyped request for `{method}`: {error}"
        ))
    })
}

/// An agent's ACP modes as a selector named `name`, on the mode it is in (the
/// first one when it names none of them). `None` when it lists no mode.
pub(crate) fn mode_state_option(
    modes: &SessionModeState,
    id: &str,
    name: &str,
) -> Option<SessionConfigOptionInfo> {
    let options: Vec<SessionConfigSelectOptionInfo> = modes
        .available_modes
        .iter()
        .map(|mode| SessionConfigSelectOptionInfo {
            value: mode.id.to_string(),
            name: mode.name.clone(),
            description: mode.description.clone(),
            reasoning_efforts: None,
        })
        .collect();
    if options.is_empty() {
        return None;
    }
    let current = modes.current_mode_id.to_string();
    let current_value = if options.iter().any(|o| o.value == current) {
        current
    } else {
        options[0].value.clone()
    };
    Some(SessionConfigOptionInfo {
        id: id.to_string(),
        name: name.to_string(),
        description: None,
        category: Some("mode".to_string()),
        kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
            current_value,
            options,
            groups: Vec::new(),
        }),
        recommended_value: None,
    })
}

/// The model selector of a session's options.
pub(crate) fn model_selector(opts: &[SessionConfigOptionInfo]) -> Option<&SessionConfigSelectInfo> {
    opts.iter().find_map(|option| match &option.kind {
        SessionConfigKindInfo::Select(select) if option.id == MODEL_OPTION_ID => Some(select),
        _ => None,
    })
}

/// Point one of the selectors in `opts` at `value` (a no-op when absent).
pub(crate) fn set_select_current(opts: &mut [SessionConfigOptionInfo], id: &str, value: &str) {
    if let Some(SessionConfigKindInfo::Select(sel)) =
        opts.iter_mut().find(|o| o.id == id).map(|o| &mut o.kind)
    {
        sel.current_value = value.to_string();
    }
}

/// Whether `value` is one of the selector `id`'s values and not the one it is
/// on: a saved pick worth restoring.
pub(crate) fn select_offers_other(opts: &[SessionConfigOptionInfo], id: &str, value: &str) -> bool {
    opts.iter().find(|o| o.id == id).is_some_and(|o| {
        let SessionConfigKindInfo::Select(sel) = &o.kind else {
            return false;
        };
        sel.current_value != value && sel.options.iter().any(|x| x.value == value)
    })
}

/// Edit the session's emitted selectors and re-emit them, as ONE step against
/// every other writer of that list.
///
/// A list codeg builds has two writers that run concurrently: the conversation
/// loop answering a pick, and the connection-level frames the agent sends right
/// around the replies that loop waits on (Kiro's `_kiro.dev/metadata`, Grok's
/// catalog broadcast). A copy edited outside the lock could be emitted after
/// the other writer's list: a model switch reverting in its selector, or an
/// effort selector Kiro just withdrew coming back. So `edit` runs on the list
/// as it is under the lock that records the result, and compares what it was
/// decided on against it: a stale edit answers `false` and loses, and nothing
/// is emitted. Returns whether the list went out.
pub(crate) async fn edit_options<E: SessionEvents + ?Sized>(
    events: &E,
    edit: impl FnOnce(&mut Vec<SessionConfigOptionInfo>, &SessionState) -> bool + Send,
) -> bool {
    events
        .emit_built(Box::new(move |state: &mut SessionState| {
            let mut options = state.config_options.clone()?;
            edit(&mut options, state).then_some(AcpEvent::SessionConfigOptions {
                config_options: options,
            })
        }))
        .await
}

/// Update one selector of the session's emitted options and re-emit them.
/// `false`, and nothing emitted, when another writer has taken the selector
/// `id` off the list since.
pub(crate) async fn update_option<E: SessionEvents + ?Sized>(
    events: &E,
    id: &str,
    value: &str,
) -> bool {
    edit_options(events, |options, _| {
        if !options.iter().any(|o| o.id == id) {
            return false;
        }
        set_select_current(options, id, value);
        true
    })
    .await
}

#[cfg(test)]
pub(crate) mod testing {
    //! A host for the dialects' selector tests: the agent answers from a
    //! closure, the emitted events are recorded, and the standard pipeline is
    //! a stand-in that records what it was asked.

    use std::sync::{Arc, Mutex};

    use agent_client_protocol::schema::v1::SessionConfigOption;
    use serde_json::Value;
    use tokio::sync::RwLock;

    use crate::acp::connection::SetterOutcome;
    use crate::acp::dialect::{
        AgentRequests, BoxFuture, BuildEvent, DialectHost, SelectorSource, SessionEvents,
        SharedState,
    };
    use crate::acp::session_state::SessionState;
    use crate::acp::types::AcpEvent;
    use crate::models::agent::AgentType;

    type Answer = dyn Fn(&str, &Value) -> Result<Value, agent_client_protocol::Error> + Send + Sync;

    pub(crate) struct FakeHost {
        state: SharedState,
        answer: Box<Answer>,
        /// Every request sent, method and params, in order.
        pub(crate) requests: Mutex<Vec<(String, Value)>>,
        /// Every event emitted, in order.
        pub(crate) events: Mutex<Vec<AcpEvent>>,
        /// Every `config_id=value` the standard setter was asked for.
        pub(crate) standard_sets: Mutex<Vec<String>>,
    }

    impl FakeHost {
        /// A session of `agent` whose agent answers every request with `{}`.
        pub(crate) fn new(agent: AgentType) -> Self {
            Self::answering(agent, |_, _| Ok(serde_json::json!({})))
        }

        pub(crate) fn answering(
            agent: AgentType,
            answer: impl Fn(&str, &Value) -> Result<Value, agent_client_protocol::Error>
                + Send
                + Sync
                + 'static,
        ) -> Self {
            Self {
                state: Arc::new(RwLock::new(SessionState::new(
                    "conn-fake".to_string(),
                    agent,
                    None,
                    "main".to_string(),
                    None,
                ))),
                answer: Box::new(answer),
                requests: Mutex::default(),
                events: Mutex::default(),
                standard_sets: Mutex::default(),
            }
        }

        /// The events emitted since the last call.
        pub(crate) fn take_events(&self) -> Vec<AcpEvent> {
            std::mem::take(&mut *self.events.lock().unwrap())
        }
    }

    impl AgentRequests for FakeHost {
        fn request<'a>(
            &'a self,
            method: &'a str,
            params: Value,
        ) -> BoxFuture<'a, Result<Value, agent_client_protocol::Error>> {
            let answer = (self.answer)(method, &params);
            self.requests
                .lock()
                .unwrap()
                .push((method.to_string(), params));
            Box::pin(std::future::ready(answer))
        }
    }

    impl SessionEvents for FakeHost {
        fn emit<'a>(&'a self, event: AcpEvent) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                self.emit_built(Box::new(move |_: &mut SessionState| Some(event)))
                    .await;
            })
        }

        fn emit_built<'a>(&'a self, build: BuildEvent<'a>) -> BoxFuture<'a, bool> {
            Box::pin(async move {
                let mut state = self.state.write().await;
                let Some(event) = build(&mut state) else {
                    return false;
                };
                state.apply_event(&event);
                self.events.lock().unwrap().push(event);
                true
            })
        }

        fn state(&self) -> &SharedState {
            &self.state
        }
    }

    impl DialectHost for FakeHost {
        fn set_standard_option<'a>(
            &'a self,
            _session_id: &'a str,
            config_id: &'a str,
            value_id: &'a str,
        ) -> BoxFuture<'a, Result<SetterOutcome, agent_client_protocol::Error>> {
            self.standard_sets
                .lock()
                .unwrap()
                .push(format!("{config_id}={value_id}"));
            Box::pin(std::future::ready(Ok(SetterOutcome::Confirmed {
                current: value_id.to_string(),
            })))
        }

        fn replay_preferences<'a>(
            &'a self,
            source: SelectorSource<'a>,
        ) -> BoxFuture<'a, Vec<SessionConfigOption>> {
            Box::pin(std::future::ready(source.initial_config_options.to_vec()))
        }

        fn emit_options<'a>(&'a self, options: Vec<SessionConfigOption>) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                self.emit(AcpEvent::SessionConfigOptions {
                    config_options: crate::acp::connection::map_session_config_options(&options),
                })
                .await;
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::FakeHost;
    use super::*;
    use crate::models::agent::AgentType;

    fn select(id: &str, current: &str, values: &[&str]) -> SessionConfigOptionInfo {
        SessionConfigOptionInfo {
            id: id.to_string(),
            name: id.to_string(),
            description: None,
            category: None,
            kind: SessionConfigKindInfo::Select(SessionConfigSelectInfo {
                current_value: current.to_string(),
                options: values
                    .iter()
                    .map(|value| SessionConfigSelectOptionInfo {
                        value: value.to_string(),
                        name: value.to_string(),
                        description: None,
                        reasoning_efforts: None,
                    })
                    .collect(),
                groups: Vec::new(),
            }),
            recommended_value: None,
        }
    }

    fn current(options: &[SessionConfigOptionInfo], id: &str) -> Option<String> {
        crate::acp::connection::current_config_option_values(options)
            .get(id)
            .cloned()
    }

    #[test]
    fn session_model_ids_reads_the_flat_list_and_skips_unusable_entries() {
        let models = serde_json::json!({
            "availableModels": [
                {"modelId": "a", "name": "A"},
                {"name": "no id"},
                {"modelId": ""},
                {"modelId": 7},
                {"modelId": "b"},
            ]
        });
        assert_eq!(session_model_ids(Some(&models)), vec!["a", "b"]);
        assert!(session_model_ids(None).is_empty());
        assert!(session_model_ids(Some(&serde_json::json!({}))).is_empty());
        let not_a_list = serde_json::json!({"availableModels": {"modelId": "a"}});
        assert!(session_model_ids(Some(&not_a_list)).is_empty());
    }

    #[tokio::test]
    async fn an_option_on_screen_is_updated_and_the_list_goes_out() {
        let host = FakeHost::new(AgentType::Kiro);
        assert!(
            !update_option(&host, "model", "m2").await,
            "nothing on screen yet"
        );
        host.state().write().await.config_options = Some(vec![
            select("model", "m1", &["m1", "m2"]),
            select("mode", "plan", &["plan", "act"]),
        ]);
        assert!(update_option(&host, "model", "m2").await);
        let events = host.take_events();
        let [AcpEvent::SessionConfigOptions { config_options }] = events.as_slice() else {
            panic!("one list expected: {events:?}");
        };
        assert_eq!(current(config_options, "model").as_deref(), Some("m2"));
        assert_eq!(current(config_options, "mode").as_deref(), Some("plan"));
        assert_eq!(
            host.state().read().await.config_options.as_ref(),
            Some(config_options)
        );
    }

    /// Two writers of one list: the one whose decision no longer matches what
    /// is on screen loses, and the other's list stays as it is — a selector it
    /// withdrew does not come back, nor does a value it replaced.
    #[tokio::test]
    async fn a_stale_edit_loses_to_the_list_another_writer_emitted_first() {
        let host = FakeHost::new(AgentType::Kiro);
        host.state().write().await.config_options = Some(vec![
            select("model", "m1", &["m1", "m2"]),
            select("reasoning_effort", "low", &["low", "high"]),
        ]);
        // Decided while `m1` was the model, on a list with an effort.
        let decided_on = "m1";
        // The other writer: the model moved, and takes no effort.
        assert!(
            edit_options(&host, |options, _| {
                set_select_current(options, "model", "m2");
                options.retain(|o| o.id != "reasoning_effort");
                true
            })
            .await
        );
        let settled = host.state().read().await.config_options.clone();
        host.take_events();

        assert!(!update_option(&host, "reasoning_effort", "high").await);
        let stale = edit_options(&host, |options, _| {
            if current(options, "model").as_deref() != Some(decided_on) {
                return false;
            }
            options.push(select("reasoning_effort", "high", &["low", "high"]));
            true
        })
        .await;
        assert!(!stale);
        assert!(host.take_events().is_empty());
        assert_eq!(host.state().read().await.config_options, settled);
    }

    #[tokio::test]
    async fn the_legacy_setters_send_their_methods_and_read_the_answer() {
        let host = FakeHost::answering(AgentType::Kiro, |method, params| match method {
            "session/set_mode" if params["modeId"] == "gone" => {
                Err(agent_client_protocol::Error::invalid_params())
            }
            _ => Ok(serde_json::json!({})),
        });
        set_session_model(&host, "s1", "m2").await.expect("set");
        set_session_mode(&host, "s1", "plan").await.expect("set");
        assert!(set_session_mode(&host, "s1", "gone").await.is_err());
        let requests = host.requests.lock().unwrap().clone();
        assert_eq!(
            requests[..2],
            [
                (
                    "session/set_model".to_string(),
                    serde_json::json!({"sessionId": "s1", "modelId": "m2"})
                ),
                (
                    "session/set_mode".to_string(),
                    serde_json::json!({"sessionId": "s1", "modeId": "plan"})
                ),
            ]
        );
        assert!(host.take_events().is_empty(), "the caller shows the switch");
    }
}
