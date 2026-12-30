//! Raw JSON-RPC requests: any method name, the raw result back (DESIGN §16.5).
//!
//! `agent-client-protocol` 3.6.0 sends an [`UntypedMessage`] exactly as it is
//! built. On a client connection `send_request_to(Agent, ..)` takes the
//! counterpart style, which passes the message through unchanged, and only the
//! schema's typed `ExtRequest` path adds a `_` to a method. So the standard
//! methods 3.6.0 has no typed request for (`auth/status`, `session/options`,
//! `session/set_title`) go out here as they are, the way `session/set_model`
//! already does (`selectors.rs`), and so do the extensions (`_session/steering`).
//!
//! The same module is the connection's side of the dialect seam: dialects talk
//! to their agent through [`AgentRequests`], emit through [`SessionEvents`], and
//! use the connection's selector pipeline through [`DialectHost`], never
//! through a `ConnectionTo`.

use super::*;
use crate::acp::dialect::{
    AgentRequests, BoxFuture, BuildEvent, DialectHost, RawFrame, SelectorSource, SessionEvents,
    SharedState,
};

/// The request [`send_raw_request`] sends: `method` verbatim, `params` as given.
pub(super) fn build_raw_request(method: &str, params: serde_json::Value) -> UntypedMessage {
    UntypedMessage {
        method: method.to_string(),
        params,
    }
}

/// Send `method` to the agent and wait for its raw result.
pub(super) async fn send_raw_request(
    cx: &ConnectionTo<Agent>,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, agent_client_protocol::Error> {
    cx.send_request_to(Agent, build_raw_request(method, params))
        .block_task()
        .await
}

/// A notification as the dialect hooks read it, `None` for any other dispatch.
pub(super) fn raw_frame(dispatch: &Dispatch) -> Option<RawFrame<'_>> {
    match dispatch {
        Dispatch::Notification(message) => Some(RawFrame {
            method: message.method(),
            params: message.params(),
        }),
        _ => None,
    }
}

impl AgentRequests for ConnectionTo<Agent> {
    fn request<'a>(
        &'a self,
        method: &'a str,
        params: serde_json::Value,
    ) -> BoxFuture<'a, Result<serde_json::Value, agent_client_protocol::Error>> {
        Box::pin(send_raw_request(self, method, params))
    }
}

/// A connection's side of [`SessionEvents`]: its session state and the emitter
/// its events go out on.
pub(super) struct SessionEmitter<'a> {
    pub(super) state: &'a SharedState,
    pub(super) emitter: &'a EventEmitter,
}

impl SessionEvents for SessionEmitter<'_> {
    fn emit<'a>(&'a self, event: AcpEvent) -> BoxFuture<'a, ()> {
        Box::pin(emit_with_state(self.state, self.emitter, event))
    }

    fn emit_built<'a>(&'a self, build: BuildEvent<'a>) -> BoxFuture<'a, bool> {
        Box::pin(emit_with_state_built(self.state, self.emitter, build))
    }

    fn state(&self) -> &SharedState {
        self.state
    }
}

/// A connection's side of [`DialectHost`]: its agent, its session state and
/// the emitter its events go out on.
pub(super) struct ConnectionHost<'a> {
    pub(super) cx: &'a ConnectionTo<Agent>,
    pub(super) state: &'a SharedState,
    pub(super) emitter: &'a EventEmitter,
}

impl AgentRequests for ConnectionHost<'_> {
    fn request<'a>(
        &'a self,
        method: &'a str,
        params: serde_json::Value,
    ) -> BoxFuture<'a, Result<serde_json::Value, agent_client_protocol::Error>> {
        self.cx.request(method, params)
    }
}

impl SessionEvents for ConnectionHost<'_> {
    fn emit<'a>(&'a self, event: AcpEvent) -> BoxFuture<'a, ()> {
        Box::pin(emit_with_state(self.state, self.emitter, event))
    }

    fn emit_built<'a>(&'a self, build: BuildEvent<'a>) -> BoxFuture<'a, bool> {
        Box::pin(emit_with_state_built(self.state, self.emitter, build))
    }

    fn state(&self) -> &SharedState {
        self.state
    }
}

