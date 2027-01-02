//! Tests of the `session_open` area.

use super::*;

// ── Session-establishment startup retry ─────────────────────────────────

/// OpenCode's ACP bridge as codeg sees it on the wire: the 503's sentence
/// is dropped, only the error name survives.
fn opencode_starting_error() -> agent_client_protocol::Error {
    let mut e = agent_client_protocol::Error::internal_error()
        .data(serde_json::json!({ "errorName": "ServiceUnavailableError" }));
    e.message = "Internal service failure".to_string();
    e
}

#[test]
fn recognizes_an_agent_still_starting() {
    assert!(session_establishment_is_retryable(
        &opencode_starting_error()
    ));

    // Adapters that put the error name in the message or a string `data`.
    let mut named_in_message = agent_client_protocol::Error::internal_error();
    named_in_message.message = "ServiceUnavailableError: plugins".to_string();
    assert!(session_establishment_is_retryable(&named_in_message));
    assert!(session_establishment_is_retryable(
        &agent_client_protocol::util::internal_error(
            "Internal service failure: ServiceUnavailableError"
        )
    ));

    // OpenCode's bridge gave up on the server's first model after five seconds.
    assert!(session_establishment_is_retryable(
        &agent_client_protocol::util::internal_error("No models are available")
    ));

    // OpenCode 1.x's catch-all and a bare 503 phrase say nothing about
    // startup: a misrouted proxy fails this way forever.
    assert!(!session_establishment_is_retryable(
        &agent_client_protocol::util::internal_error("OpenCode service failure")
    ));
    assert!(!session_establishment_is_retryable(
        &agent_client_protocol::util::internal_error("Service Unavailable")
    ));
    // OpenCode's other internal failures carry other error names.
    assert!(!session_establishment_is_retryable(
        &agent_client_protocol::util::internal_error("Internal service failure")
            .data(serde_json::json!({ "errorName": "UnknownError" }))
    ));

    // Ordinary session failures stay terminal, or every typo would wait
    // out the whole budget.
    assert!(!session_establishment_is_retryable(
        &agent_client_protocol::Error::method_not_found()
    ));
    assert!(!session_establishment_is_retryable(
        &agent_client_protocol::Error::auth_required()
    ));
    assert!(!session_establishment_is_retryable(
        &agent_client_protocol::util::internal_error("session_busy")
    ));
}

