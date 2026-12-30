//! Tests of the `steering` area.

use super::*;

// --- native steering: capability synthesis + wire helpers -------------
// (reuses the shared `meta_map` test helper defined above)

#[test]
fn init_advertises_steering_reads_the_top_level_meta_flag() {
    let on = meta_map(serde_json::json!({"steering": {"supported": true}}));
    assert!(init_advertises_steering(Some(&on)));

    let off = meta_map(serde_json::json!({"steering": {"supported": false}}));
    assert!(!init_advertises_steering(Some(&off)));

    // Wrong nesting (e.g. another convention's namespace) must not count.
    let nested = meta_map(
        serde_json::json!({"symposium": {"steering": {"supported": true}}}),
    );
    assert!(!init_advertises_steering(Some(&nested)));

    // Non-bool / absent → false.
    let stringly = meta_map(serde_json::json!({"steering": {"supported": "true"}}));
    assert!(!init_advertises_steering(Some(&stringly)));
    assert!(!init_advertises_steering(None));
}

#[test]
fn synthesize_native_steering_requires_all_three_gates() {
    use agent_client_protocol::schema::v1::Implementation;
    let advertised = meta_map(serde_json::json!({"steering": {"supported": true}}));
    let proven = Implementation::new("deepseek-acp", "0.14.0");

    // All three gates → native.
    assert!(synthesize_native_steering(
        AgentType::DeepSeek,
        Some(&advertised),
        Some(&proven)
    ));
    // Registry policy gate: an agent with no promptRequired minimum is
    // never native, whatever it reports.
    assert!(!synthesize_native_steering(
        AgentType::Gemini,
        Some(&advertised),
        Some(&proven)
    ));
    // Claude Code, Codex and Pi steer through their native drivers, never
    // this gate.
    for agent in [AgentType::ClaudeCode, AgentType::Codex, AgentType::Pi] {
        assert!(!synthesize_native_steering(
            agent,
            Some(&advertised),
            Some(&Implementation::new("any-adapter", "9.9.9")),
        ));
    }
    // deepseek-acp shipped steering and the opt-in together in 0.14.0; a
    // 0.13.0 advertises no steering, but a prerelease could.
    for (version, native) in [
        ("0.14.0", true),
        ("0.14.3", true),
        ("0.13.0", false),
        ("0.14.0-rc.1", false),
    ] {
        assert_eq!(
            synthesize_native_steering(
                AgentType::DeepSeek,
                Some(&advertised),
                Some(&Implementation::new("deepseek-acp", version)),
            ),
            native,
            "deepseek-acp {version}"
        );
    }
    assert!(!synthesize_native_steering(
        AgentType::DeepSeek,
        Some(&advertised),
        None
    ));
    // Kimi Code ships steering in 2.11.0. Its canaries advertise it too,
    // but are prereleases of the floor.
    for (version, native) in [
        ("2.11.0", true),
        ("2.11.1", true),
        ("2.12.0", true),
        ("2.10.2", false),
        ("2.11.0-canary.20261223020331-93c9c80", false),
    ] {
        assert_eq!(
            synthesize_native_steering(
                AgentType::KimiCode,
                Some(&advertised),
                Some(&Implementation::new("Kimi Code CLI", version)),
            ),
            native,
            "kimi {version}"
        );
    }
    // What 2.10.2 really sends: no `_meta` at all.
    assert!(!synthesize_native_steering(
        AgentType::KimiCode,
        None,
        Some(&Implementation::new("Kimi Code CLI", "2.10.2"))
    ));
    // Advertisement gate.
    assert!(!synthesize_native_steering(
        AgentType::DeepSeek,
        None,
        Some(&proven)
    ));
}

#[test]
fn build_steer_params_shape_carries_the_prompt_required_opt_in() {
    let params = build_steer_params(
        "sess-1",
        &[crate::acp::types::PromptInputBlock::Text {
            text: "use the staging db".into(),
        }],
    );
    assert_eq!(params["sessionId"], "sess-1");
    // EXACT equality, not field probes: routing a text-only note through
    // `map_prompt_blocks` must stay byte-identical to the hand-built
    // `[{type,text}]` this used to emit. A future schema bump that starts
    // serializing `annotations`/`_meta` as null would change the wire for
    // every existing steer, and a field probe would not notice.
    assert_eq!(
        params["prompt"],
        serde_json::json!([{ "type": "text", "text": "use the staging db" }])
    );
    // The opt-in is what keeps the idle race host-owned — its absence
    // would regress to detached `startedNewTurn` turns.
    assert_eq!(params["_meta"]["steering"]["idleBehavior"], "promptRequired");
}

