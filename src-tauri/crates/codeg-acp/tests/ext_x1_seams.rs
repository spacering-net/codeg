//! Extension launch seams that only the manager's real spawn path reaches
//! (extensions plan §7.2, §11.10 "会话启动"; stream X1).
//!
//! `ext_bridge::install` succeeds once per process and the crate's unit test
//! binary never installs one, so these tests live in their own binary: it
//! installs a bridge whose hooks are a programmable `FakeHooks`, once, and
//! the tests take turns (`SERIAL`) because they share it. They count hook
//! calls before and after, never in absolute terms.
//!
//! The agent launched is a custom agent that is not registered: the launch
//! fails in `build_agent`, before any process exists — after the point where
//! `session.open.before` runs — so nothing is started on this machine.

#![cfg(feature = "test-utils")]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use codeg_acp::acp::ext_bridge::{self, ExtensionBridge};
use codeg_acp::acp::ext_launch::LaunchPurpose;
use codeg_acp::acp::manager::ConnectionManager;
use codeg_acp::models::agent::AgentType;
use codeg_acp::web::event_bridge::EventEmitter;
use codeg_extension::capability::HookEvent;
use codeg_extension::hooks::ExtensionHooks;
use codeg_extension::testing::FakeHooks;
use codeg_protocol::agent::{AgentInstanceId, CredentialBinding, ResolvedLaunch};

/// The tests share one installed bridge.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The hooks behind this binary's bridge, installed on first use.
fn hooks() -> &'static Arc<FakeHooks> {
    static HOOKS: OnceLock<Arc<FakeHooks>> = OnceLock::new();
    HOOKS.get_or_init(|| {
        let hooks = FakeHooks::new();
        let installed = ext_bridge::install(ExtensionBridge {
            hooks: hooks.clone() as Arc<dyn ExtensionHooks>,
            ..ExtensionBridge::noop()
        });
        assert!(installed.is_ok(), "the only install in this binary");
        hooks
    })
}

fn session_opens() -> usize {
    hooks().call_count(HookEvent::SessionOpenBefore)
}

/// A custom agent nobody registered: `build_agent` refuses it before any
/// process starts.
fn unregistered_agent() -> AgentType {
    AgentType::custom("x1-unregistered-agent").expect("a valid custom agent id")
}

/// `agent`'s default instance and a launch of it with `env` set: no process
/// is started for it here (see [`unregistered_agent`]).
fn launch_of(
    agent: AgentType,
    env: BTreeMap<String, String>,
) -> (AgentInstanceId, ResolvedLaunch) {
    let instance = AgentInstanceId::default_for(agent);
    let launch = ResolvedLaunch {
        instance: instance.clone(),
        program: PathBuf::new(),
        args: Vec::new(),
        env_set: env,
        env_remove: Vec::new(),
        home: BTreeMap::new(),
        credential_binding: CredentialBinding::new("x1"),
        provider_binding: None,
    };
    (instance, launch)
}

#[tokio::test]
async fn ext_launch_session_hook_runs_once_per_real_launch_not_on_reuse() {
    let _serial = SERIAL.lock().await;
    let hooks = hooks();
    hooks.set_enabled(true);
    let manager = ConnectionManager::new();
    let agent = unregistered_agent();
    let working_dir = "/work/x1-reuse".to_string();

    // A live connection already serves session `sid-1` here: reused, no hook.
    manager
        .insert_test_connection(
            "conn-live",
            agent,
            Some(PathBuf::from(&working_dir)),
            EventEmitter::Noop,
        )
        .await;
    let state = manager
        .get_state("conn-live")
        .await
        .expect("the live connection");
    state.write().await.external_id = Some("sid-1".to_string());
    let before = session_opens();
    let (instance, launch) = launch_of(agent, BTreeMap::new());
    let reused = manager
        .spawn_agent_with_outcome(
            LaunchPurpose::Session,
            instance,
            Some(working_dir.clone()),
            Some("sid-1".to_string()),
            launch,
            "main".to_string(),
            EventEmitter::Noop,
            None,
            BTreeMap::new(),
        )
        .await
        .expect("the live connection is reused");
    assert!(reused.reused);
    assert_eq!(reused.connection_id, "conn-live");
    assert_eq!(session_opens(), before, "a reused connection asks nobody");

    // A new session and a resume that has to launch: exactly one call each,
    // before the agent is built (which fails here, with no process).
    for session_id in [None, Some("sid-2".to_string())] {
        let before = session_opens();
        let (instance, launch) = launch_of(agent, BTreeMap::new());
        let launched = manager
            .spawn_agent(
                LaunchPurpose::Session,
                instance,
                Some(working_dir.clone()),
                session_id,
                launch,
                "main".to_string(),
                EventEmitter::Noop,
                None,
                BTreeMap::new(),
            )
            .await;
        assert!(launched.is_err(), "the unregistered agent is never started");
        assert_eq!(session_opens(), before + 1);
    }
}

#[tokio::test]
async fn ext_launch_probe_and_one_shot_never_run_session_hooks() {
    let _serial = SERIAL.lock().await;
    let hooks = hooks();
    hooks.set_enabled(true);
    let manager = ConnectionManager::new();
    let agent = unregistered_agent();
    let before = session_opens();

    // The settings probe (`probe_agent_options` spawns with `Probe`).
    let (_, launch) = launch_of(agent, BTreeMap::new());
    let probed = manager
        .probe_agent_options(None, launch, BTreeMap::new())
        .await;
    assert!(probed.is_err());

    // A one-shot launch (`one_shot::run` spawns with `OneShot`).
    let (instance, launch) = launch_of(agent, BTreeMap::new());
    let one_shot = manager
        .spawn_agent(
            LaunchPurpose::OneShot,
            instance,
            None,
            None,
            launch,
            codeg_acp::acp::one_shot::OWNER_LABEL.to_string(),
            EventEmitter::Noop,
            None,
            BTreeMap::new(),
        )
        .await;
    assert!(one_shot.is_err());

    assert_eq!(session_opens(), before);
}

#[tokio::test]
async fn ext_launch_settings_probe_and_fingerprint_never_trigger_hooks() {
    // `build_session_runtime_env` takes a database and is pure computation
    // (no spawn, no hook call in it); the two callers that do not start a
    // session — the settings probe and the staleness fingerprint — are
    // checked here: neither asks the extensions.
    let _serial = SERIAL.lock().await;
    let hooks = hooks();
    hooks.set_enabled(true);
    let before = session_opens();
    let env = BTreeMap::from([("X1_FINGERPRINT".to_string(), "1".to_string())]);
    let first = codeg_acp::commands::acp::fingerprint_config(AgentType::OpenClaw, &env);
    let second = codeg_acp::commands::acp::fingerprint_config(AgentType::OpenClaw, &env);
    assert_eq!(first, second);
    let (_, launch) = launch_of(unregistered_agent(), env);
    let probed = ConnectionManager::new()
        .probe_agent_options(None, launch, BTreeMap::new())
        .await;
    assert!(probed.is_err());
    assert_eq!(session_opens(), before);
}
