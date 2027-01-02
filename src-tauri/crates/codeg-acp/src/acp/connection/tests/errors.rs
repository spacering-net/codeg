//! Tests of the `errors` area.

use codeg_protocol::agent::{Failure, FailureClass};

use super::*;

#[test]
fn air_session_failure_requires_wellformed_versioned_envelope() {
    let ok = meta_map(serde_json::json!({"jetbrains": {"air": {
        "version": 1,
        "sessionFailure": {"id": "t1:error", "revision": 1},
    }}}));
    assert!(air_session_failure(Some(&ok)).is_some());

    // Missing/zero/stringly version, or a failure outside the air
    // envelope, must yield nothing.
    for bad in [
        serde_json::json!({"jetbrains": {"air": {"sessionFailure": {"id": "x", "revision": 1}}}}),
        serde_json::json!({"jetbrains": {"air": {"version": 0, "sessionFailure": {}}}}),
        serde_json::json!({"jetbrains": {"air": {"version": "1", "sessionFailure": {}}}}),
        serde_json::json!({"jetbrains": {"sessionFailure": {"id": "x", "revision": 1}}}),
        serde_json::json!({"air": {"version": 1, "sessionFailure": {}}}),
    ] {
        let meta = meta_map(bad);
        assert!(air_session_failure(Some(&meta)).is_none());
    }
    assert!(air_session_failure(None).is_none());
}

#[test]
fn response_session_failure_reads_the_prompt_response_carrier() {
    // claude `failActiveWithSessionFailure` / codex
    // `terminalFailurePromptResponse` both attach a turn's terminal record
    // to the prompt response `_meta` under the SAME jetbrains.air envelope
    // the update channel uses, with a disguised `end_turn` stop reason —
    // this carrier is the only wire delivery of claude terminal failures.
    let meta = meta_map(serde_json::json!({"jetbrains": {"air": {
        "version": 1,
        "sessionFailure": {
            "id": "prompt-1:error",
            "revision": 6,
            "category": "connection",
            "severity": "error",
            "title": "The connection to Claude was lost.",
            "actions": ["new_session"],
        },
    }}}));
    let record = response_session_failure(Some(&meta)).expect("record");
    assert_eq!(record.id, "prompt-1:error");
    assert_eq!(record.revision, 6);
    assert_eq!(record.severity, "error");
    assert_eq!(record.actions, vec!["new_session".to_string()]);

    // Same gates as the update channel: malformed envelope or missing
    // identity ⇒ no record (and no synthetic-empty suppression).
    let unversioned = meta_map(serde_json::json!({"jetbrains": {"air": {
        "sessionFailure": {"id": "x", "revision": 1},
    }}}));
    assert!(response_session_failure(Some(&unversioned)).is_none());
    let no_identity = meta_map(serde_json::json!({"jetbrains": {"air": {
        "version": 1,
        "sessionFailure": {"title": "no id"},
    }}}));
    assert!(response_session_failure(Some(&no_identity)).is_none());
    assert!(response_session_failure(None).is_none());
}

#[test]
fn parse_session_failure_record_requires_identity_and_stays_lenient() {
    // The real codex shape (SESSION_FAILURE_POLICY: auth_required →
    // access/[login]).
    let full = serde_json::json!({
        "id": "turn-9:error",
        "revision": 2,
        "category": "access",
        "severity": "error",
        "title": "Authentication required.",
        "details": "Token expired",
        "actions": ["login"],
    });
    let record = parse_session_failure_record(&full).expect("record");
    assert_eq!(record.id, "turn-9:error");
    assert_eq!(record.revision, 2);
    assert_eq!(record.category, "access");
    assert_eq!(record.severity, "error");
    assert_eq!(record.title, "Authentication required.");
    assert_eq!(record.details.as_deref(), Some("Token expired"));
    assert_eq!(record.actions, vec!["login".to_string()]);
    assert!(!record.resolved);

    // id + revision are HARD requirements — no identity, no merge.
    for bad in [
        serde_json::json!({"revision": 1, "title": "x"}),
        serde_json::json!({"id": "", "revision": 1}),
        serde_json::json!({"id": "   ", "revision": 1}),
        serde_json::json!({"id": "x", "title": "no revision"}),
        serde_json::json!({"id": "x", "revision": 0}),
        serde_json::json!({"id": "x", "revision": -1}),
        serde_json::json!({"id": "x", "revision": "1"}),
    ] {
        assert!(parse_session_failure_record(&bad).is_none(), "{bad:?}");
    }

    // Everything else is lenient: unknown vocabulary passes through as
    // strings, blanks default, non-string action entries are skipped.
    let sparse = serde_json::json!({
        "id": "notice-1",
        "revision": 1,
        "category": "quantum",
        "actions": ["retry", 42, "sing"],
    });
    let record = parse_session_failure_record(&sparse).expect("record");
    assert_eq!(record.category, "quantum");
    assert_eq!(record.severity, "error");
    assert_eq!(record.title, "");
    assert_eq!(record.details, None);
    assert_eq!(record.actions, vec!["retry".to_string(), "sing".to_string()]);
}