#[test]
fn build_steer_params_maps_image_blocks_like_a_prompt() {
    // A steered draft with an attachment must hit the wire in the SAME
    // encoding `session/prompt` uses (`map_prompt_blocks`): the adapter's
    // steering handler feeds the array through its normal prompt
    // conversion, so ACP camelCase (`mimeType`) is what it reads.
    let params = build_steer_params(
        "sess-1",
        &[
            crate::acp::types::PromptInputBlock::Text {
                text: "match this mock".into(),
            },
            crate::acp::types::PromptInputBlock::Image {
                data: "aGk=".into(),
                mime_type: "image/png".into(),
                uri: None,
            },
        ],
    );
    assert_eq!(params["prompt"][0]["type"], "text");
    assert_eq!(params["prompt"][0]["text"], "match this mock");
    assert_eq!(params["prompt"][1]["type"], "image");
    assert_eq!(params["prompt"][1]["data"], "aGk=");
    assert_eq!(params["prompt"][1]["mimeType"], "image/png");
    assert_eq!(params["_meta"]["steering"]["idleBehavior"], "promptRequired");
}

#[test]
fn parse_steer_outcome_maps_the_wire_strings_and_rejects_unknowns() {
    assert_eq!(
        parse_steer_outcome(&serde_json::json!({"outcome": "injected"})).unwrap(),
        SteerOutcome::Injected
    );
    assert_eq!(
        parse_steer_outcome(
            &serde_json::json!({"outcome": "promptRequired", "reason": "noRunningTurn"})
        )
        .unwrap(),
        SteerOutcome::PromptRequired
    );
    assert_eq!(
        parse_steer_outcome(&serde_json::json!({"outcome": "startedNewTurn"})).unwrap(),
        SteerOutcome::StartedNewTurn
    );
    // Unknown or missing outcome is a protocol error, not a silent
    // success — the caller must know whether the content was consumed.
    assert!(parse_steer_outcome(&serde_json::json!({"outcome": "queued"})).is_err());
    assert!(parse_steer_outcome(&serde_json::json!({})).is_err());
    assert!(parse_steer_outcome(&serde_json::json!({"outcome": 1})).is_err());
}

/// A steer sweeps the questions parked on its connection BEFORE the steer
/// goes out. Claude Code 2.1.286 (claude-agent-acp 0.85.0) moves the blocked
/// MCP call of an `ask_user_question` to the background when a steer lands,
/// where 2.1.284 interrupted it and so cancelled the ask; sweeping first
/// keeps redirecting the agent meaning "drop the question". What the sweep
/// does to a parked entry — decline it, close its card — is the manager's,
/// and tested there (`cancel_questions_by_parent_*`).
#[tokio::test]
async fn a_steer_sweeps_the_parked_questions_before_it_reaches_the_agent() {
    let mut claude = AskSweepLoop::start().await;
    claude.open_turn("ask me which database to use").await;

    let outcome = claude.steer("never mind, keep SQLite").await;
    assert!(matches!(outcome, Ok(SteerOutcome::Injected)), "{outcome:?}");
    assert_eq!(
        *claude.sweeps_at_steer.lock().unwrap(),
        vec![1],
        "the question was declined before the steer reached the agent"
    );

    // The turn's own end sweeps again; with nothing parked, a no-op.
    claude.respond.notify_one();
    claude.until_question_sweeps(2).await;
    claude.shutdown().await;
}

/// A steer aimed at a turn that ended while it sat in the queue is not
/// the running turn's: the loop answers it as an idle loop does, and the
/// agent never sees it. One aimed at the running turn goes through.
#[tokio::test]
async fn a_steer_aimed_at_an_ended_turn_is_refused_where_the_loop_takes_it() {
    let home = tempfile::tempdir().expect("tempdir");
    let home_str = home.path().to_string_lossy().into_owned();
    temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
        let mut lp = CustomLoop::start(vec![vec![custom_text("Working.")]]).await;
        lp.steer_outcomes
            .lock()
            .unwrap()
            .push_back(serde_json::json!({"outcome": "injected"}));
        lp.open_turn("do it", "Working.").await;
        let now = lp.state.read().await.turns_completed;
        assert!(matches!(
            lp.steer_turn("for the turn before", Some(now + 1)).await,
            Err(AcpError::NoActiveTurn)
        ));
        assert_eq!(
            lp.steer_outcomes.lock().unwrap().len(),
            1,
            "the agent was never asked"
        );
        assert!(matches!(
            lp.steer_turn("for this turn", Some(now)).await,
            Ok(SteerOutcome::Injected)
        ));
        assert!(lp.steer_outcomes.lock().unwrap().is_empty());
        lp.close_turn().await;
        lp.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn devin_steer_is_acknowledged_mid_turn_and_the_last_prompt_owns_completion() {
    let home = tempfile::tempdir().unwrap();
    temp_env::async_with_vars(
        [("CODEG_HOME", Some(home.path().to_str().unwrap()))],
        async {
            let mut lp = CustomLoop::start(vec![
                vec![custom_text("Working.")],
                vec![custom_text("Following the correction.")],
            ])
            .await;
            lp.state.write().await.native_steering = Some(NativeSteering::MidTurnPrompt(crate::acp::feedback::MidTurnAdapter::Devin));
            lp.open_turn("start", "Working.").await;
            let received = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                lp.steer("change course"),
            )
            .await
            .expect("receipt must not wait for turn end");
            assert!(matches!(received, Ok(SteerOutcome::Injected)));
            lp.until_text("Following the correction.").await;

            // Release only the original RPC, then exercise the live event loop.
            lp.respond.notify_one();
            lp.agent_sends(vec![custom_text("Still working."), grok_barrier()]);
            lp.until_barrier().await;
            assert!(lp.state.read().await.turn_in_flight);
            lp.close_turn().await;
            assert!(matches!(
                lp.steer("too late").await,
                Err(AcpError::NoActiveTurn)
            ));
            lp.shutdown().await;

            assert_eq!(
                turn_shape(&recorded_custom_turns().await),
                [
                    r#"User: text "start""#,
                    r#"Assistant: text "Working.""#,
                    r#"User: text "change course""#,
                    r#"Assistant: text "Following the correction.Still working.""#,
                ]
            );
        },
    )
    .await;
}

