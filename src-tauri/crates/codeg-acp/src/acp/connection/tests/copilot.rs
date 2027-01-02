//! GitHub Copilot tests: what 1.0.129 sent in recorded sessions, through the
//! loop.

use codeg_protocol::agent::{AgentEvent, AgentInstanceId, Item, ItemBody, ItemId};

use super::*;
use crate::acp::custom_registry::{
    hydrate, hydrate_test_guard, CustomAgentDef, CustomAgentSpec, CustomDistributionKind, NpxSpec,
};
use crate::acp::provider_binding::LaunchProvider;
use crate::acp::types::{BackgroundOutstandingTask, BackgroundSettledInfo, BackgroundTaskKind};

fn recording(case: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/recordings/copilot/1.0.129")
        .join(case)
}

/// The updates and session events Copilot sent in the recorded session `case`
/// (`tests/recordings/copilot`), but for its catalogs and titles.
fn recorded(case: &str) -> Vec<GrokFrame> {
    let wire = std::fs::read_to_string(recording(case).join("wire.ndjson"));
    prompted(&wire.expect("the recording"))
}

/// [`recorded`], from the first prompt of `wire` on.
fn prompted(wire: &str) -> Vec<GrokFrame> {
    let mut frames = Vec::new();
    let records = wire
        .lines()
        .map(|record| serde_json::from_str::<serde_json::Value>(record).expect("a record"));
    for record in records.skip_while(|record| record["line"]["method"] != "session/prompt") {
        let frame = &record["line"];
        let method = match frame["method"].as_str() {
            Some("session/update") => "session/update",
            Some("github.com/copilot/sessionEvent") => "github.com/copilot/sessionEvent",
            _ => continue,
        };
        let mut params = frame["params"].clone();
        if matches!(
            params["update"]["sessionUpdate"].as_str(),
            Some("available_commands_update" | "config_option_update" | "session_info_update")
        ) {
            continue;
        }
        params["sessionId"] = "s1".into();
        frames.push((method, params));
    }
    frames
}

/// Take the frames up to the end of the next reply off `frames`.
fn next_reply(frames: &mut Vec<GrokFrame>) -> Vec<GrokFrame> {
    let end = frames
        .iter()
        .position(|(_, params)| params["type"] == "assistant.idle")
        .expect("a reply ends");
    let rest = frames.split_off(end + 1);
    std::mem::replace(frames, rest)
}

/// A Copilot connection that streams the next of `turns` for each prompt, and
/// answers it when the test says so, if ever.
async fn copilot(turns: Vec<Vec<GrokFrame>>) -> CustomLoop {
    let copilot = CustomLoop::start_for(AgentType::Copilot, turns).await;
    copilot.state.write().await.external_id = Some("s1".to_string());
    copilot
}

async fn ask(copilot: &CustomLoop, text: &str) {
    copilot.state.write().await.turn_in_flight = true;
    copilot
        .cmd_tx
        .send(prompt_command(text))
        .await
        .expect("the loop is running");
}

async fn until_turn_end(copilot: &mut CustomLoop) -> usize {
    copilot
        .until("a turn's end", |e| {
            matches!(e, AcpEvent::TurnComplete { .. })
        })
        .await
}

/// Everything the agent sends outside a prompt, read to its end.
async fn goes_on_with(copilot: &mut CustomLoop, mut frames: Vec<GrokFrame>) {
    frames.push(grok_barrier());
    copilot.agent_sends(frames);
    copilot.until_barrier().await;
}

/// Each turn's end: who opened it, its stop reason, and whether sub-agents
/// were still at work.
fn ends(seen: &[AcpEvent]) -> Vec<(TurnCompletionOrigin, &str, bool)> {
    seen.iter()
        .filter_map(|e| match e {
            AcpEvent::TurnComplete {
                origin,
                stop_reason,
                agents_at_work,
                ..
            } => Some((*origin, stop_reason.as_str(), *agents_at_work)),
            _ => None,
        })
        .collect()
}