#[test]
fn classify_load_failure_resource_not_found_maps_to_code() {
    assert_eq!(
        classify_session_load_failure(
            agent_client_protocol::schema::v1::ErrorCode::ResourceNotFound,
            "session abc not found",
        ),
        Some("resource_not_found"),
    );
    // The structured -32002 code takes precedence even when the message
    // would otherwise match the crash/ended family.
    assert_eq!(
        classify_session_load_failure(
            agent_client_protocol::schema::v1::ErrorCode::ResourceNotFound,
            "process exited with code 1",
        ),
        Some("resource_not_found"),
    );
}

#[test]
fn classify_load_failure_crash_and_ended_map_to_unavailable() {
    // The reported Claude 0.58.1 case: native CLI exits 1, wrapped as -32603.
    assert_eq!(
        classify_session_load_failure(
            agent_client_protocol::schema::v1::ErrorCode::InternalError,
            "Internal error: { \"details\": \"Claude Code process exited with code 1\" }",
        ),
        Some("session_unavailable"),
    );
    assert_eq!(
        classify_session_load_failure(
            agent_client_protocol::schema::v1::ErrorCode::InternalError,
            "The Claude Agent session has ended. Please start a new session.",
        ),
        Some("session_unavailable"),
    );
    assert_eq!(
        classify_session_load_failure(
            agent_client_protocol::schema::v1::ErrorCode::InternalError,
            "Session not found",
        ),
        Some("session_unavailable"),
    );
}

#[test]
fn classify_load_failure_names_an_archived_session() {
    // The reported case: `codex archive <id>`, then reopen the conversation.
    // codex-acp answers session/load with a generic -32603 whose data names
    // the session and the command that restores it.
    let archived = "Internal error: {\n  \"details\": \"session \
         019bf0c4-4d1a-7c3e-9f21-6a0e5b8d2c47 is archived. Run `codex \
         unarchive 019bf0c4-4d1a-7c3e-9f21-6a0e5b8d2c47` to restore it.\"\n}";
    assert_eq!(
        classify_session_load_failure(agent_client_protocol::schema::v1::ErrorCode::InternalError, archived),
        Some("session_archived"),
    );

    // Archived is the more specific verdict: a body carrying both signals
    // must not degrade into the generic "unavailable" family, which offers
    // the user no way back.
    assert_eq!(
        classify_session_load_failure(
            agent_client_protocol::schema::v1::ErrorCode::InternalError,
            "Session not found: session abc is archived.",
        ),
        Some("session_archived"),
    );

    // Codex reads history back out of its own rollout store, so an archived
    // session must stop with the banner — silently opening a new session
    // would orphan history that one command restores.
    assert!(!recovers_load_failure_locally(
        AgentType::Codex,
        Some("session_archived")
    ));
    // A custom agent's history is codeg's own transcript, so it keeps the
    // silent local recovery it has for the other classified failures.
    let custom = AgentType::custom("glm-acp-agent").expect("valid id");
    assert!(recovers_load_failure_locally(
        custom,
        Some("session_archived")
    ));
}

