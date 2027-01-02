//! Tests of the `standard` area: each standard method and update, from an
//! agent that advertised it and from one that didn't.

use super::*;
use crate::usage_limits::is_exhausted;
use codeg_protocol::agent::{
    AgentInstanceId, AuthState, CredentialBinding, Failure, FailureClass, LimitScope,
    ResolvedLaunch,
};
use serde_json::{json, Value};

type RawAnswer = Result<Value, agent_client_protocol::Error>;

/// An agent that hands every request to `answer` as it came over the wire,
/// and reports it as `(method, params)`.
struct RawAgent {
    seen: mpsc::UnboundedReceiver<(String, Value)>,
    task: tokio::task::JoinHandle<()>,
}

impl RawAgent {
    /// `answer` is also given the connection, to send something ahead of its
    /// answer.
    fn start(
        agent_end: agent_client_protocol::Channel,
        answer: impl Fn(&ConnectionTo<Client>, &str, &Value) -> RawAnswer + Send + Sync + 'static,
    ) -> Self {
        let (seen_tx, seen) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            let _ = Agent
                .builder()
                .on_receive_request(
                    async move |request: UntypedMessage,
                                responder: Responder<Value>,
                                cx: ConnectionTo<Client>| {
                        let _ = seen_tx.send((request.method.clone(), request.params.clone()));
                        responder.respond_with_result(answer(
                            &cx,
                            &request.method,
                            &request.params,
                        ))
                    },
                    on_receive_request!(),
                )
                .connect_with(agent_end, async move |_cx: ConnectionTo<Client>| {
                    std::future::pending::<Result<(), agent_client_protocol::Error>>().await
                })
                .await;
        });
        Self { seen, task }
    }

    /// Every request up to and including the next `method`.
    async fn until(&mut self, method: &str) -> Vec<(String, Value)> {
        let mut requests = Vec::new();
        loop {
            let next =
                tokio::time::timeout(std::time::Duration::from_secs(10), self.seen.recv())
                    .await
                    .unwrap_or_else(|_| panic!("no {method}; got {requests:#?}"))
                    .expect("the agent is running");
            let last = next.0 == method;
            requests.push(next);
            if last {
                return requests;
            }
        }
    }

    /// The requests that came since, without waiting.
    fn so_far(&mut self) -> Vec<(String, Value)> {
        let mut requests = Vec::new();
        while let Ok(next) = self.seen.try_recv() {
            requests.push(next);
        }
        requests
    }
}

impl Drop for RawAgent {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn methods(requests: &[(String, Value)]) -> Vec<&str> {
    requests.iter().map(|(method, _)| method.as_str()).collect()
}

fn invalid_params() -> agent_client_protocol::Error {
    agent_client_protocol::Error::new(-32602, "Invalid params")
}

/// The selectors of the scripted agent: a model, its effort and a switch.
fn options(values: &BTreeMap<String, String>) -> Value {
    let value = |id: &str, fresh: &str| values.get(id).cloned().unwrap_or(fresh.to_string());
    json!([
        {"id": "model", "name": "Model", "category": "model", "type": "select",
         "currentValue": value("model", "a"),
         "options": [{"value": "a", "name": "A"}, {"value": "b", "name": "B"}]},
        {"id": "effort", "name": "Effort", "category": "thought_level", "type": "select",
         "currentValue": value("effort", "medium"),
         "options": [{"value": "medium", "name": "Medium"}, {"value": "high", "name": "High"}]},
        {"id": "web", "name": "Web", "type": "boolean",
         "currentValue": value("web", "false") == "true"},
    ])
}

/// Put the `configId` / `value` pair `option` into `held`.
fn take_option(held: &mut BTreeMap<String, String>, option: &Value) {
    let value = match &option["value"] {
        Value::String(value) => value.clone(),
        other => other.to_string(),
    };
    held.insert(option["configId"].as_str().expect("an id").to_string(), value);
}

/// An agent with those selectors and `capabilities`. It takes the
/// `configOptions` of a request that opens a session, or calls them invalid
/// when it `refuses` them.
fn selector_agent(
    capabilities: Value,
    refuses: bool,
) -> impl Fn(&ConnectionTo<Client>, &str, &Value) -> RawAnswer + Send + Sync + 'static {
    let held = std::sync::Mutex::new(BTreeMap::<String, String>::new());
    move |_cx: &ConnectionTo<Client>, method: &str, params: &Value| {
        let mut held = held.lock().unwrap();
        match method {
            "initialize" => Ok(json!({"protocolVersion": 1, "agentCapabilities": capabilities})),
            "session/options" => Ok(json!({"configOptions": options(&BTreeMap::new())})),
            "session/new" | "session/load" | "session/resume" => {
                if let Some(initial) = params.get("configOptions") {
                    if refuses {
                        return Err(invalid_params());
                    }
                    for option in initial.as_array().expect("a list") {
                        take_option(&mut held, option);
                    }
                }
                Ok(json!({"sessionId": "s1", "configOptions": options(&held)}))
            }
            "session/set_config_option" => {
                take_option(&mut held, params);
                Ok(json!({"configOptions": options(&held)}))
            }
            _ => Ok(json!({})),
        }
    }
}

fn saved(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(id, value)| (id.to_string(), value.to_string()))
        .collect()
}