#[tokio::test]
async fn devin_steer_allows_cancel_with_both_prompt_responses_outstanding() {
    let home = tempfile::tempdir().unwrap();
    temp_env::async_with_vars(
        [("CODEG_HOME", Some(home.path().to_str().unwrap()))],
        async {
            let mut lp = CustomLoop::start(vec![vec![custom_text("Working.")]]).await;
            lp.state.write().await.native_steering = Some(NativeSteering::MidTurnPrompt(crate::acp::feedback::MidTurnAdapter::Devin));
            lp.open_turn("start", "Working.").await;
            let outcome =
                tokio::time::timeout(std::time::Duration::from_secs(5), lp.steer("again"))
                    .await
                    .unwrap();
            assert!(matches!(outcome, Ok(SteerOutcome::Injected)));
            lp.cmd_tx.send(ConnectionCommand::Cancel).await.unwrap();
            lp.until("cancelled", |e| {
                matches!(
                    e, AcpEvent::TurnComplete { stop_reason, .. } if stop_reason == "cancelled"
                )
            })
            .await;
            assert!(!lp.state.read().await.turn_in_flight);
            lp.respond.notify_waiters();
            lp.shutdown().await;
        },
    )
    .await;
}

/// A custom agent that steers natively keeps a steer to itself — no user
/// chunk echoes it. codeg's
/// transcript is the whole of such an agent's history, so the loop records
/// the steer there: once reopened, the conversation shows it as the user
/// turn the live view drew, between the two parts of the reply, and the
/// card the first part opened carries the update that came after the
/// steer. A steer the agent did not take in is not recorded.
#[tokio::test]
async fn a_steer_a_custom_agent_takes_in_stays_in_its_history() {
    let home = tempfile::tempdir().expect("tempdir");
    let home_str = home.path().to_string_lossy().into_owned();
    let (turns, transcript) =
        temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
            let mut lp = CustomLoop::start(vec![vec![
                custom_update(serde_json::json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": "job-1",
                    "title": "Bash",
                    "kind": "execute",
                    "status": "in_progress",
                    "rawInput": {"command": "pnpm build"},
                })),
                custom_text("Building the page."),
            ]])
            .await;
            lp.steer_outcomes.lock().unwrap().extend([
                serde_json::json!({"outcome": "promptRequired"}),
                serde_json::json!({"outcome": "startedNewTurn"}),
                serde_json::json!({"outcome": "bogus"}),
            ]);

            lp.open_turn("build the page", "Building the page.").await;
            assert!(matches!(
                lp.steer("not taken in").await,
                Ok(SteerOutcome::PromptRequired)
            ));
            assert!(matches!(
                lp.steer("detached").await,
                Ok(SteerOutcome::StartedNewTurn)
            ));
            assert!(lp.steer("garbled").await.is_err());
            assert!(matches!(
                lp.steer("make it blue").await,
                Ok(SteerOutcome::Injected)
            ));
            lp.agent_sends(vec![
                custom_update(serde_json::json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "job-1",
                    "status": "completed",
                    "content": [{"type": "content", "content": {"type": "text", "text": "built"}}],
                })),
                custom_text("Blue it is."),
            ]);
            lp.until_text("Blue it is.").await;
            lp.close_turn().await;
            lp.shutdown().await;

            let turns = recorded_custom_turns().await;
            let transcript = std::fs::read_to_string(
                crate::paths::codeg_acp_transcripts_root()
                    .join(IDLE_PROBE_AGENT)
                    .join("s1.jsonl"),
            )
            .expect("the transcript file");
            (turns, transcript)
        })
        .await;

    assert_eq!(
        turn_shape(&turns),
        vec![
            r#"User: text "build the page""#,
            r#"Assistant: call job-1 Bash | text "Building the page." | result job-1 "built""#,
            r#"User: text "make it blue""#,
            r#"Assistant: text "Blue it is.""#,
        ]
    );
    let steers: Vec<serde_json::Value> = transcript
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|entry| entry.get("s") == Some(&serde_json::Value::Bool(true)))
        .collect();
    assert_eq!(steers.len(), 1, "{transcript}");
    assert_eq!(steers[0]["k"], "prompt");
    assert_eq!(
        steers[0]["p"],
        serde_json::json!([{"type": "text", "text": "make it blue"}])
    );
}