/// After a codex fork, the sibling row codeg creates to keep the pre-fork
/// history points at the PARENT thread — whose writer the forking process
/// holds until codex unloads the thread, about a minute after codeg closes
/// it, because `session/fork` never unsubscribes the parent. Opening it in
/// that window must stop with a banner, never fall through to
/// `session/new`: that rebinds the row to a fresh empty session and
/// destroys the only pointer to the history the row exists for.
#[test]
fn classify_load_failure_names_a_session_another_client_holds() {
    let busy = "Internal error: {\n  \"details\": \"thread \
         01a0626c-c601-78f1-a13d-2b26dd168501 already has an active \
         writer\"\n}";
    assert_eq!(
        classify_session_load_failure(agent_client_protocol::schema::v1::ErrorCode::InternalError, busy),
        Some("session_busy"),
    );

    assert!(!recovers_load_failure_locally(
        AgentType::Codex,
        Some("session_busy")
    ));
    // Unlike every other verdict, this one is refused for a custom agent
    // too: the others mean the session is GONE, so opening a fresh one and
    // linking the transcript forward loses nothing. A busy session is still
    // there, and starting over would trade a live history for an empty
    // session to work around a lock that clears on its own.
    let custom = AgentType::custom("glm-acp-agent").expect("valid id");
    assert!(!recovers_load_failure_locally(custom, Some("session_busy")));
    // Nor is one Kimi keeps to another folder.
    assert!(!recovers_load_failure_locally(custom, Some("session_other_folder")));
}

/// Qoder 1.1.104 adds the session's credit tally to a rejected prompt's
/// `data._meta.quota`; the text the user reads leaves `_meta` out and keeps
/// any other `data`.
#[test]
fn agent_error_text_leaves_out_the_protocol_meta() {
    let error = |body: serde_json::Value| -> agent_client_protocol::Error {
        serde_json::from_value(body).expect("an ACP error body")
    };
    let quota = serde_json::json!({
        "quota": { "total_credits": 1.5, "credits_by_model": { "auto": 1.5 } }
    });
    let rate_limited = error(serde_json::json!({
        "code": 429,
        "message": "Rate limit exceeded. Try again later.",
        "data": { "_meta": quota }
    }));
    assert_eq!(
        agent_error_text(&rate_limited),
        "Rate limit exceeded. Try again later."
    );
    let internal = error(serde_json::json!({
        "code": -32603,
        "message": "Internal error",
        "data": { "details": "boom", "_meta": quota }
    }));
    let without = error(serde_json::json!({
        "code": -32603,
        "message": "Internal error",
        "data": { "details": "boom" }
    }));
    assert_eq!(agent_error_text(&internal), without.to_string());
}

/// Qoder 1.2.7 puts a rejected prompt's error code, and the service's own
/// words, in `data.qoder`, beside the credit tally.
#[test]
fn agent_error_text_leaves_out_qoders_error_code() {
    let error = |body: serde_json::Value| -> agent_client_protocol::Error {
        serde_json::from_value(body).expect("an ACP error body")
    };
    let coded = serde_json::json!({
        "error_code": 118, "error_message": "Credits used up"
    });
    for data in [
        serde_json::json!({ "qoder": coded }),
        serde_json::json!({
            "qoder": coded, "_meta": { "quota": { "total_credits": 1.5 } }
        }),
    ] {
        let e = error(serde_json::json!({
            "code": 500, "message": "Credits used up", "data": data
        }));
        assert_eq!(agent_error_text(&e), "Credits used up");
    }
}

/// Hermes 1.1.3 types a failed turn in `data.error_surface`, beside the
/// `details` it always sent (the two bodies are verbatim, for a 401).
#[test]
fn agent_error_text_leaves_out_hermes_error_surface() {
    let error = |data: serde_json::Value| -> agent_client_protocol::Error {
        serde_json::from_value(serde_json::json!({
            "code": -32603, "message": "Internal error", "data": data
        }))
        .expect("an ACP error body")
    };
    let typed = error(serde_json::json!({
        "details": "admitted_turn_failed",
        "error_surface": {
            "layer": "auth", "code": "auth", "retryable": false, "provider": "custom",
            "model": "fake-model", "provider_label": "custom", "auth_kind": "api_key"
        }
    }));
    let before = error(serde_json::json!({ "details": "admitted_turn_failed" }));
    assert_eq!(agent_error_text(&typed), before.to_string());
}