async fn selectors_ready(run: &mut HandshakeRun) {
    loop {
        let envelope = tokio::time::timeout(std::time::Duration::from_secs(10), run.events.recv())
            .await
            .expect("the selectors settle")
            .expect("event stream");
        if matches!(envelope.payload, AcpEvent::SelectorsReady) {
            return;
        }
    }
}

/// Disconnect, and expect the connection to end without an error.
async fn disconnect(run: HandshakeRun) {
    run.cmd_tx
        .send(ConnectionCommand::Disconnect)
        .await
        .expect("the connection is running");
    let (ended, _) = run.ended().await;
    assert!(ended.is_ok(), "{ended:?}");
}

/// Each selector's current and recommended value.
async fn selectors(run: &HandshakeRun) -> Vec<(String, String, Option<String>)> {
    let state = run.state.read().await;
    let shown = state.config_options.clone().expect("selectors");
    let current = current_config_option_values(&shown);
    shown
        .into_iter()
        .map(|option| {
            let value = current[&option.id].clone();
            (option.id, value, option.recommended_value)
        })
        .collect()
}

fn selector(id: &str, value: &str, recommended: Option<&str>) -> (String, String, Option<String>) {
    (id.into(), value.into(), recommended.map(Into::into))
}

fn new_state(launch: Option<LaunchIdentity>) -> Arc<RwLock<SessionState>> {
    let mut state = SessionState::new(
        "conn-standard".to_string(),
        AgentType::OpenClaw,
        None,
        "test-window".to_string(),
        None,
    );
    state.standard.launch = launch;
    Arc::new(RwLock::new(state))
}

/// A launch on a credential no other test names.
fn launch(binding: &str) -> LaunchIdentity {
    LaunchIdentity {
        instance: AgentInstanceId::default_for(AgentType::OpenClaw),
        binding: Some(CredentialBinding::new(binding)),
        provider: "openclaw".to_string(),
    }
}

/// Whether the limits of `launch`'s credential are known to be spent.
fn is_spent(launch: &LaunchIdentity) -> bool {
    let binding = launch.binding.as_ref().expect("a known credential");
    is_exhausted(binding, &launch.provider, None).is_exhausted()
}

// ---- initialize ----

#[test]
fn initialize_asks_for_tokens_and_notices_and_a_composer_for_suggestions() {
    let request = InitializeRequest::new(ProtocolVersion::V1);
    let session = |composes| {
        initialize_params(&request, AgentType::Gemini, composes).unwrap()["clientCapabilities"]["session"].clone()
    };
    assert_eq!(
        session(true),
        json!({"notices": {}, "tokenUsage": {}, "promptSuggestions": {}})
    );
    assert_eq!(session(false), json!({"notices": {}, "tokenUsage": {}}));

    // What the typed request says stays.
    let request = InitializeRequest::new(ProtocolVersion::V1).client_capabilities(
        ClientCapabilities::new()
            .terminal(true)
            .session(ClientSessionCapabilities::new().compaction(CompactionCapabilities::new())),
    );
    let params = initialize_params(&request, AgentType::Gemini, false).unwrap();
    assert_eq!(params["protocolVersion"], json!(1));
    assert_eq!(params["clientCapabilities"]["terminal"], json!(true));
    assert_eq!(
        params["clientCapabilities"]["session"],
        json!({"compaction": {}, "notices": {}, "tokenUsage": {}})
    );
}

#[test]
fn a_capability_is_advertised_by_an_object() {
    let read = |capabilities: Value| {
        StandardCapabilities::read(&json!({"agentCapabilities": capabilities}))
    };
    assert_eq!(
        read(json!({
            "auth": {"status": {}}, "quota": {},
            "sessionCapabilities": {"options": {}, "title": {}},
        })),
        StandardCapabilities {
            auth_status: true,
            quota: true,
            options: true,
            title: true,
        }
    );
    for none in [
        json!({}),
        json!({"auth": {"status": null}, "quota": null, "sessionCapabilities": {"options": false}}),
    ] {
        assert_eq!(read(none), StandardCapabilities::default());
    }
    assert_eq!(
        StandardCapabilities::read(&json!({})),
        StandardCapabilities::default()
    );
}

// ---- auth/status ----