impl DialectHost for ConnectionHost<'_> {
    fn set_standard_option<'a>(
        &'a self,
        session_id: &'a str,
        config_id: &'a str,
        value_id: &'a str,
    ) -> BoxFuture<'a, Result<SetterOutcome, agent_client_protocol::Error>> {
        Box::pin(async move {
            set_session_config_option(
                self.cx,
                &SessionId::new(session_id.to_string()),
                self.state,
                self.emitter,
                config_id.to_string(),
                value_id.to_string(),
            )
            .await
        })
    }

    fn replay_preferences<'a>(
        &'a self,
        source: SelectorSource<'a>,
    ) -> BoxFuture<'a, Vec<SessionConfigOption>> {
        Box::pin(async move {
            apply_preferred_session_options(
                self.cx,
                &SessionId::new(source.session_id.to_string()),
                source.modes,
                self.state,
                self.emitter,
                source.preferred_mode_id,
                source.preferred_config_values,
                source.models,
                source.initial_config_options.to_vec(),
            )
            .await
        })
    }

    fn emit_options<'a>(&'a self, options: Vec<SessionConfigOption>) -> BoxFuture<'a, ()> {
        Box::pin(emit_session_config_options_values(
            self.state,
            self.emitter,
            options,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::JsonRpcMessage;

    /// The method names §16.5 needs and the extensions codeg already sends:
    /// each goes out exactly as written, with no `_` added to a standard one
    /// and none doubled on an extension.
    #[test]
    fn a_raw_request_keeps_its_method_verbatim() {
        let params = serde_json::json!({"sessionId": "s1", "title": "Renamed"});
        for method in [
            "auth/status",
            "session/options",
            "session/set_title",
            "session/set_model",
            "_session/steering",
            "_kiro.dev/commands/execute",
        ] {
            let request = build_raw_request(method, params.clone());
            assert_eq!(request.method(), method);
            assert_eq!(request.params(), &params);
            // What the transport serializes is the same message.
            let outgoing = request.to_untyped_message().expect("untyped");
            assert_eq!(outgoing.method, method);
            assert_eq!(outgoing.params, params);
            // And the same one the crate's own constructor builds.
            assert_eq!(
                request,
                UntypedMessage::new(method, params.clone()).expect("builds")
            );
        }
    }

    #[test]
    fn a_notification_reads_as_a_raw_frame() {
        let params = serde_json::json!({"sessionId": "s1", "update": {"sessionUpdate": "plan"}});
        let dispatch: Dispatch =
            Dispatch::Notification(build_raw_request("session/update", params.clone()));
        let frame = raw_frame(&dispatch).expect("a notification");
        assert_eq!(frame.method, "session/update");
        assert_eq!(frame.params, &params);
        assert_eq!(frame.session_update_kind(), Some("plan"));
    }

    #[test]
    fn raw_request_params_are_sent_as_given() {
        let request = build_raw_request("session/options", serde_json::Value::Null);
        assert_eq!(request.params(), &serde_json::Value::Null);
        let request = build_raw_request("auth/status", serde_json::json!({}));
        assert_eq!(request.params(), &serde_json::json!({}));
    }
    /// One `effort` select on `current`.
    fn effort_options(current: &str) -> Vec<SessionConfigOption> {
        serde_json::from_value(serde_json::json!([{
            "type": "select", "id": "effort", "name": "Effort", "category": "thought_level",
            "currentValue": current,
            "options": [
                {"value": "low", "name": "Low"},
                {"value": "medium", "name": "Medium"},
                {"value": "high", "name": "High"}
            ]
        }]))
        .expect("options")
    }

    async fn shown_effort(state: &SharedState) -> Option<String> {
        let state = state.read().await;
        current_config_option_values(state.config_options.as_deref()?)
            .get("effort")
            .cloned()
    }

    /// What a dialect does through its host is what the connection does itself:
    /// the preferences are replayed and an option is set with
    /// `session/set_config_option`, the answered list goes on screen, and an
    /// event is decided on the state as the emit's lock finds it — a stale
    /// decision emits nothing.
    #[tokio::test]
    async fn a_dialects_host_runs_the_connections_own_selector_pipeline() {
        use agent_client_protocol::schema::v1::SetSessionConfigOptionResponse;

        let sent: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let log = Arc::clone(&sent);
        let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
        let agent = tokio::spawn(
            Agent
                .builder()
                .on_receive_request(
                    async move |req: SetSessionConfigOptionRequest,
                                responder: Responder<SetSessionConfigOptionResponse>,
                                _cx: ConnectionTo<Client>| {
                        let wire = serde_json::to_value(&req).expect("serializes");
                        let value = wire["value"].as_str().unwrap_or_default().to_string();
                        log.lock().unwrap().push(format!(
                            "{}:{}={value}",
                            wire["sessionId"].as_str().unwrap_or_default(),
                            wire["configId"].as_str().unwrap_or_default(),
                        ));
                        // It settles on `medium` when asked for `high`.
                        let settled = if value == "high" { "medium" } else { value.as_str() };
                        responder.respond(SetSessionConfigOptionResponse::new(effort_options(
                            settled,
                        )))
                    },
                    on_receive_request!(),
                )
                .connect_with(agent_end, async |_cx: ConnectionTo<Client>| {
                    std::future::pending::<Result<(), agent_client_protocol::Error>>().await
                }),
        );
        let state: SharedState = Arc::new(RwLock::new(SessionState::new(
            "conn-host".to_string(),
            AgentType::Gemini,
            None,
            "win".to_string(),
            None,
        )));
        let host_state = Arc::clone(&state);
        Client
            .builder()
            .connect_with(client_end, async move |cx: ConnectionTo<Agent>| {
                let host = ConnectionHost {
                    cx: &cx,
                    state: &host_state,
                    emitter: &EventEmitter::Noop,
                };
                let prefs = BTreeMap::from([("effort".to_string(), "low".to_string())]);
                let initial = effort_options("medium");
                let replayed = host
                    .replay_preferences(SelectorSource {
                        session_id: "s1",
                        meta: None,
                        models: None,
                        modes: None,
                        preferred_mode_id: None,
                        preferred_config_values: &prefs,
                        initial_config_options: &initial,
                    })
                    .await;
                assert_eq!(shown_effort(&host_state).await, None, "the caller emits it");
                host.emit_options(replayed).await;
                assert_eq!(shown_effort(&host_state).await.as_deref(), Some("low"));

                let outcome = host.set_standard_option("s1", "effort", "high").await?;
                assert_eq!(
                    outcome,
                    SetterOutcome::Confirmed {
                        current: "medium".to_string()
                    }
                );
                assert_eq!(shown_effort(&host_state).await.as_deref(), Some("medium"));

                // Decided while `low` was on screen: the list has moved since.
                let before = host_state.read().await.event_seq;
                let emitted = crate::acp::dialect::selectors::edit_options(&host, |shown, _| {
                    let current = current_config_option_values(shown);
                    current.get("effort").map(String::as_str) == Some("low")
                })
                .await;
                assert!(!emitted);
                assert_eq!(host_state.read().await.event_seq, before);
                let emitted =
                    crate::acp::dialect::selectors::update_option(&host, "effort", "high").await;
                assert!(emitted);
                assert_eq!(shown_effort(&host_state).await.as_deref(), Some("high"));
                Ok(())
            })
            .await
            .expect("the host runs");
        agent.abort();
        assert_eq!(
            *sent.lock().unwrap(),
            ["s1:effort=low", "s1:effort=high"],
            "an edit of what is shown asks the agent for nothing"
        );
    }
}