/// The reason is the machine-readable twin of the CLI's sentence, so the
/// text the user reads stops at the sentence. Any other `data` stays.
#[test]
fn agent_error_text_leaves_out_a_lone_startup_failure_reason() {
    let error = |body: serde_json::Value| -> agent_client_protocol::Error {
        serde_json::from_value(body).expect("an ACP error body")
    };
    let proxy = error(serde_json::json!({
        "code": -32603,
        "message": "Internal error: Invalid proxy URL in HTTPS_PROXY.",
        "data": { "startupFailureReason": "proxy_invalid" }
    }));
    assert_eq!(
        agent_error_text(&proxy),
        "Internal error: Invalid proxy URL in HTTPS_PROXY."
    );
    for body in [
        serde_json::json!({
            "code": -32603,
            "message": "Internal error",
            "data": { "details": "Claude Code process exited with code 1." }
        }),
        serde_json::json!({
            "code": -32603,
            "message": "Internal error: refused",
            "data": { "startupFailureReason": "proxy_invalid", "extra": 1 }
        }),
        serde_json::json!({
            "code": -32603,
            "message": "Internal error: refused",
            "data": { "startupFailureReason": 7 }
        }),
    ] {
        let e = error(body);
        assert_eq!(agent_error_text(&e), e.to_string());
    }
}

#[test]
fn classify_load_failure_keeps_existing_behavior_for_recoverable_errors() {
    // "Method not found" (agent lacks resume) and "Authentication required"
    // must fall through to the existing session/new + silent-stop paths.
    assert_eq!(
        classify_session_load_failure(
            agent_client_protocol::schema::v1::ErrorCode::MethodNotFound,
            "Method not found",
        ),
        None,
    );
    assert_eq!(
        classify_session_load_failure(
            agent_client_protocol::schema::v1::ErrorCode::AuthRequired,
            "Authentication required",
        ),
        None,
    );
    // Any other internal error without a crash/ended signature stays a
    // session/new fallback.
    assert_eq!(
        classify_session_load_failure(
            agent_client_protocol::schema::v1::ErrorCode::InternalError,
            "some unrelated transient failure",
        ),
        None,
    );
}

#[test]
fn agents_codeg_records_itself_absorb_a_forgotten_session() {
    // The reported case: a custom agent keeps sessions in memory, so every
    // restart makes session/load fail with "Session not found". codeg has
    // the turns in its own transcript, so it must recover silently instead
    // of blanking the conversation behind a load-failed banner.
    let custom = AgentType::custom("glm-acp-agent").expect("valid id");
    assert!(recovers_load_failure_locally(
        custom,
        Some("session_unavailable")
    ));
    assert!(recovers_load_failure_locally(
        custom,
        Some("resource_not_found")
    ));
    // An unexpected failure is not a "forgotten session" — keep the
    // existing emit-then-fall-back behaviour even for custom agents.
    assert!(!recovers_load_failure_locally(custom, None));

    // Built-ins read history back out of the agent's own store, so a
    // forgotten session really is gone and must still stop with the banner.
    for builtin in [
        AgentType::ClaudeCode,
        AgentType::Codex,
        AgentType::Gemini,
        AgentType::Cursor,
    ] {
        assert!(
            !recovers_load_failure_locally(builtin, Some("session_unavailable")),
            "{builtin:?} has no codeg-side transcript to fall back on"
        );
    }
}

/// The `loadSession` capability gate hands the failure ladder a synthetic
/// error instead of sending an unsupported RPC. That error must classify as
/// "just open a new session": anything else would put a "session could not
/// be loaded" banner in front of every user whose agent simply does not
/// implement `session/load`.
#[test]
fn a_session_load_never_sent_falls_back_without_alarming_the_user() {
    let e = agent_client_protocol::Error::method_not_found()
        .data("agent does not advertise the loadSession capability");
    let text = e.to_string();
    assert_eq!(classify_session_load_failure(e.code, &text), None);
    assert!(text.contains("Method not found"), "{text}");
    assert!(!text.contains("Authentication required"), "{text}");
}

/// Issue #797, verbatim off the wire: qwen-code's ACP surface throws
/// `Slash command not supported in ACP integration: …` for a `/mcp` it does
/// not implement, and its SDK answers -32603 with the text under
/// `data.details`. The session stays in the agent's map — so this must
/// cost the user a turn, not the whole connection (which greyed out the
/// composer until a full agent respawn finished).
#[test]
fn an_unsupported_slash_command_costs_the_turn_not_the_connection() {
    let e = agent_client_protocol::Error::internal_error().data(serde_json::json!({
        "details": "Slash command not supported in ACP integration: \
                    The command \"/mcp\" is not supported in this mode.",
    }));
    assert!(!prompt_rejection_is_terminal(&e));
    // What the user reads is the agent's own sentence, sanitized — the
    // banner is the only place the reason exists.
    let rendered = AcpError::protocol(agent_error_text(&e)).to_string();
    assert!(rendered.contains("/mcp"), "{rendered}");
}