/// The answer to `auth/status` can be older than an update that came first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_advertised_sign_in_is_asked_and_an_update_outranks_the_answer() {
    for (pushes, expected) in [
        (false, AuthState::SignedIn),
        (true, AuthState::SignedOut),
    ] {
        let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
        let mut agent = RawAgent::start(agent_end, move |cx, method, _params| match method {
            "initialize" => Ok(json!({"protocolVersion": 1, "agentCapabilities": {
                "auth": {"status": {}}, "quota": {},
            }})),
            "auth/status" => {
                if pushes {
                    cx.send_notification(UntypedMessage::new(
                        "auth/status_update",
                        json!({"state": "unauthenticated"}),
                    )?)?;
                }
                Ok(json!({"state": "authenticated", "accounts": [{"email": "me@example.com"}]}))
            }
            "quota/status" => Ok(json!({"pools": []})),
            "session/new" => Ok(json!({"sessionId": "s1"})),
            _ => Ok(json!({})),
        });
        let run = HandshakeRun::start(client_end).await;
        // Asked last, once the sign-in is settled.
        let requests = agent.until("quota/status").await;
        assert!(methods(&requests).contains(&"auth/status"), "{requests:?}");
        assert_eq!(run.state.read().await.standard.auth, Some(expected));
        disconnect(run).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_advertises_nothing_is_asked_nothing_new() {
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let mut agent = RawAgent::start(agent_end, selector_agent(json!({}), false));
    let mut run = HandshakeRun::start(client_end).await;
    selectors_ready(&mut run).await;
    assert_eq!(methods(&agent.so_far()), ["initialize", "session/new"]);
    {
        let state = run.state.read().await;
        assert_eq!(state.standard.auth, None);
        assert!(state.standard.titles.is_none());
    }
    // None of its selectors is marked either.
    assert_eq!(
        selectors(&run).await,
        [
            selector("model", "a", None),
            selector("effort", "medium", None),
            selector("web", "false", None),
        ]
    );
    disconnect(run).await;
}

#[tokio::test]
async fn a_sign_in_update_counts_when_advertised() {
    let update = |state: &str| -> AuthStatusNotification {
        serde_json::from_value(json!({
            "state": state,
            "accounts": [{"email": "me@example.com", "name": "Me"}],
        }))
        .unwrap()
    };
    // Whoever is signed in is not for a log.
    let debug = format!("{:?}", update("authenticated"));
    assert!(debug.contains("authenticated"), "{debug}");
    assert!(!debug.contains("example.com"), "{debug}");

    let state = new_state(None);
    handle_standard_auth_update(AgentType::OpenClaw, &state, update("authenticated")).await;
    assert_eq!(state.read().await.standard.auth, None);

    state.write().await.standard.capabilities.auth_status = true;
    for (told, expected) in [
        ("authenticated", AuthState::SignedIn),
        ("unauthenticated", AuthState::SignedOut),
        ("not_required", AuthState::SignedIn),
        ("unknown", AuthState::Unknown),
        ("_vendor", AuthState::Unknown),
    ] {
        handle_standard_auth_update(AgentType::OpenClaw, &state, update(told)).await;
        assert_eq!(state.read().await.standard.auth, Some(expected), "{told}");
    }
}

// ---- quota/status ----

#[test]
fn a_quota_blocks_once_every_usable_pool_is_spent() {
    let allowance = |pools: Value| quota_allowance(&json!({ "pools": pools }));
    let at = |text: &str| {
        chrono::DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&chrono::Utc)
    };
    let (early, late) = ("2099-01-01T00:00:00Z", "2099-01-02T00:00:00Z");

    // Room somewhere proves nothing about the next request.
    for pools in [
        json!([]),
        json!([{"poolId": "p", "state": "available",
                "meters": [{"meterId": "m", "usedPercent": 100}]}]),
        json!([{"poolId": "p", "meters": [{"meterId": "m", "usedPercent": 99.5}]}]),
        json!([{"poolId": "p", "state": "exhausted", "meters": []},
               {"poolId": "q", "meters": [{"meterId": "m", "status": "ok"}]}]),
        json!([{"poolId": "p", "state": "unavailable", "meters": []}]),
    ] {
        assert_eq!(allowance(pools.clone()), Default::default(), "{pools}");
    }

    // Two spent meters of one pool: it is back with the later one.
    let spent = allowance(json!([
        {"poolId": "p", "meters": [
            {"meterId": "m", "usedPercent": 100, "resetsAt": early},
            {"meterId": "n", "status": "exceeded", "resetsAt": late},
        ]},
        {"poolId": "gone", "state": "unavailable", "meters": []},
    ]));
    assert_eq!(spent.plan_allowed, Some(false));
    assert_eq!(spent.resets_at, Some(at(late)));

    // Two spent pools: the first one back ends it.
    let meter = |reset: &str| json!([{"meterId": "m", "status": "exceeded", "resetsAt": reset}]);
    let spent = allowance(json!([
        {"poolId": "p", "state": "exhausted", "meters": meter(late)},
        {"poolId": "q", "state": "exhausted", "meters": meter(early)},
    ]));
    assert_eq!(spent.resets_at, Some(at(early)));

    // One of them doesn't say when.
    let spent = allowance(json!([
        {"poolId": "p", "state": "exhausted", "meters": meter(late)},
        {"poolId": "q", "state": "exhausted", "meters": []},
    ]));
    assert_eq!(spent.plan_allowed, Some(false));
    assert_eq!(spent.resets_at, None);
}

#[tokio::test]
async fn an_advertised_quota_is_evidence_for_the_credential() {
    let status = json!({"pools": [{"poolId": "p", "state": "exhausted", "meters": []}]});
    for (advertised, binding) in [(false, "standard-quota-off"), (true, "standard-quota-on")] {
        let launch = launch(binding);
        let state = new_state(Some(launch.clone()));
        state.write().await.standard.capabilities.quota = advertised;
        apply_quota_status(&state, &EventEmitter::Noop, &status).await;
        assert_eq!(is_spent(&launch), advertised);
    }
}