#[tokio::test(start_paused = true)]
async fn retries_session_establishment_until_the_agent_answers() {
    let handshake = CancellationToken::new();
    let deadline = tokio::time::Instant::now() + AGENT_STARTUP_RETRY_BUDGET;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let result = retry_session_establishment(&handshake, deadline, || {
        let calls = Arc::clone(&calls);
        async move {
            let attempt = calls.fetch_add(1, Ordering::SeqCst) + 1;
            if attempt < 3 {
                Err(opencode_starting_error())
            } else {
                Ok(attempt)
            }
        }
    })
    .await
    .expect("no cancellation");

    assert_eq!(result.expect("third attempt succeeds"), 3);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[tokio::test(start_paused = true)]
async fn a_non_startup_failure_is_not_retried() {
    let handshake = CancellationToken::new();
    let deadline = tokio::time::Instant::now() + AGENT_STARTUP_RETRY_BUDGET;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let result = retry_session_establishment(&handshake, deadline, || {
        let calls = Arc::clone(&calls);
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Err::<(), _>(agent_client_protocol::Error::method_not_found())
        }
    })
    .await
    .expect("no cancellation");

    assert!(result.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn startup_retries_stop_at_the_deadline() {
    let handshake = CancellationToken::new();
    let deadline = tokio::time::Instant::now() + AGENT_STARTUP_RETRY_BUDGET;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let result = retry_session_establishment(&handshake, deadline, || {
        let calls = Arc::clone(&calls);
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Err::<(), _>(opencode_starting_error())
        }
    })
    .await
    .expect("no cancellation");

    assert!(result.is_err());
    let attempts = calls.load(Ordering::SeqCst);
    assert!(
        attempts > 1,
        "a still-starting agent must be retried at least once"
    );
    assert!(
        tokio::time::Instant::now() <= deadline,
        "the budget must bound the extra wait"
    );
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_handshake_stops_the_retry_wait() {
    let handshake = CancellationToken::new();
    handshake.cancel();
    let deadline = tokio::time::Instant::now() + AGENT_STARTUP_RETRY_BUDGET;

    let result = retry_session_establishment(&handshake, deadline, || async {
        Err::<(), _>(opencode_starting_error())
    })
    .await;

    let err = result.expect_err("cancellation is the outer error");
    assert!(err.to_string().contains(HANDSHAKE_CANCELLED_SENTINEL));
}

#[tokio::test(start_paused = true)]
async fn cancelling_during_the_backoff_stops_before_the_next_attempt() {
    let handshake = CancellationToken::new();
    let start = tokio::time::Instant::now();
    let deadline = start + AGENT_STARTUP_RETRY_BUDGET;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let cancel = handshake.clone();
    let result = retry_session_establishment(&handshake, deadline, || {
        let calls = Arc::clone(&calls);
        let cancel = cancel.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            // Cancelled after this attempt answered, i.e. while the
            // retry loop is sleeping before the next one.
            cancel.cancel();
            Err::<(), _>(opencode_starting_error())
        }
    })
    .await;

    let err = result.expect_err("cancellation is the outer error");
    assert!(err.to_string().contains(HANDSHAKE_CANCELLED_SENTINEL));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        tokio::time::Instant::now() < start + AGENT_STARTUP_RETRY_FIRST_DELAY,
        "the backoff sleep is cut short, not waited out"
    );
}

/// OpenCode 2.x still activating its plugins answers session/resume and
/// session/load with `ServiceUnavailableError`, or that it has no models, for as
/// long as that takes.
/// Once the startup budget is spent the reopen fails, and no session/new
/// goes out: it would succeed as soon as the agent is up and bind the
/// conversation to an empty session while the original one is intact.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_still_starting_past_the_budget_keeps_the_original_session() {
    for (starting, says) in [
        (
            serde_json::json!({
                "code": -32603,
                "message": "Internal service failure",
                "data": { "errorName": "ServiceUnavailableError" }
            }),
            "ServiceUnavailableError",
        ),
        (
            serde_json::json!({ "code": -32603, "message": "No models are available" }),
            "No models are available",
        ),
    ] {
        keeps_the_original_session(starting, says).await;
    }
}

async fn keeps_the_original_session(starting: serde_json::Value, says: &str) {
    // Wider than the longest backoff the test budget allows.
    let quiet_gap = HANDSHAKE_STARTUP_RETRY_BUDGET + std::time::Duration::from_secs(1);
    let (ended, emitted, requests) = reopen_with_quiet_gap(
        HandshakeScript {
            load_error: Some(starting.clone()),
            resume_error: Some(starting),
            ..Default::default()
        },
        quiet_gap,
    )
    .await;

    assert_eq!(requests.first().map(String::as_str), Some("initialize"));
    let resumes = requests.iter().filter(|r| *r == "session/resume").count();
    let loads = requests.iter().filter(|r| *r == "session/load").count();
    assert!(resumes > 1, "resume is retried: {requests:?}");
    assert!(loads >= 1, "load still gets its attempt: {requests:?}");
    assert!(
        !requests.iter().any(|r| r == "session/new"),
        "no fresh session replaces the original: {requests:?}"
    );
    assert!(
        matches!(&ended, Err(AcpError::Protocol(text)) if text.contains(says)),
        "{ended:?}"
    );
    assert!(
        !emitted.iter().any(|e| matches!(
            e,
            AcpEvent::SessionStarted { .. } | AcpEvent::SessionLoadFailed { .. }
        )),
        "{emitted:#?}"
    );
}