/// The other turn-scoped shapes that used to kill a healthy connection:
/// an adapter wrapping a provider-side turn error as -32603 (opencode,
/// issue #659) and ACP's own `authRequired` (which additionally keeps its
/// dedicated stop reason).
#[test]
fn an_agent_that_answers_at_all_keeps_its_connection() {
    for e in [
        agent_client_protocol::Error::internal_error().data(serde_json::json!({
            "service": "session",
            "errorName": "APIError",
        })),
        agent_client_protocol::Error::auth_required().data("Please sign in"),
        agent_client_protocol::Error::invalid_params().data("unknown model"),
        // The message checks read an agent-controlled string, so a
        // rejection that merely QUOTES one of the terminal markers about
        // something else must not be mistaken for a dead session.
        agent_client_protocol::Error::auth_required()
            .data("the helper process exited; sign in again to restart it"),
        agent_client_protocol::Error::internal_error()
            .data("upstream response never received by the provider, retry"),
    ] {
        assert!(!prompt_rejection_is_terminal(&e), "{e}");
    }
}

/// The three families that stay terminal. Anything looser here would leave
/// a connection whose every later prompt fails exactly the same way — the
/// user would sit on a dead session with no teardown to recover from.
#[test]
fn a_rejection_that_reports_a_dead_session_still_tears_the_connection_down() {
    // The agent has no record of the id codeg just prompted on.
    assert!(prompt_rejection_is_terminal(
        &agent_client_protocol::Error::resource_not_found(None)
    ));
    // The agent answered to say its session/process is gone.
    for marker in SESSION_GONE_MARKERS {
        let e = agent_client_protocol::Error::internal_error().data(format!("Claude Code {marker} — sorry"));
        assert!(prompt_rejection_is_terminal(&e), "{e}");
    }
    // The runtime's own synthesized error: the response channel was dropped, so
    // no answer ever arrived and the transport is what died.
    let dropped = agent_client_protocol::util::internal_error(
        "response to `session/prompt` never received: channel closed",
    );
    assert!(prompt_rejection_is_terminal(&dropped), "{dropped}");
}

/// Plays an agent over the raw pipe: waits for codeg's first frame (the
/// prompt), then dies with it unanswered — its output ends mid-prompt, the
/// way it does when the process exits. Fires `exited` once the pipe is gone.
fn agent_that_dies_on_the_prompt(
    pipe: agent_client_protocol::Channel,
    exited: tokio::sync::oneshot::Sender<()>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        use futures::StreamExt;
        let agent_client_protocol::Channel { mut rx, tx } = pipe;
        assert!(rx.next().await.is_some(), "the prompt reaches the agent");
        drop((rx, tx));
        let _ = exited.send(());
    })
}

/// What the runtime since 2.x answers a prompt the agent died on is its own
/// `Incoming transport closed`, not the "never received" the classifier
/// already knew — taken here off the real runtime. Turn-scoped, it kept a
/// dead agent's session open, rejecting every later prompt the same way.
#[tokio::test]
async fn a_prompt_the_agent_died_on_is_a_terminal_rejection() {
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let (exited_tx, _exited_rx) = tokio::sync::oneshot::channel();
    let agent = agent_that_dies_on_the_prompt(agent_end, exited_tx);

    let rejection = Client
        .builder()
        .connect_with(client_end, async |cx: ConnectionTo<Agent>| {
            Ok(cx
                .send_request_to(Agent, PromptRequest::new(SessionId::new("s1"), Vec::new()))
                .block_task()
                .await
                .expect_err("nothing is left to answer the prompt"))
        })
        .await
        .expect("client connection");

    assert!(lost_the_connection(&rejection), "{rejection}");
    assert!(prompt_rejection_is_terminal(&rejection), "{rejection}");
    agent.await.unwrap();
}

/// Codeg's end of a pipe to an agent that crashes the way `AcpAgent`
/// reports it: the agent's output ends first, and only a moment later does
/// the child monitor come back with the exit status, as the transport's
/// own result.
struct CrashingAgent {
    pipe: agent_client_protocol::Channel,
    exited: tokio::sync::oneshot::Receiver<()>,
}