/// An environment that is not the one the launch was bound with can name
/// another login: what the agent then says about its limits is booked nowhere.
#[tokio::test]
async fn limits_are_booked_only_on_the_login_the_process_runs_on() {
    let bound = CredentialBinding::new("standard-moved-login");
    let resolved = |kind| codeg_protocol::agent::ResolvedLaunch {
        instance: AgentInstanceId::default_for(kind),
        program: PathBuf::new(),
        args: Vec::new(),
        env_set: BTreeMap::new(),
        env_remove: Vec::new(),
        home: BTreeMap::new(),
        credential_binding: bound.clone(),
        provider_binding: None,
    };
    let row = saved(&[("CLAUDE_CONFIG_DIR", "/home/a")]);
    let moved = saved(&[("CLAUDE_CONFIG_DIR", "/home/b")]);
    let extension_agent = AgentType::Custom("ext~acme.helper~helper");
    assert!(extension_agent.is_extension_agent());

    let own = LaunchIdentity::of(&resolved(AgentType::OpenClaw), &row, &row);
    assert_eq!(own.binding.as_ref(), Some(&bound));
    for elsewhere in [
        LaunchIdentity::of(&resolved(AgentType::OpenClaw), &row, &moved),
        // Its declaration's env is not among the two.
        LaunchIdentity::of(&resolved(extension_agent), &row, &row),
    ] {
        assert_eq!(elsewhere.binding, None);
        let e = quota_error("2099-01-01T00:00:00Z");
        let dialect = crate::acp::dialect::dialect_for(AgentType::OpenClaw);
        let failure = classify_rejection(dialect, &e, Some(&elsewhere));
        assert_eq!(failure.class, FailureClass::UsageLimit);
        assert_eq!(failure.limit, None);

        let state = new_state(Some(elsewhere));
        state.write().await.standard.capabilities.quota = true;
        let status = json!({"pools": [{"poolId": "p", "state": "exhausted", "meters": []}]});
        apply_quota_status(&state, &EventEmitter::Noop, &status).await;
        note_rejection(AgentType::OpenClaw, &state, &EventEmitter::Noop, &failure).await;
        assert!(!is_spent(&own));
    }
}

// ---- session/options ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_probe_with_session_options_opens_no_session() {
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let capabilities = json!({"sessionCapabilities": {"options": {}}});
    let mut agent = RawAgent::start(agent_end, selector_agent(capabilities, false));
    let mut run = HandshakeRun::start_as(client_end, PROBE_OWNER, None, BTreeMap::new()).await;
    selectors_ready(&mut run).await;
    // The value a new session starts with is the recommended one.
    assert_eq!(
        selectors(&run).await,
        [
            selector("model", "a", Some("a")),
            selector("effort", "medium", Some("medium")),
            selector("web", "false", None),
        ]
    );
    disconnect(run).await;
    let requests = agent.so_far();
    assert_eq!(methods(&requests), ["initialize", "session/options"]);
    assert!(requests[1].1["cwd"].is_string(), "{requests:?}");
}

/// #1636: `agy acp` saves a session as soon as it is opened. The one a probe
/// opened goes with it; one of the user's stays, also with nothing said in it,
/// and so does a probe's that became a conversation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_session_a_probe_opened_is_not_left_behind() {
    const SESSION: &str = "a71b8707-ee99-47c8-a9d4-cb5a7ebdac3f";
    for (owner, conversation, stays) in [
        (PROBE_OWNER, None, false),
        (PROBE_OWNER, Some(7), true),
        ("main", None, true),
    ] {
        let home = tempfile::tempdir().unwrap();
        let sessions = home.path().join("antigravity-cli").join("conversations");
        std::fs::create_dir_all(&sessions).unwrap();
        let saved = sessions.join(format!("{SESSION}.db"));
        let agents = std::sync::Mutex::new(Vec::new());
        let scripted: super::super::process::ScriptedAgent = {
            let saved = saved.clone();
            Arc::new(move |_launch: &ResolvedLaunch| {
                let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
                let saved = saved.clone();
                let agent = RawAgent::start(agent_end, move |_cx, method, _params| match method {
                    "initialize" => Ok(json!({"protocolVersion": 1, "agentCapabilities": {}})),
                    "session/new" => {
                        rusqlite::Connection::open(&saved)
                            .and_then(|saved| {
                                saved.execute_batch("CREATE TABLE steps (idx INTEGER PRIMARY KEY)")
                            })
                            .unwrap();
                        Ok(json!({
                            "sessionId": SESSION,
                            "configOptions": options(&BTreeMap::new()),
                        }))
                    }
                    _ => Ok(json!({})),
                });
                agents.lock().unwrap().push(agent);
                agent_client_protocol::DynConnectTo::<Client>::new(client_end)
            })
        };
        let mut launch = crate::driver::shell::testing::launch();
        launch.instance = AgentInstanceId::default_for(AgentType::Antigravity);
        launch.env_set.insert(
            "GEMINI_HOME".to_owned(),
            home.path().to_string_lossy().into_owned(),
        );
        let id = format!("conn-1636-{owner}-{conversation:?}");
        let connections = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
        let started = spawn_agent_connection(
            id.clone(),
            Some(home.path().to_string_lossy().into_owned()),
            None,
            launch,
            owner.to_owned(),
            EventEmitter::Noop,
            Arc::clone(&connections),
            None,
            BTreeMap::new(),
            None,
            TerminalShellRuntimeConfig::default(),
            SpawnSeed {
                scripted: Some(scripted),
                ..SpawnSeed::default()
            },
            None,
            crate::driver::shell::ORIGINAL_SEGMENT.to_owned(),
            None,
        )
        .await
        .unwrap();
        started.await.expect("the session opens");
        assert!(saved.exists());

        let connection = connections.lock().await.remove(&id).expect("it runs");
        connection.state.write().await.conversation_id = conversation;
        connection
            .cmd_tx
            .send(ConnectionCommand::Disconnect)
            .await
            .unwrap();
        // The last thing its thread lets go of.
        crate::driver::shell::testing::eventually("the connection is over", || {
            super::super::session_host::of(&id).is_none()
        })
        .await;
        assert_eq!(saved.exists(), stays, "{owner} {conversation:?}");
    }
}