fn replies(seen: &[AcpEvent]) -> Vec<&str> {
    seen.iter()
        .filter_map(|e| match e {
            AcpEvent::ContentDelta { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// The calls on screen, with their titles.
fn calls(seen: &[AcpEvent]) -> Vec<(&str, &str)> {
    seen.iter()
        .filter_map(|e| match e {
            AcpEvent::ToolCall {
                tool_call_id,
                title,
                ..
            } => Some((tool_call_id.as_str(), title.as_str())),
            _ => None,
        })
        .collect()
}

/// What each report on the background work says still runs, and has settled.
fn background(seen: &[AcpEvent]) -> Vec<(&[BackgroundOutstandingTask], &[BackgroundSettledInfo])> {
    seen.iter()
        .filter_map(|e| match e {
            AcpEvent::BackgroundActivity {
                outstanding,
                outstanding_tasks,
                settled,
                ..
            } => {
                assert_eq!(*outstanding as usize, outstanding_tasks.len());
                Some((outstanding_tasks.as_slice(), settled.as_slice()))
            }
            _ => None,
        })
        .collect()
}

/// The replies and the calls among `items` of `session`: the id of each less
/// what all of them start with, what it is under, and, with `by_turn`, which
/// of the turns it is in.
fn shown(items: &[Item], session: &str, by_turn: bool) -> Vec<(String, Option<String>, usize)> {
    let start = format!("s0:copilot:{session}:");
    let name = |id: &ItemId| {
        let name = id.as_str().strip_prefix(&start);
        name.unwrap_or_else(|| panic!("{id} is not of {start}")).to_string()
    };
    let mut turns = Vec::new();
    let mut shown: Vec<_> = items
        .iter()
        .filter(|item| {
            let body = &item.body;
            matches!(body, ItemBody::AssistantText { .. } | ItemBody::ToolCall(_))
        })
        .map(|item| {
            if by_turn && !turns.contains(&item.turn_id) {
                turns.push(item.turn_id.clone());
            }
            let parent = item.parent_id.as_ref().map(name);
            (name(&item.id), parent, turns.len())
        })
        .collect();
    shown.sort();
    shown
}

/// Every recorded session, through the loop and from the log Copilot left of
/// it: a reply and a call have one id and one place. Without session events
/// the wire doesn't say what turn a frame is of.
#[tokio::test]
async fn a_session_has_the_same_items_live_and_in_the_history() {
    use crate::acp::mirror::Mirror;
    use crate::parsers::copilot::CopilotParser;
    use crate::parsers::AgentParser as _;
    for case in [
        "background-agent",
        "background-cancel",
        "background-detached",
        "background-prompt",
        "background-shell",
        "background-steer",
        "provider-anthropic",
        "provider-chat",
        "provider-responses",
        "second-prompt",
        "steering",
    ] {
        let mut frames = recorded(case);
        let by_turn = case.starts_with("background-");
        let turn = if by_turn {
            next_reply(&mut frames)
        } else {
            // What the session said in a second process comes behind.
            let loaded = std::fs::read_to_string(recording(case).join("wire.load.ndjson"));
            frames.extend(prompted(&loaded.unwrap_or_default()));
            std::mem::take(&mut frames)
        };
        let mut copilot = copilot(vec![turn]).await;
        let (_commands, rx) = mpsc::channel::<ConnectionCommand>(1);
        let shell = ConnectionShell::new("conn", rx);
        let mut launch = crate::driver::shell::testing::launch();
        launch.instance = AgentInstanceId::default_for(AgentType::Copilot);
        let publisher = shell.publisher(&EventEmitter::Noop);
        copilot.state.write().await.mirror = Some(Mirror::new(publisher, launch, "s0", None));
        let started = AcpEvent::SessionStarted {
            session_id: "s1".to_string(),
        };
        emit_with_state(&copilot.state, &EventEmitter::Noop, started).await;
        if !by_turn {
            copilot.respond.notify_one();
        }
        ask(&copilot, "go").await;
        until_turn_end(&mut copilot).await;
        goes_on_with(&mut copilot, frames).await;
        let live: Vec<Item> = shell.read_transcript(|it| it.items().cloned().collect());
        copilot.shutdown().await;

        let sessions = recording(case).join("transcript");
        let mut logs = std::fs::read_dir(&sessions).expect("the logs");
        let session = logs.next().expect("a log").expect("its folder").file_name();
        let session = session.to_string_lossy().into_owned();
        let logged: Vec<Item> = CopilotParser::with_base_dir(sessions)
            .read_events(&session, "s0")
            .expect("the history")
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => Some(item),
                _ => None,
            })
            .collect();
        let logged = shown(&logged, &session, by_turn);
        assert!(!logged.is_empty(), "{case}");
        assert_eq!(shown(&live, "s1", by_turn), logged, "{case}");
    }
}

/// Copilot answers the prompt that left a command running only once that is
/// over. The turn ends with the reply, the command is what the conversation
/// waits for, and what Copilot does about it is a turn of its own.
#[tokio::test]
async fn a_turn_ends_with_its_reply_while_a_command_runs() {
    let mut frames = recorded("background-shell");
    let mut copilot = copilot(vec![next_reply(&mut frames)]).await;
    ask(&copilot, "run it").await;
    until_turn_end(&mut copilot).await;
    assert_eq!(
        ends(&copilot.seen),
        [(TurnCompletionOrigin::Prompt, "end_turn", false)]
    );
    let reports = background(&copilot.seen);
    assert_eq!(reports.len(), 1, "{reports:?}");
    let (running, settled) = reports[0];
    assert_eq!(running.len(), 1, "{running:?}");
    assert_eq!(running[0].kind, BackgroundTaskKind::Shell);
    assert_eq!(running[0].tool_use_id.as_deref(), Some("call_1"));
    assert_eq!(running[0].description.as_deref(), Some("wait"));
    assert!(settled.is_empty(), "{settled:?}");
    assert_eq!(copilot.state.read().await.background_outstanding, 1);
    let task_id = running[0].task_id.clone();

    goes_on_with(&mut copilot, frames).await;
    let seen = &copilot.seen;
    assert_eq!(
        ends(seen),
        [
            (TurnCompletionOrigin::Prompt, "end_turn", false),
            (TurnCompletionOrigin::AgentInitiated, "end_turn", false),
        ]
    );
    assert_eq!(replies(seen), ["ran it", "ran it"]);
    assert_eq!(
        calls(seen),
        [
            ("call_1", "sleep 7; echo woke"),
            ("de179b80-9bb7-4c1d-b0a3-4bed8a807cc1", "BashOutput"),
        ]
    );
    let exit_code = seen.iter().find_map(|e| match e {
        AcpEvent::ToolCallUpdate {
            meta: Some(meta), ..
        } => meta.get("codeg.exitCode").cloned(),
        _ => None,
    });
    assert_eq!(exit_code, Some(serde_json::json!(0)));
    let reports = background(seen);
    assert_eq!(reports.len(), 2, "{reports:?}");
    let (running, settled) = reports[1];
    assert!(running.is_empty(), "{running:?}");
    assert_eq!(
        settled,
        [BackgroundSettledInfo {
            task_id,
            status: "completed".to_string(),
            summary: None,
            tool_use_id: Some("call_1".to_string()),
            result: None,
            interim: false,
        }]
    );
    copilot.shutdown().await;
}

/// A sub-agent in the background: its launch is an Agent card that says so,
/// what it does after the turn stays out of the conversation, and its report
/// settles the card.
#[tokio::test]
async fn a_sub_agent_goes_on_behind_the_turn_that_launched_it() {
    const AGENT: &str = "f0e5baa2-ca10-40a8-92e0-4cb0547b3341";
    let mut frames = recorded("background-agent");
    let mut copilot = copilot(vec![next_reply(&mut frames)]).await;
    ask(&copilot, "have it looked at").await;
    until_turn_end(&mut copilot).await;
    assert_eq!(
        ends(&copilot.seen),
        [(TurnCompletionOrigin::Prompt, "end_turn", true)]
    );
    assert_eq!(calls(&copilot.seen), [("call_1", "agent")]);
    let shown = copilot.seen.iter().find_map(|e| match e {
        AcpEvent::ToolCallUpdate {
            raw_output: Some(output),
            ..
        } => Some(output.as_str()),
        _ => None,
    });
    let marker = crate::parsers::claude::background_task_marker(AGENT, None, None, None, false);
    assert_eq!(shown, Some(marker.as_str()));

    goes_on_with(&mut copilot, frames).await;
    let seen = &copilot.seen;
    assert_eq!(
        ends(seen),
        [
            (TurnCompletionOrigin::Prompt, "end_turn", true),
            (TurnCompletionOrigin::AgentInitiated, "end_turn", false),
        ]
    );
    assert_eq!(replies(seen), ["ran it", "ran it"]);
    assert_eq!(
        calls(seen),
        [
            ("call_1", "agent"),
            ("ea350ee3-4bb1-4553-9900-a29638c23730", "read_agent"),
        ]
    );
    let reports = background(seen);
    let (running, settled) = *reports.last().expect("a report");
    assert!(running.is_empty(), "{running:?}");
    assert_eq!(
        settled,
        [BackgroundSettledInfo {
            task_id: AGENT.to_string(),
            status: "completed".to_string(),
            summary: None,
            tool_use_id: Some("call_1".to_string()),
            result: Some("ran it".to_string()),
            interim: false,
        }]
    );
    copilot.shutdown().await;
}

/// The launch of the sub-agent of `background-agent`, and all the sub-agent
/// did.
fn a_sub_agents_work() -> Vec<GrokFrame> {
    let frames = recorded("background-agent");
    let launch = frames
        .iter()
        .find(|(_, params)| params["update"]["toolCallId"] == "call_1")
        .cloned();
    let mut work = vec![launch.expect("the launch")];
    work.extend(frames.into_iter().filter(|(_, params)| {
        let of = &params["update"]["_meta"]["github.com/copilot"]["agentId"];
        of.is_string() || params["agentId"].is_string()
    }));
    work
}

/// While the turn that launched it runs, what a sub-agent does is in the card
/// of its launch.
#[tokio::test]
async fn a_sub_agents_work_is_in_the_card_of_its_launch() {
    let mut copilot = copilot(vec![a_sub_agents_work()]).await;
    copilot.respond.notify_one();
    ask(&copilot, "have it looked at").await;
    until_turn_end(&mut copilot).await;
    let seen = &copilot.seen;
    assert_eq!(calls(seen).len(), 2, "{seen:#?}");
    let parents: Vec<Option<&str>> = seen
        .iter()
        .filter_map(|e| match e {
            AcpEvent::ToolCall {
                tool_call_id, meta, ..
            } if tool_call_id != "call_1" => {
                let parent = meta.as_ref()?.get(PARENT_TOOL_CALL_META_KEY)?;
                Some(parent.as_str())
            }
            AcpEvent::ContentDelta {
                parent_tool_use_id, ..
            } => Some(parent_tool_use_id.as_deref()),
            _ => None,
        })
        .collect();
    assert_eq!(parents, [Some("call_1"), Some("call_1")]);
    copilot.shutdown().await;
}

/// A call that is in the card when the turn ends gets its result there. What
/// the sub-agent says after the turn is in no card.
#[tokio::test]
async fn a_call_in_the_card_gets_its_result_after_the_turn() {
    let mut turn = a_sub_agents_work();
    let call = turn
        .iter()
        .position(|(_, params)| params["update"]["toolCallId"] == "call_3")
        .expect("the sub-agent's call");
    let later = turn.split_off(call + 1);
    let mut copilot = copilot(vec![turn]).await;
    copilot.respond.notify_one();
    ask(&copilot, "have it looked at").await;
    until_turn_end(&mut copilot).await;
    goes_on_with(&mut copilot, later).await;
    let seen = &copilot.seen;
    let ended: Vec<Option<&str>> = seen
        .iter()
        .filter_map(|e| match e {
            AcpEvent::ToolCallUpdate {
                tool_call_id,
                status: Some(status),
                meta: Some(meta),
                ..
            } if tool_call_id == "call_3" => {
                assert_eq!(status, "completed");
                Some(meta.get(PARENT_TOOL_CALL_META_KEY)?.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(ended, [Some("call_1")], "{seen:#?}");
    assert!(replies(seen).is_empty(), "{seen:#?}");
    copilot.shutdown().await;
}

/// A prompt sent while a command still runs is a turn like any other: the
/// answer to the one before, which comes now, is not its end, and neither is
/// what the command leads to later a part of it.
#[tokio::test]
async fn a_prompt_while_a_command_runs_is_a_turn_of_its_own() {
    let mut frames = recorded("background-prompt");
    let turns = vec![next_reply(&mut frames), next_reply(&mut frames)];
    let mut copilot = copilot(turns).await;
    ask(&copilot, "run it").await;
    until_turn_end(&mut copilot).await;

    copilot.respond.notify_one();
    ask(&copilot, "and now this").await;
    until_turn_end(&mut copilot).await;
    assert_eq!(replies(&copilot.seen), ["ran it", "next prompt"]);
    assert_eq!(copilot.state.read().await.background_outstanding, 1);

    goes_on_with(&mut copilot, frames).await;
    let seen = &copilot.seen;
    assert_eq!(
        ends(seen),
        [
            (TurnCompletionOrigin::Prompt, "end_turn", false),
            (TurnCompletionOrigin::Prompt, "end_turn", false),
            (TurnCompletionOrigin::AgentInitiated, "end_turn", false),
        ]
    );
    assert_eq!(replies(seen), ["ran it", "next prompt", "ran it"]);
    assert_eq!(copilot.state.read().await.background_outstanding, 0);
    copilot.shutdown().await;
}

/// With nothing left running the answer to the prompt is right behind the
/// reply, and it says how the turn ended. A turn whose answer stays out ends
/// all the same.
#[tokio::test]
async fn the_answer_to_the_prompt_ends_a_turn_that_left_nothing_running() {
    use agent_client_protocol::schema::v1::PromptResponse;
    for (answers, stop_reason) in [(true, "refusal"), (false, "end_turn")] {
        let turn = recorded("background-detached");
        let answer = PromptResponse::new(StopReason::Refusal);
        let mut copilot =
            CustomLoop::start_with_responses(AgentType::Copilot, vec![turn], vec![answer]).await;
        copilot.state.write().await.external_id = Some("s1".to_string());
        if answers {
            copilot.respond.notify_one();
        }
        ask(&copilot, "run it").await;
        until_turn_end(&mut copilot).await;
        let seen = &copilot.seen;
        assert_eq!(
            ends(seen),
            [(TurnCompletionOrigin::Prompt, stop_reason, false)]
        );
        assert!(background(seen).is_empty(), "a detached command: {seen:#?}");
        copilot.shutdown().await;
    }
}

/// What the sub-agent of `background-agent` asks, 74 ms after the reply that
/// launched it was over.
fn sub_agent_asks() -> GrokFrame {
    (
        PERMISSION_REQUEST_FRAME,
        serde_json::json!({
            "sessionId": "s1",
            "toolCall": {
                "toolCallId": "call_3",
                "title": "sleep 6 && echo sub",
                "kind": "execute",
                "status": "pending",
                "rawInput": {"command": "sleep 6 && echo sub"},
            },
            "options": [
                {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
                {"optionId": "reject_once", "name": "Deny", "kind": "reject_once"},
            ],
        }),
    )
}

/// The request behind the permission card that comes up next.
async fn next_card(copilot: &mut CustomLoop) -> String {
    let card = copilot
        .until("the permission card", |e| {
            matches!(e, AcpEvent::PermissionRequest { .. })
        })
        .await;
    match &copilot.seen[card] {
        AcpEvent::PermissionRequest { request_id, .. } => request_id.clone(),
        _ => unreachable!("matched above"),
    }
}

/// Allow `request_id`, as a user does.
async fn allow(copilot: &CustomLoop, request_id: &str) {
    let (reply, settled) = oneshot::channel();
    copilot
        .cmd_tx
        .send(ConnectionCommand::RespondPermission {
            request_id: request_id.to_string(),
            option_id: "allow_once".to_string(),
            origin: PermissionAnswerOrigin::User,
            reply,
        })
        .await
        .expect("the loop is running");
    assert!(settled.await.is_ok());
}

/// Each permission request that is over, with the option chosen.
fn answers(seen: &[AcpEvent]) -> Vec<(&str, Option<&str>)> {
    seen.iter()
        .filter_map(|e| match e {
            AcpEvent::PermissionResolved {
                request_id,
                option_id,
                ..
            } => Some((request_id.as_str(), option_id.as_deref())),
            _ => None,
        })
        .collect()
}

/// A turn with a permission request in it stays open until the user has
/// answered.
#[tokio::test]
async fn a_turn_stays_open_while_a_permission_request_waits() {
    let home = tempfile::tempdir().unwrap();
    let home_str = home.path().to_string_lossy().into_owned();
    temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
        let mut turn = next_reply(&mut recorded("background-agent"));
        turn.insert(turn.len() - 1, sub_agent_asks());
        let mut copilot = copilot(vec![turn]).await;
        ask(&copilot, "have it looked at").await;
        let request_id = next_card(&mut copilot).await;
        goes_on_with(&mut copilot, Vec::new()).await;
        tokio::time::sleep(PROMPT_ANSWER_GRACE * 2).await;
        assert!(copilot.state.read().await.turn_in_flight);

        allow(&copilot, &request_id).await;
        let end = until_turn_end(&mut copilot).await;
        assert_eq!(
            answers(&copilot.seen[..end]),
            [(request_id.as_str(), Some("allow_once"))]
        );
        copilot.shutdown().await;
    })
    .await;
}

/// A sub-agent asks while Copilot runs a turn of its own about something else:
/// the end of that turn is no answer, and the card stays up behind it.
#[tokio::test]
async fn a_request_outlives_the_turn_copilot_ran_beside_it() {
    let home = tempfile::tempdir().unwrap();
    let home_str = home.path().to_string_lossy().into_owned();
    temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
        let mut frames = recorded("background-agent");
        let mut copilot = copilot(vec![next_reply(&mut frames)]).await;
        ask(&copilot, "have it looked at").await;
        until_turn_end(&mut copilot).await;

        frames.insert(0, sub_agent_asks());
        copilot.agent_sends(frames);
        let request_id = next_card(&mut copilot).await;
        let end = until_turn_end(&mut copilot).await;
        assert!(matches!(
            copilot.seen[end],
            AcpEvent::TurnComplete {
                origin: TurnCompletionOrigin::AgentInitiated,
                ..
            }
        ));
        assert_eq!(next_card(&mut copilot).await, request_id);
        assert!(answers(&copilot.seen).is_empty());

        allow(&copilot, &request_id).await;
        goes_on_with(&mut copilot, Vec::new()).await;
        assert_eq!(
            answers(&copilot.seen),
            [(request_id.as_str(), Some("allow_once"))]
        );
        copilot.shutdown().await;
    })
    .await;
}

/// Copilot as the user adds it by hand.
fn added_by_hand() -> CustomAgentDef {
    CustomAgentDef {
        registry_id: "my-copilot".to_string(),
        name: "my-copilot".to_string(),
        description: String::new(),
        version: String::new(),
        distribution_kind: CustomDistributionKind::Npx,
        spec: CustomAgentSpec {
            npx: Some(NpxSpec {
                package: "@github/copilot@1.0.129".to_string(),
                ..Default::default()
            }),
            ..Default::default()
        },
        icon_url: None,
        skills_shared_store: false,
        skills_dir: None,
        source: Default::default(),
        version_probe: None,
        supports_mcp: true,
        client_capabilities: Default::default(),
    }
}

/// The usage on an answer: what the process has spent so far.
fn so_far(input: u64, output: u64) -> Option<agent_client_protocol::schema::v1::Usage> {
    let usage = serde_json::json!({
        "inputTokens": input,
        "outputTokens": output,
        "totalTokens": input + output,
    });
    Some(serde_json::from_value(usage).expect("a usage"))
}

/// What each turn end in the transcript of `agent` says was spent.
fn spent(agent: AgentType) -> Vec<Option<u64>> {
    let id = registry::registry_id_for(agent);
    crate::acp_transcript::read_transcript(id, "s1")
        .entries
        .iter()
        .filter(|entry| entry.k == crate::acp_transcript::EntryKind::TurnEnd)
        .map(|entry| entry.p.pointer("/usage/totalTokens")?.as_u64())
        .collect()
}

/// The history of a Copilot added by hand is Codeg's transcript, with the
/// usage the answers report: each turn has what the total grew by.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_copilot_added_by_hand_counts_what_each_turn_spent() {
    let _registry = hydrate_test_guard();
    assert!(hydrate(&[added_by_hand()]).is_empty());
    let agent = AgentType::custom("my-copilot").unwrap();
    let home = tempfile::tempdir().unwrap();
    let home_str = home.path().to_string_lossy().into_owned();
    temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
        let texts = ["one", "two", "three"];
        let mut copilot = CustomLoop::start_with_usages(
            agent,
            Vec::from(texts.map(|text| vec![custom_text(text)])),
            vec![so_far(10, 5), so_far(30, 15), so_far(30, 15)],
        )
        .await;
        for text in texts {
            copilot.run_turn("go on", text).await;
        }
        assert_eq!(spent(agent), [Some(15), Some(30), None]);
        copilot.shutdown().await;
    })
    .await;
    hydrate(&[]);
}