impl agent_client_protocol::ConnectTo<Client> for CrashingAgent {
    async fn connect_to(
        self,
        client: impl agent_client_protocol::ConnectTo<Agent>,
    ) -> Result<(), agent_client_protocol::Error> {
        let Self { pipe, exited } = self;
        let monitor = async {
            let _ = exited.await;
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            Err(agent_client_protocol::util::internal_error(
                "Process exited with exit status: 1: boom",
            ))
        };
        tokio::select! {
            result = agent_client_protocol::ConnectTo::<Client>::connect_to(pipe, client) => result,
            result = monitor => result,
        }
    }
}

/// The main future can hear of a crash before the child monitor has
/// reported it, and `connect_with` ends on whichever side finishes first —
/// so it holds its own error back, and the agent's exit report is what the
/// connection ends with.
#[tokio::test]
async fn a_crash_mid_prompt_ends_the_connection_with_the_agents_exit_report() {
    let (client_end, agent_end) = agent_client_protocol::Channel::duplex();
    let (exited_tx, exited_rx) = tokio::sync::oneshot::channel();
    let agent = agent_that_dies_on_the_prompt(agent_end, exited_tx);

    let ended = Client
        .builder()
        .connect_with(
            CrashingAgent {
                pipe: client_end,
                exited: exited_rx,
            },
            async |cx: ConnectionTo<Agent>| -> Result<(), agent_client_protocol::Error> {
                let rejection = cx
                    .send_request_to(
                        Agent,
                        PromptRequest::new(SessionId::new("s1"), Vec::new()),
                    )
                    .block_task()
                    .await
                    .expect_err("the agent died before answering");
                assert!(lost_the_connection(&rejection), "{rejection}");
                Err(defer_to_connection_report(rejection).await)
            },
        )
        .await;

    let error = ended.expect_err("the connection ends in an error");
    assert!(error.to_string().contains("Process exited"), "{error}");
    agent.await.unwrap();
}

/// The control: a failure without a reason still falls back to a new
/// session, announced first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unexplained_load_failure_still_falls_back_to_a_new_session() {
    let (_ended, emitted, requests) = reopen_failing_with(serde_json::json!({
        "code": -32603,
        "message": "Internal error",
        "data": { "details": "something broke" }
    }))
    .await;
    assert_eq!(requests, ["initialize", "session/load", "session/new"]);
    assert!(
        emitted.iter().any(|e| matches!(
            e,
            AcpEvent::Error { code: Some(code), .. } if code == SESSION_LOAD_FALLBACK_ERROR_CODE
        )),
        "{emitted:#?}"
    );
}

// The `supports_mcp` hint fires only where the declaration could actually
// be wrong: a custom agent that was handed server entries.
#[test]
fn mcp_suspect_tags_only_custom_agents_with_servers() {
    let servers = vec![stdio_server("codeg")];

    let tagged = tag_mcp_suspect(
        agent_client_protocol::util::internal_error("session/new failed: unknown field `mcpServers`"),
        AgentType::Custom("my-agent"),
        &servers,
    );
    assert!(
        tagged.to_string().contains(MCP_SUSPECT_SENTINEL),
        "a custom agent that received MCP servers must be tagged"
    );

    // Nothing was forwarded, so MCP cannot be the cause.
    let empty = tag_mcp_suspect(
        agent_client_protocol::util::internal_error("session/new failed: boom"),
        AgentType::Custom("my-agent"),
        &[],
    );
    assert!(
        !empty.to_string().contains(MCP_SUSPECT_SENTINEL),
        "an empty server list rules MCP out"
    );

    // A built-in's flag is a verified repository constant, and the user has
    // no switch to flip — blaming MCP would misdirect them.
    let builtin = tag_mcp_suspect(
        agent_client_protocol::util::internal_error("session/new failed: boom"),
        AgentType::ClaudeCode,
        &servers,
    );
    assert!(
        !builtin.to_string().contains(MCP_SUSPECT_SENTINEL),
        "built-in agents must never be tagged"
    );
}

// The sentinel is a transport detail: it must be consumed by the
// translation, never shown. This mirrors the `.map_err` in
// `run_connection`, which cannot be called directly from a unit test.
#[test]
fn mcp_suspect_sentinel_translates_to_code_and_is_stripped() {
    let raw = tag_mcp_suspect(
        agent_client_protocol::util::internal_error("Unsupported parameter: mcpServers"),
        AgentType::Custom("my-agent"),
        &[stdio_server("codeg")],
    )
    .to_string();

    let err = AcpError::mcp_rejected(raw.replace(MCP_SUSPECT_SENTINEL, ""));

    assert_eq!(err.code(), Some("mcp_rejected_by_agent"));
    let shown = err.to_string();
    assert!(
        shown.contains("Unsupported parameter: mcpServers"),
        "the agent's own message must survive: {shown}"
    );
    assert!(
        !shown.contains(MCP_SUSPECT_SENTINEL),
        "the sentinel must never reach the user: {shown}"
    );
}