/// Only a session shows what the other options become under a value that is
/// not the one a new session starts with; and an agent without
/// `session/options` is probed as ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_probe_opens_a_session_where_it_has_to() {
    for (capabilities, requested, expected) in [
        (
            json!({"sessionCapabilities": {"options": {}}}),
            saved(&[("model", "b")]),
            // Once for the probe, once for the session it turns out to need.
            vec!["initialize", "session/options", "session/options", "session/new"],
        ),
        (json!({}), BTreeMap::new(), vec!["initialize", "session/new"]),
    ] {
        let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
        let mut agent = RawAgent::start(agent_end, selector_agent(capabilities, false));
        let mut run = HandshakeRun::start_as(client_end, PROBE_OWNER, None, requested).await;
        selectors_ready(&mut run).await;
        assert_eq!(methods(&agent.so_far()), expected);
        disconnect(run).await;
    }
}

/// `configOptions` as they go out for the saved picks of the tests below.
fn initial_picks() -> Value {
    json!([
        {"configId": "model", "value": "b"},
        {"configId": "effort", "value": "high"},
        {"configId": "web", "type": "boolean", "value": true},
    ])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saved_options_open_the_session_and_are_not_set_again() {
    let picks = saved(&[("model", "b"), ("effort", "high"), ("web", "true")]);
    for (more, session_id, opens_with) in [
        (json!({}), None, "session/new"),
        (json!({"loadSession": true}), Some("s-old"), "session/load"),
        (json!({"resume": {}}), Some("s-old"), "session/resume"),
    ] {
        let mut capabilities = json!({"sessionCapabilities": {"options": {}}});
        if let Some(load) = more.get("loadSession") {
            capabilities["loadSession"] = load.clone();
        }
        if let Some(resume) = more.get("resume") {
            capabilities["sessionCapabilities"]["resume"] = resume.clone();
        }
        let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
        let mut agent = RawAgent::start(agent_end, selector_agent(capabilities, false));
        let mut run =
            HandshakeRun::start_as(client_end, "test-window", session_id, picks.clone()).await;
        selectors_ready(&mut run).await;
        let requests = agent.so_far();
        assert_eq!(methods(&requests), ["initialize", "session/options", opens_with]);
        assert_eq!(requests[2].1["configOptions"], initial_picks());
        // The fresh effort was model A's, and says nothing about B's.
        assert_eq!(
            selectors(&run).await,
            [
                selector("model", "b", Some("a")),
                selector("effort", "high", None),
                selector("web", "true", None),
            ]
        );
        {
            let state = run.state.read().await;
            assert_eq!(state.asserted_config_values, picks);
            // Its own picks, not the ones the session was opened with.
            assert_eq!(
                state.agent_chosen_config_values,
                saved(&[("model", "a"), ("effort", "medium"), ("web", "false")])
            );
        }
        disconnect(run).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saved_options_are_set_one_by_one_without_session_options() {
    let picks = saved(&[("model", "b"), ("effort", "high"), ("web", "true")]);
    let sets = ["session/set_config_option"; 3];
    for (capabilities, refuses, opening) in [
        (json!({}), false, vec!["initialize", "session/new"]),
        // Advertised, but this agent calls the saved options invalid: the
        // session opens all the same.
        (
            json!({"sessionCapabilities": {"options": {}}}),
            true,
            vec!["initialize", "session/options", "session/new", "session/new"],
        ),
    ] {
        let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
        let mut agent = RawAgent::start(agent_end, selector_agent(capabilities, refuses));
        let mut run =
            HandshakeRun::start_as(client_end, "test-window", None, picks.clone()).await;
        selectors_ready(&mut run).await;
        let requests = agent.so_far();
        assert_eq!(methods(&requests), [opening.as_slice(), &sets].concat());
        let opened = &requests[opening.len() - 1].1;
        assert!(opened.get("configOptions").is_none(), "{opened}");
        assert_eq!(run.state.read().await.asserted_config_values, picks);
        disconnect(run).await;
    }
}

#[test]
fn initial_options_leave_out_what_the_replay_has_to_judge() {
    let fresh: Vec<SessionConfigOption> =
        serde_json::from_value(options(&BTreeMap::new())).unwrap();
    let preferred = saved(&[
        ("model", "retired"),
        ("effort", "high"),
        ("unlisted", "x"),
        ("web", "false"),
    ]);
    let initial = initial_config_options(
        AgentType::OpenClaw,
        &["web".to_string()],
        &fresh,
        &preferred,
    );
    assert_eq!(
        initial,
        [(
            "effort".to_string(),
            json!({"configId": "effort", "value": "high"})
        )]
    );
}

/// The agent's own mark stands.
#[test]
fn a_fresh_value_never_replaces_the_agents_own_mark() {
    let mut raw = options(&BTreeMap::new());
    raw[0]["_meta"] = json!({"jetbrains": {"air": {"version": 1, "recommendedValue": "b"}}});
    let parsed: Vec<SessionConfigOption> = serde_json::from_value(raw).unwrap();
    let mut shown = map_session_config_options(&parsed);
    let own = shown[0].recommended_value.clone();
    assert_eq!(own.as_deref(), Some("b"));
    mark_recommended(&mut shown, &saved(&[("model", "a"), ("effort", "medium")]));
    assert_eq!(shown[0].recommended_value, own);
    assert_eq!(shown[1].recommended_value.as_deref(), Some("medium"));
}

// ---- session/set_title ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rename_reaches_an_agent_that_keeps_titles() {
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let capabilities = json!({"sessionCapabilities": {"title": {}}});
    let mut agent = RawAgent::start(agent_end, selector_agent(capabilities, false));
    let mut run = HandshakeRun::start(client_end).await;
    selectors_ready(&mut run).await;
    let titles = run.state.read().await.standard.titles.clone();
    titles
        .expect("the agent takes titles")
        .send("Renamed".to_string())
        .expect("the connection is running");
    let requests = agent.until("session/set_title").await;
    assert_eq!(
        requests.last().unwrap().1,
        json!({"sessionId": "s1", "title": "Renamed"})
    );
    disconnect(run).await;
}

// ---- failures ----

fn quota_error(resets_at: &str) -> agent_client_protocol::Error {
    agent_client_protocol::Error::new(-32003, "Quota exceeded")
        .data(json!({"poolId": "plan", "meterId": "five_hour", "resetsAt": resets_at}))
}

#[test]
fn a_rejection_is_classed_by_its_standard_code() {
    let launch = launch("standard-classify");
    let classify = |e: &agent_client_protocol::Error, launch: Option<&LaunchIdentity>| -> Failure {
        classify_rejection(crate::acp::dialect::dialect_for(AgentType::OpenClaw), e, launch)
    };
    for (code, class, retryable) in [
        (-32000, FailureClass::Auth, false),
        (-32003, FailureClass::UsageLimit, false),
        (-32004, FailureClass::Overloaded, true),
        (-32603, FailureClass::Other, false),
        (-32099, FailureClass::Other, false),
    ] {
        let failure = classify(&agent_client_protocol::Error::new(code, "No."), None);
        assert_eq!(failure.class, class, "{code}");
        assert_eq!(failure.retryable, retryable, "{code}");
        assert_eq!(failure.native_code, Some(code.to_string()));
        assert!(failure.message.contains("No."), "{failure:?}");
        // Whose limit it is, only the launch says.
        assert_eq!(failure.limit, None, "{code}");
    }

    let failure = classify(&quota_error("2099-01-01T00:00:00Z"), Some(&launch));
    assert_eq!(failure.message, "Quota exceeded");
    assert_eq!(
        failure.reset_at.map(|at| at.timestamp()),
        Some(4_070_908_800)
    );
    let limit = failure.limit.expect("the launch's credential");
    assert_eq!(Some(limit.credential_binding), launch.binding);
    assert_eq!(limit.provider, launch.provider);
    assert_eq!(limit.window_id.as_deref(), Some("five_hour"));
    assert!(matches!(limit.scope, LimitScope::Account));

    // Any other failure names no limit.
    let overloaded = agent_client_protocol::Error::new(-32004, "Overloaded");
    assert_eq!(classify(&overloaded, Some(&launch)).limit, None);
}

/// A prompt rejected for the quota: one record tells it, the credential is
/// spent until a turn succeeds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_quota_rejection_is_told_once_and_holds_until_a_turn_succeeds() {
    let launch = launch("standard-rejection");
    let mut lp = CustomLoop::start_with_results(
        AgentType::OpenClaw,
        vec![Vec::new(), vec![custom_text("back")]],
        vec![Err(quota_error("2099-01-01T00:00:00Z"))],
    )
    .await;
    {
        let mut state = lp.state.write().await;
        state.standard.launch = Some(launch.clone());
        state.turn_in_flight = true;
    }
    let spent = || is_spent(&launch);
    lp.cmd_tx.send(prompt_command("hello")).await.unwrap();
    lp.until("the turn end", |e| matches!(e, AcpEvent::TurnComplete { .. }))
        .await;
    let records: Vec<_> = lp
        .seen
        .iter()
        .filter_map(|event| match event {
            AcpEvent::SessionFailure { record } => Some(record),
            _ => None,
        })
        .collect();
    assert_eq!(records.len(), 1, "{:#?}", lp.seen);
    assert_eq!(records[0].category, "limit");
    assert_eq!(records[0].title, "Quota exceeded");
    assert_eq!(
        rejection_record_class(&records[0].id),
        Some((FailureClass::UsageLimit, "-32003".to_string()))
    );
    assert!(
        !lp.seen.iter().any(|e| matches!(e, AcpEvent::Error { .. })),
        "{:#?}",
        lp.seen
    );
    assert!(spent());

    lp.run_turn("again", "back").await;
    for _ in 0..200 {
        if !spent() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!spent());
    lp.shutdown().await;
}

#[test]
fn only_a_quota_or_an_overload_gets_a_record() {
    let record = |code: i32| {
        let e = agent_client_protocol::Error::new(code, "No.");
        let dialect = crate::acp::dialect::dialect_for(AgentType::OpenClaw);
        rejection_record(&e, &classify_rejection(dialect, &e, None), "s1", 7)
    };
    let overloaded = record(-32004).expect("a record");
    assert_eq!(overloaded.category, "service");
    assert_eq!(overloaded.actions, ["retry"]);
    assert_eq!(
        rejection_record_class(&overloaded.id),
        Some((FailureClass::Overloaded, "-32004".to_string()))
    );
    assert!(record(-32003).is_some());
    assert!(record(-32000).is_none());
    assert!(record(-32603).is_none());
    // A record of the agent's own.
    assert_eq!(rejection_record_class("turn-1:error"), None);
}

/// Signed out only where the agent also says when that is over.
#[tokio::test]
async fn an_auth_rejection_signs_out_an_agent_with_a_status() {
    let failure = Failure::new(FailureClass::Auth, "Authentication required");
    for (advertised, expected) in [(false, None), (true, Some(AuthState::SignedOut))] {
        let state = new_state(None);
        state.write().await.standard.capabilities.auth_status = advertised;
        note_rejection(AgentType::OpenClaw, &state, &EventEmitter::Noop, &failure).await;
        assert_eq!(state.read().await.standard.auth, expected);
    }
}

// ---- tokens ----

/// `token_usage` for one model call.
fn call(usage: Value, model: Option<&str>) -> Value {
    let mut update = json!({"sessionUpdate": "token_usage", "usage": usage});
    if let Some(model) = model {
        update["model"] = json!(model);
    }
    update
}

/// `usage_update` with the session's running total.
fn running(total: Value) -> Value {
    json!({"sessionUpdate": "usage_update", "used": 10, "size": 100, "cumulativeUsage": total})
}

/// A `usage` of `input` and `output` tokens.
fn plain(input: u64, output: u64) -> Value {
    json!({"totalTokens": input + output, "inputTokens": input, "outputTokens": output})
}

/// The total each turn spent, given what arrives in it.
fn spent(ledger: &mut TokenLedger, updates: Vec<Value>) -> Option<u64> {
    ledger.start_turn();
    for update in updates {
        ledger.observe(&async_task_notif(update));
    }
    ledger.finish_turn().map(|(usage, _)| usage.total_tokens)
}

#[test]
fn a_turns_calls_add_up_without_the_cached_input() {
    let mut ledger = TokenLedger::new(true);
    ledger.start_turn();
    let first = json!({"totalTokens": 120, "inputTokens": 100, "outputTokens": 20,
                       "cachedReadTokens": 60, "cachedWriteTokens": 10, "thoughtTokens": 5});
    assert!(ledger.observe(&async_task_notif(call(first, Some("m-1")))));
    assert!(ledger.observe(&async_task_notif(call(plain(40, 10), Some("m-1")))));
    let (usage, model) = ledger.finish_turn().expect("two calls");
    assert_eq!(
        (usage.total_tokens, usage.input_tokens, usage.output_tokens),
        (170, 70, 30)
    );
    assert_eq!(usage.cached_read_tokens, Some(60));
    assert_eq!(usage.cached_write_tokens, Some(10));
    assert_eq!(usage.thought_tokens, Some(5));
    assert_eq!(model.as_deref(), Some("m-1"));

    // Two models: no one of them spent it.
    ledger.start_turn();
    ledger.observe(&async_task_notif(call(plain(1, 1), Some("m-1"))));
    ledger.observe(&async_task_notif(call(plain(1, 1), Some("m-2"))));
    assert_eq!(ledger.finish_turn().expect("two calls").1, None);

    // Nothing reported, nothing recorded; nor anything between turns.
    assert_eq!(spent(&mut ledger, Vec::new()), None);
    ledger.observe(&async_task_notif(call(plain(9, 9), None)));
    assert_eq!(spent(&mut ledger, Vec::new()), None);

    // Other updates are not this ledger's to take.
    assert!(!ledger.observe(&async_task_notif(running(plain(1, 1)))));
    assert!(!ledger.observe(&async_task_notif(json!({"sessionUpdate": "plan"}))));
}

#[test]
fn the_running_total_is_preferred_to_the_calls() {
    let mut ledger = TokenLedger::new(true);
    // It has a subagent's calls, which came as no `token_usage`.
    let turn = vec![call(plain(90, 10), None), running(plain(130, 20))];
    assert_eq!(spent(&mut ledger, turn), Some(150));
    // It lags: the calls stand in, and are not counted again later.
    assert_eq!(spent(&mut ledger, vec![call(plain(45, 5), None)]), Some(50));
    let caught_up = vec![call(plain(55, 5), None), running(plain(235, 25))];
    assert_eq!(spent(&mut ledger, caught_up), Some(60));
    // Taken back.
    assert_eq!(spent(&mut ledger, vec![running(Value::Null)]), None);
}

#[test]
fn a_running_total_needs_something_to_compare_with() {
    // A resumed session: its first total is not this turn's.
    let mut ledger = TokenLedger::new(false);
    assert_eq!(spent(&mut ledger, vec![running(plain(900, 100))]), None);
    assert_eq!(spent(&mut ledger, vec![running(plain(990, 110))]), Some(100));
    // It started over.
    assert_eq!(spent(&mut ledger, vec![running(plain(30, 10))]), None);
    assert_eq!(spent(&mut ledger, vec![running(plain(50, 20))]), Some(30));

    let mut ledger = TokenLedger::new(false);
    let turn = vec![running(plain(900, 100)), call(plain(7, 3), None)];
    assert_eq!(spent(&mut ledger, turn), Some(10));
}

/// A process starts at zero, also one that resumes a session.
#[test]
fn the_total_of_a_process_counts_by_what_it_grew() {
    let spent = |ledger: &mut TokenLedger, total: Option<Value>| {
        let usage = total.map(|total| serde_json::from_value(total).unwrap());
        ledger.start_turn();
        ledger.observe_process_total(usage.as_ref());
        ledger.finish_turn().map(|(usage, _)| usage.total_tokens)
    };
    for fresh in [true, false] {
        let mut ledger = TokenLedger::new(fresh);
        assert_eq!(spent(&mut ledger, Some(plain(10, 5))), Some(15));
        assert_eq!(spent(&mut ledger, Some(plain(30, 15))), Some(30));
        // A turn without a model call.
        assert_eq!(spent(&mut ledger, Some(plain(30, 15))), None);
        // One that ended without its answer counts with the next.
        assert_eq!(spent(&mut ledger, None), None);
        assert_eq!(spent(&mut ledger, Some(plain(60, 30))), Some(45));
        // That answer, read now.
        assert_eq!(spent(&mut ledger, Some(plain(40, 20))), None);
        assert_eq!(spent(&mut ledger, Some(plain(70, 35))), Some(15));
    }
}

/// The updates outrank the response's `usage`, which a turn without any falls
/// back to.
#[tokio::test]
async fn a_turn_records_its_token_updates_else_the_responses_usage() {
    let home = tempfile::tempdir().unwrap();
    let home_str = home.path().to_string_lossy().into_owned();
    temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
        let usage = json!({"totalTokens": 120, "inputTokens": 100, "outputTokens": 20,
                           "cachedReadTokens": 60});
        let response = |input, output| Some(serde_json::from_value(plain(input, output)).unwrap());
        let mut lp = CustomLoop::start_with_usages(
            AgentType::custom(IDLE_PROBE_AGENT).unwrap(),
            vec![
                vec![custom_update(call(usage, Some("m-1"))), custom_text("first")],
                vec![custom_text("second")],
            ],
            vec![response(1000, 1000), response(30, 3)],
        )
        .await;
        lp.run_turn("one", "first").await;
        lp.run_turn("two", "second").await;
        let turns = recorded_custom_turns().await;
        let counted = |turn: usize| {
            let usage = turns[turn].usage.as_ref().expect("a usage");
            (usage.input_tokens, usage.output_tokens, usage.cache_read_input_tokens)
        };
        assert_eq!(counted(1), (40, 20, 60));
        assert_eq!(turns[1].model.as_deref(), Some("m-1"));
        assert_eq!(counted(3), (30, 3, 0));
        lp.shutdown().await;
    })
    .await;
}