/// The answer to a prompt that left a command running comes behind the turn
/// Copilot ran about it, with what both turns spent.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn an_answer_behind_the_turns_end_still_says_what_was_spent() {
    use crate::parsers::AgentParser as _;
    let _registry = hydrate_test_guard();
    assert!(hydrate(&[added_by_hand()]).is_empty());
    let agent = AgentType::custom("my-copilot").unwrap();
    let home = tempfile::tempdir().unwrap();
    let home_str = home.path().to_string_lossy().into_owned();
    temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
        let mut frames = recorded("background-shell");
        let turns = vec![next_reply(&mut frames)];
        let mut copilot = CustomLoop::start_with_usages(agent, turns, vec![so_far(30, 15)]).await;
        copilot.state.write().await.external_id = Some("s1".to_string());
        ask(&copilot, "run it").await;
        until_turn_end(&mut copilot).await;
        goes_on_with(&mut copilot, frames).await;
        assert_eq!(spent(agent), [None]);

        copilot.respond.notify_one();
        let recorded = async {
            while spent(agent).len() < 2 {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), recorded)
            .await
            .expect("the answer is recorded");
        assert_eq!(spent(agent), [None, Some(45)]);
        let history = crate::parsers::acp_native::AcpNativeParser::new_in(
            agent,
            crate::paths::codeg_acp_transcripts_root(),
        );
        let stats = history.get_conversation("s1").unwrap().session_stats;
        assert_eq!(stats.unwrap().total_tokens, Some(45));
        copilot.shutdown().await;
    })
    .await;
    hydrate(&[]);
}