// OpenClaw rejects MCP server *entries* over the ACP wire, not the
// `mcpServers` field itself. The ACP schema does not `skip_serializing_if`
// that field on NewSessionRequest/LoadSessionRequest, so it always
// serializes as `[]`; every agent (OpenClaw included) already receives
// `mcpServers: []` on a fresh install with no servers configured and
// codeg-mcp off — the known-good payload. The connection-layer gate
// (`supports_mcp == false`) forces OpenClaw onto that empty payload
// unconditionally. This pins the wire contract: both builders emit an
// empty list, so no server entry can ever reach OpenClaw.
#[test]
fn openclaw_session_requests_carry_no_mcp_servers() {
    let cwd = std::path::PathBuf::from("/tmp/codeg");

    let new_req = build_new_session_request(AgentType::OpenClaw, &cwd, Vec::new());
    assert!(
        new_req.mcp_servers.is_empty(),
        "OpenClaw session/new must carry no MCP servers"
    );
    let new_json = serde_json::to_value(&new_req).unwrap();
    assert_eq!(
        new_json.get("mcpServers"),
        Some(&serde_json::json!([])),
        "OpenClaw session/new mcpServers must serialize as an empty list"
    );

    let load_req = build_load_session_request(
        AgentType::OpenClaw,
        SessionId::new("openclaw-session".to_string()),
        &cwd,
        Vec::new(),
    );
    assert!(
        load_req.mcp_servers.is_empty(),
        "OpenClaw session/load must carry no MCP servers"
    );
    let load_json = serde_json::to_value(&load_req).unwrap();
    assert_eq!(
        load_json.get("mcpServers"),
        Some(&serde_json::json!([])),
        "OpenClaw session/load mcpServers must serialize as an empty list"
    );
}

// Unlike NewSessionRequest/LoadSessionRequest (whose `mcp_servers` has no
// `skip_serializing_if`, so it always serializes as `[]`),
// ResumeSessionRequest marks `mcp_servers` `skip_serializing_if =
// Vec::is_empty` — an empty list is OMITTED from the wire entirely. OpenClaw
// (which supports session/resume) tolerates both an absent key and `[]`, and
// the connection-layer gate keeps the list empty regardless, so no server
// entry can ever reach it. Pin both the empty-list invariant and the
// documented wire-shape divergence here.
#[test]
fn openclaw_resume_request_carries_no_mcp_servers() {
    let cwd = std::path::PathBuf::from("/tmp/codeg");
    let req = build_resume_session_request(
        AgentType::OpenClaw,
        SessionId::new("openclaw-session".to_string()),
        &cwd,
        Vec::new(),
    );
    assert!(
        req.mcp_servers.is_empty(),
        "OpenClaw session/resume must carry no MCP servers"
    );

    let json = serde_json::to_value(&req).unwrap();
    assert!(
        json.get("mcpServers").is_none(),
        "empty mcp_servers must be omitted from the resume wire payload"
    );
    // camelCase round-trip: sanity that the UntypedMessage send produces the
    // ACP-correct shape.
    assert!(
        json.get("sessionId").is_some(),
        "sessionId must serialize in camelCase"
    );
    assert!(json.get("cwd").is_some());
}

/// The untyped send must put the same params on the wire the typed send
/// would — `UntypedMessage::new` runs the very same `serde_json::to_value`
/// on the request, so this pins the payload rather than the mechanism.
#[test]
fn untyped_new_session_carries_the_typed_request_payload() {
    let cwd = std::path::PathBuf::from("/tmp/codeg");
    let req = build_new_session_request(AgentType::OpenClaw, &cwd, Vec::new());
    let expected = serde_json::to_value(&req).unwrap();

    let untyped = UntypedMessage::new(AGENT_METHOD_NAMES.session_new, req).expect("builds");
    assert_eq!(untyped.method(), "session/new");
    assert_eq!(untyped.params(), &expected);
}