// ---- prompt_suggestions_update ----

fn suggestions(prompts: Value) -> Value {
    json!({"sessionUpdate": "prompt_suggestions_update", "suggestions": prompts})
}

#[test]
fn the_first_suggestion_with_text_is_offered() {
    let read = |update| prompt_suggestion(&async_task_notif(update));
    let image = json!({"prompt": [{"type": "image", "data": "", "mimeType": "image/png"}]});
    assert_eq!(
        read(suggestions(json!([
            image,
            {"prompt": [{"type": "text", "text": " Run the "}, {"type": "text", "text": "tests "}]},
            {"prompt": [{"type": "text", "text": "Commit"}]},
        ]))),
        Some(Some("Run the tests".to_string()))
    );
    assert_eq!(read(suggestions(json!([]))), Some(None));
    assert_eq!(read(suggestions(json!([image]))), Some(None));
    assert_eq!(read(json!({"sessionUpdate": "plan"})), None);
}

/// Between turns and inside one alike; an empty list withdraws it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_suggestion_reaches_the_composer_and_an_empty_list_clears_it() {
    let run_tests = json!([{"prompt": [{"type": "text", "text": "Run the tests"}]}]);
    let commit = json!([{"prompt": [{"type": "text", "text": "Commit"}]}]);
    let mut lp = CustomLoop::start_for(
        AgentType::OpenClaw,
        vec![vec![custom_update(suggestions(commit)), custom_text("done")]],
    )
    .await;
    let suggested = |event: &AcpEvent| matches!(event, AcpEvent::PromptSuggestion { .. });

    lp.agent_sends(vec![custom_update(suggestions(run_tests))]);
    lp.until("the suggestion", suggested).await;
    assert_eq!(
        lp.state.read().await.prompt_suggestion.as_deref(),
        Some("Run the tests")
    );
    lp.agent_sends(vec![custom_update(suggestions(json!([])))]);
    lp.until("its withdrawal", suggested).await;
    assert_eq!(lp.state.read().await.prompt_suggestion, None);

    lp.run_turn("go on", "done").await;
    assert!(
        lp.seen.iter().any(|event| matches!(
            event,
            AcpEvent::PromptSuggestion { text: Some(text) } if text == "Commit"
        )),
        "{:#?}",
        lp.seen
    );
    lp.shutdown().await;
}