/// A model call that fails is reply text on Copilot's wire and an `end_turn`:
/// the turn is told as failed, in Copilot's words, and each call it makes
/// again is the retry banner.
#[tokio::test]
async fn a_failed_model_call_fails_the_turn() {
    let own_words = recorded("provider-chat")
        .into_iter()
        .filter(|(_, params)| {
            let update = &params["update"];
            update["sessionUpdate"] == "agent_message_chunk" && update["messageId"].is_null()
        })
        .collect();
    let mut copilot = copilot(vec![own_words]).await;
    copilot.respond.notify_one();
    ask(&copilot, "go").await;
    let end = until_turn_end(&mut copilot).await;
    let seen = &copilot.seen;
    assert!(replies(seen).is_empty(), "{seen:#?}");
    let retries = seen
        .iter()
        .filter(|e| matches!(e, AcpEvent::TurnRetrying { .. }))
        .count();
    assert_eq!(retries, 2, "{seen:#?}");
    let told: Vec<_> = seen
        .iter()
        .filter_map(|e| match e {
            AcpEvent::SessionFailure { record } => {
                Some((record.title.as_str(), record.details.as_deref()))
            }
            _ => None,
        })
        .collect();
    let title = "Authentication failed with provider at https://gateway.invalid/v1 (HTTP 401).";
    assert_eq!(
        told,
        [(
            title,
            Some(
                "Check your COPILOT_PROVIDER_API_KEY, COPILOT_PROVIDER_API_KEY_COMMAND, or \
                 COPILOT_PROVIDER_BEARER_TOKEN."
            )
        )]
    );
    match &seen[end] {
        AcpEvent::TurnComplete { failure, .. } => assert_eq!(failure.as_deref(), Some(title)),
        other => panic!("{other:?}"),
    }
    copilot.shutdown().await;
}