// The reported cursor-agent failure: `session/new` answered -32000 with
// `Please run 'agent login' first` — advice the user cannot take, since
// `agent` is not a command and codeg's managed `cursor-agent` is not on
// PATH. The typed code is the only place that reading is available, so it
// has to be classified here and not from the wire text.
#[test]
fn auth_required_beats_the_mcp_hint_and_carries_its_own_code() {
    // The shape cursor-agent really answers with (wire capture from the
    // report): code -32000, with its advice in `data`.
    let refusal = agent_client_protocol::Error::auth_required().data(serde_json::json!({
        "message": "Authentication required. Please run 'agent login' first, \
                    then call authenticate() with methodId 'cursor_login'."
    }));
    // A custom agent WITH servers attached is exactly the case the MCP hint
    // fires on; the credential diagnosis has to win it.
    let tagged = tag_new_session_failure(
        refusal,
        AgentType::Custom("my-agent"),
        &[stdio_server("codeg")],
        false,
    )
    .to_string();
    assert!(tagged.contains(AUTH_REQUIRED_SENTINEL));
    assert!(
        !tagged.contains(MCP_SUSPECT_SENTINEL),
        "the weaker MCP reading must not ride along: {tagged}"
    );

    // Mirrors the `.map_err` in `run_connection`, which a unit test cannot
    // call directly.
    let err = AcpError::agent_auth_required(tagged.replace(AUTH_REQUIRED_SENTINEL, ""));
    assert_eq!(err.code(), Some("agent_auth_required"));
    assert!(
        !err.to_string().contains(AUTH_REQUIRED_SENTINEL),
        "the sentinel must never reach the user: {err}"
    );
}

// The key a model provider refused comes as the agent's own missing sign-in
// (Kimi Code's and Cline's words, recorded): it is told as the provider's.
#[test]
fn a_provider_s_refused_key_asks_for_no_sign_in() {
    let mut refusal = agent_client_protocol::Error::auth_required();
    refusal.message = "Authentication required: fake 401".to_string();
    assert!(asks_to_sign_in(&refusal, None));
    let refused = Failure::new(FailureClass::Auth, refusal.message.clone());
    assert_eq!(
        rejection_text(&refusal, &refused, AgentType::KimiCode, None),
        "Authentication required: fake 401"
    );

    let provider = crate::acp::provider_binding::LaunchProvider {
        name: "My gateway".to_string(),
        model: "m1".to_string(),
    };
    assert!(!asks_to_sign_in(&refusal, Some(&provider)));
    let told = rejection_text(&refusal, &refused, AgentType::KimiCode, Some(&provider));
    assert!(told.starts_with("My gateway, the model provider"), "{told}");
    assert!(told.ends_with("fake 401"), "{told}");
    // Any other error stays in the agent's words.
    let other = agent_client_protocol::Error::new(-32603, "Internal error");
    let failed = Failure::new(FailureClass::Other, "Internal error");
    assert_eq!(
        rejection_text(&other, &failed, AgentType::KimiCode, Some(&provider)),
        rejection_text(&other, &failed, AgentType::KimiCode, None)
    );

    // A session that isn't opened: the dialect says why, no sign-in is asked.
    let servers = [stdio_server("codeg")];
    let untouched = tag_new_session_failure(refusal, AgentType::KimiCode, &servers, true);
    assert_eq!(untouched.to_string(), "Authentication required: fake 401");
}

// Every other refusal keeps the behaviour it had: the auth branch must not
// swallow unrelated `session/new` failures.
#[test]
fn a_non_auth_refusal_still_takes_the_mcp_path() {
    let tagged = tag_new_session_failure(
        agent_client_protocol::util::internal_error("session/new failed: unknown field `mcpServers`"),
        AgentType::Custom("my-agent"),
        &[stdio_server("codeg")],
        false,
    )
    .to_string();
    assert!(tagged.contains(MCP_SUSPECT_SENTINEL));
    assert!(!tagged.contains(AUTH_REQUIRED_SENTINEL));
}