/// A Copilot launched with the model `fake-2`, that has the session recorded
/// in `provider-chat`. It opens it with the recorded frames, all of which have
/// the model of the launch, and its prompts go to `fake-1`, the one in the
/// session's log, until another is set. Says what it was asked for from then
/// on, and which model it was on.
fn launched_with_another_model(
    agent_end: agent_client_protocol::Channel,
) -> (mpsc::UnboundedReceiver<String>, tokio::task::JoinHandle<()>) {
    let wire = std::fs::read_to_string(recording("provider-chat").join("wire.load.ndjson"))
        .expect("the recording")
        .replace("fake-1", "fake-2");
    let frames: Vec<serde_json::Value> = wire
        .lines()
        .map(|record| serde_json::from_str::<serde_json::Value>(record).expect("a record"))
        .map(|mut record| record["line"].take())
        .collect();
    let asked = |method: &str| {
        let request = frames.iter().position(|frame| frame["method"] == method);
        request.expect("a request")
    };
    let answered = |method: &str| {
        let id = &frames[asked(method)]["id"];
        let answer = frames
            .iter()
            .position(|frame| frame["id"] == *id && frame.get("result").is_some());
        answer.expect("an answer")
    };
    let updates = |from: usize, to: usize| -> Vec<GrokFrame> {
        frames[from + 1..to]
            .iter()
            .map(|frame| ("session/update", frame["params"].clone()))
            .collect()
    };
    let (load, loaded) = (asked("session/load"), answered("session/load"));
    let (prompt, replied) = (asked("session/prompt"), answered("session/prompt"));
    let (replay, behind) = (updates(load, loaded), updates(loaded, prompt));
    let reply = updates(prompt, replied);
    let [initialized, opened, ended] =
        [answered("initialize"), loaded, replied].map(|answer| frames[answer]["result"].clone());

    let (asked_for, seen) = mpsc::unbounded_channel();
    let agent = tokio::spawn(async move {
        let model = std::sync::Mutex::new("fake-1".to_string());
        let _ = Agent
            .builder()
            .on_receive_request(
                async move |request: UntypedMessage,
                            responder: Responder<serde_json::Value>,
                            cx: ConnectionTo<Client>| {
                    match request.method.as_str() {
                        "initialize" => responder.respond(initialized.clone()),
                        "session/load" => {
                            send_grok_frames(&cx, &replay)?;
                            responder.respond(opened.clone())?;
                            send_grok_frames(&cx, &behind)
                        }
                        "session/set_config_option" => {
                            let params = &request.params;
                            let (id, value) = (&params["configId"], &params["value"]);
                            let _ = asked_for.send(format!("set {id} to {value}"));
                            *model.lock().unwrap() = value.as_str().expect("a model").to_string();
                            let options = &opened["configOptions"];
                            responder.respond(serde_json::json!({ "configOptions": options }))
                        }
                        "session/prompt" => {
                            let _ = asked_for.send(format!("prompt {}", model.lock().unwrap()));
                            send_grok_frames(&cx, &reply)?;
                            responder.respond(ended.clone())
                        }
                        _ => responder.respond(serde_json::json!({})),
                    }
                },
                on_receive_request!(),
            )
            .connect_with(agent_end, async move |_cx: ConnectionTo<Client>| {
                std::future::pending::<Result<(), agent_client_protocol::Error>>().await
            })
            .await;
    });
    (seen, agent)
}

/// A conversation that comes to another provider goes on with the model of
/// that one, though Copilot reports it from the start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_opened_on_another_provider_is_set_to_its_model() {
    let mut env = BTreeMap::new();
    let provider = LaunchProvider {
        name: "Second".to_string(),
        model: "fake-2".to_string(),
    };
    provider.tell(&mut env);
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let (mut asked_for, agent) = launched_with_another_model(agent_end);
    let mut run = HandshakeRun::start_launched(
        client_end,
        (AgentType::Copilot, &env),
        "test-window",
        Some("8fdd5c36-c057-41fe-b32d-3aea021aa83b"),
        BTreeMap::new(),
    )
    .await;
    run.prompt("go").await;
    run.turn_completed().await;
    let asked_for: Vec<String> = std::iter::from_fn(|| asked_for.try_recv().ok()).collect();
    assert_eq!(asked_for, [r#"set "model" to "fake-2""#, "prompt fake-2"]);
    run.cmd_tx
        .send(ConnectionCommand::Disconnect)
        .await
        .expect("the connection is running");
    let (ended, _) = run.ended().await;
    assert!(ended.is_ok(), "{ended:?}");
    agent.abort();
}
