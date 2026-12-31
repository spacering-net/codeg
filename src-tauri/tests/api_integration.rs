//! HTTP API integration tests.
//!
//! Builds the real Axum router from `web::router::build_router`, wired to an
//! in-memory SQLite database (`fresh_in_memory_db`) and a `WebOnly` event
//! emitter (`EventEmitter::test_web_only`). Drives requests through
//! `axum-test::TestServer` so no TCP socket is involved.
//!
//! Scope of this first pass:
//! - Authentication matrix on a representative protected endpoint
//! - Public endpoint (`get_system_language_settings`) reachable without token
//! - DB-backed endpoints (`load_folder_history`, `list_open_folders`) return
//!   the expected JSON shape.
//!
//! No test here may call `list_folders`, `get_stats`, `get_sidebar_data` or
//! `list_conversations`, not even just for a status code: they ignore the test
//! DB and parse every agent's session history under the real home directory.
//! That is instant on a clean CI runner and over ten minutes on a developer
//! machine with a few gigabytes of history.
//!
//! Not covered: WebSocket attach (separate concern), endpoints that touch the
//! Tauri webview (those are gated behind `tauri-runtime`).

use std::sync::Arc;

use axum_test::TestServer;
use codeg_lib::app_state::AppState;
use codeg_lib::db::test_helpers::fresh_in_memory_db;
use codeg_lib::web::router::build_router;
use codeg_lib::web::shutdown::ShutdownSignal;
use serde_json::{json, Value};

const TEST_TOKEN: &str = "integration-test-token";

async fn build_test_server() -> (TestServer, tempfile::TempDir, tempfile::TempDir) {
    let data_dir = tempfile::tempdir().expect("data dir");
    let static_dir = tempfile::tempdir().expect("static dir");

    let db = fresh_in_memory_db().await;
    let state = Arc::new(AppState::new_for_test(db, data_dir.path().to_path_buf()));
    let shutdown = Arc::new(ShutdownSignal::new());

    let router = build_router(
        state,
        TEST_TOKEN.to_string(),
        static_dir.path().to_path_buf(),
        shutdown,
    );

    let server = TestServer::new(router).expect("test server");
    // Keep data_dir and static_dir alive for the whole test by returning them.
    (server, data_dir, static_dir)
}

// ────────────────────────────────────────────────────────────────────────────
// Auth matrix
// ────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn protected_endpoint_rejects_missing_token() {
    let (server, _data, _static) = build_test_server().await;
    let resp = server.post("/api/list_open_folders").json(&json!({})).await;
    assert_eq!(resp.status_code(), 401);
}

#[tokio::test]
async fn protected_endpoint_rejects_wrong_token() {
    let (server, _data, _static) = build_test_server().await;
    let resp = server
        .post("/api/list_open_folders")
        .add_header("authorization", "Bearer wrong-token")
        .json(&json!({}))
        .await;
    assert_eq!(resp.status_code(), 401);
}

#[tokio::test]
async fn protected_endpoint_accepts_correct_token() {
    let (server, _data, _static) = build_test_server().await;
    let resp = server
        .post("/api/list_open_folders")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({}))
        .await;
    assert_eq!(resp.status_code(), 200);
    // The handler's own answer from the fresh DB, not just a status code.
    assert_eq!(resp.json::<Value>(), json!([]));
}

// ────────────────────────────────────────────────────────────────────────────
// Public endpoint
// ────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn public_language_settings_reachable_without_token() {
    let (server, _data, _static) = build_test_server().await;
    let resp = server
        .post("/api/get_system_language_settings")
        .json(&json!({}))
        .await;
    assert_eq!(resp.status_code(), 200);
    let body: Value = resp.json();
    // Shape contract: returns a JSON object (exact fields vary by default).
    assert!(body.is_object(), "expected object body, got {body}");
}

// ────────────────────────────────────────────────────────────────────────────
// DB-backed endpoint
// ────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn load_folder_history_returns_empty_array_on_fresh_db() {
    let (server, _data, _static) = build_test_server().await;
    let resp = server
        .post("/api/load_folder_history")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({}))
        .await;
    assert_eq!(resp.status_code(), 200);
    let body: Value = resp.json();
    assert_eq!(
        body.as_array().expect("array body").len(),
        0,
        "fresh DB should have no folder history"
    );
}

#[tokio::test]
async fn open_folder_then_list_open_folders_shows_it() {
    let (server, _data, _static) = build_test_server().await;
    let open_resp = server
        .post("/api/open_folder")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({"path": "/tmp/codeg-test-folder"}))
        .await;
    assert_eq!(
        open_resp.status_code(),
        200,
        "open_folder failed: {}",
        open_resp.text()
    );

    let list_resp = server
        .post("/api/list_open_folders")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({}))
        .await;
    assert_eq!(list_resp.status_code(), 200);
    let body: Value = list_resp.json();
    let arr = body.as_array().expect("array");
    assert_eq!(
        arr.len(),
        1,
        "list_open_folders should reflect the open_folder call, got {body}"
    );
}

#[tokio::test]
async fn acp_find_connection_for_conversation_returns_null_when_none_live() {
    // No live ACP connection is bound to any conversation on a fresh server, so
    // discovery returns JSON `null` (Option::None) with 200 — the frontend
    // reads this as "no live owner, open the persisted detail instead".
    let (server, _data, _static) = build_test_server().await;
    let resp = server
        .post("/api/acp_find_connection_for_conversation")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({"conversationId": 999, "agentType": "claude_code"}))
        .await;
    assert_eq!(resp.status_code(), 200, "body: {}", resp.text());
    let body: Value = resp.json();
    assert!(
        body.is_null(),
        "expected null for an unbound conversation, got {body}"
    );
}

// ────────────────────────────────────────────────────────────────────────────
// Field naming sanity (snake_case ↔ camelCase boundary)
// ────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn health_endpoint_returns_status_field() {
    let (server, _data, _static) = build_test_server().await;
    let resp = server
        .post("/api/health")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({}))
        .await;
    assert_eq!(resp.status_code(), 200);
    let body: Value = resp.json();
    assert_eq!(body["status"], "ok");
}

#[tokio::test]
async fn unknown_endpoint_returns_501_with_typed_error() {
    let (server, _data, _static) = build_test_server().await;
    let resp = server
        .post("/api/this_endpoint_does_not_exist")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({}))
        .await;
    assert_eq!(resp.status_code(), 501);
    let body: Value = resp.json();
    assert_eq!(body["code"], "not_implemented");
    assert!(body["message"].is_string());
}

// ────────────────────────────────────────────────────────────────────────────
// Live feedback settings + submit gate
// ────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn feedback_settings_round_trip_defaults_on() {
    let (server, _data, _static) = build_test_server().await;
    // Default is ON.
    let resp = server
        .post("/api/get_feedback_settings")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({}))
        .await;
    assert_eq!(resp.status_code(), 200);
    assert_eq!(resp.json::<Value>()["enabled"], true);

    // Disable it.
    let resp = server
        .post("/api/set_feedback_settings")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({ "settings": { "enabled": false } }))
        .await;
    assert_eq!(resp.status_code(), 200);
    assert_eq!(resp.json::<Value>()["enabled"], false);

    // Reads back disabled.
    let resp = server
        .post("/api/get_feedback_settings")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({}))
        .await;
    assert_eq!(resp.json::<Value>()["enabled"], false);
}

// The submit gate is per-connection (the agent's actual `check_user_feedback`
// capability), unit-tested in `ConnectionManager::submit_feedback`
// (`submit_feedback_rejected_when_tool_unavailable`), not via the global setting.

// ────────────────────────────────────────────────────────────────────────────
// Response compression (allowlist predicate) + turn-window params
// ────────────────────────────────────────────────────────────────────────────

async fn build_test_server_with_state() -> (
    TestServer,
    Arc<AppState>,
    tempfile::TempDir,
    tempfile::TempDir,
) {
    let data_dir = tempfile::tempdir().expect("data dir");
    let static_dir = tempfile::tempdir().expect("static dir");

    let db = fresh_in_memory_db().await;
    let state = Arc::new(AppState::new_for_test(db, data_dir.path().to_path_buf()));
    let shutdown = Arc::new(ShutdownSignal::new());

    let router = build_router(
        state.clone(),
        TEST_TOKEN.to_string(),
        static_dir.path().to_path_buf(),
        shutdown,
    );

    let server = TestServer::new(router).expect("test server");
    (server, state, data_dir, static_dir)
}

#[tokio::test]
async fn json_api_is_gzip_compressed_when_client_accepts() {
    let (server, state, _data, _static) = build_test_server_with_state().await;
    // Seed one folder so the JSON body clears the size-above threshold. The
    // endpoint has to be a DB-backed one: `/api/list_folders` ignores this
    // row and parses the *real* home directory instead, so it answers `[]`
    // — 2 bytes, under the threshold — on a clean CI runner while returning
    // a fat body on a developer machine.
    codeg_lib::db::service::folder_service::add_folder(
        &state.db.conn,
        "/tmp/codeg-compression-test-folder-with-a-reasonably-long-path",
    )
    .await
    .expect("seed folder");

    // Control: the same body, uncompressed, is over `MIN_COMPRESS_BYTES` —
    // that is what makes the gzip assertion below meaningful rather than an
    // accident of how much the host happens to have on disk.
    let plain = server
        .post("/api/list_open_folders")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({}))
        .await;
    assert_eq!(plain.status_code(), 200);
    assert_eq!(
        plain.json::<Value>().as_array().expect("array body").len(),
        1,
        "the seeded folder must be what this endpoint answers with"
    );
    assert!(
        plain.text().len() >= 32,
        "body must clear the size-above threshold, got {} bytes",
        plain.text().len()
    );

    let resp = server
        .post("/api/list_open_folders")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .add_header("accept-encoding", "gzip")
        .json(&json!({}))
        .await;
    assert_eq!(resp.status_code(), 200);
    assert_eq!(
        resp.headers()
            .get("content-encoding")
            .and_then(|v| v.to_str().ok()),
        Some("gzip"),
        "JSON API responses must be gzip-compressed when the client accepts it"
    );
}

#[tokio::test]
async fn static_js_is_compressed_but_binary_download_is_not() {
    let (server, _data, static_dir) = build_test_server().await;
    let big_text = "console.log('x');\n".repeat(200);
    std::fs::write(static_dir.path().join("chunk.js"), &big_text).expect("write js");
    std::fs::write(static_dir.path().join("blob.bin"), vec![0u8; 4096]).expect("write bin");

    let js = server
        .get("/chunk.js")
        .add_header("accept-encoding", "gzip")
        .await;
    assert_eq!(js.status_code(), 200);
    assert_eq!(
        js.headers()
            .get("content-encoding")
            .and_then(|v| v.to_str().ok()),
        Some("gzip"),
        "static JS must compress"
    );

    let bin = server
        .get("/blob.bin")
        .add_header("accept-encoding", "gzip")
        .await;
    assert_eq!(bin.status_code(), 200);
    assert!(
        bin.headers().get("content-encoding").is_none(),
        "binary responses must stay identity-encoded (Content-Length preserved for progress)"
    );
    assert_eq!(
        bin.headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok()),
        Some("4096"),
        "binary Content-Length must survive the compression layer"
    );
}

fn cache_control(resp: &axum_test::TestResponse) -> Option<String> {
    resp.headers()
        .get("cache-control")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

#[tokio::test]
async fn static_files_revalidate_except_fingerprinted_assets() {
    let (server, _data, static_dir) = build_test_server().await;
    let root = static_dir.path();
    std::fs::write(root.join("index.html"), "<html>index</html>").expect("write index");
    std::fs::write(root.join("workspace.html"), "<html>workspace</html>")
        .expect("write workspace");
    std::fs::write(root.join("manifest.json"), "{}").expect("write manifest");
    std::fs::create_dir_all(root.join("_next/static/chunks")).expect("mkdir chunks");
    std::fs::write(root.join("_next/static/chunks/app-1a2b.js"), "0").expect("write chunk");

    // Same name in every release: a browser that kept one without asking
    // again would open the previous release after the server was upgraded.
    for path in ["/", "/workspace", "/manifest.json"] {
        let resp = server.get(path).await;
        assert_eq!(resp.status_code(), 200, "{path}");
        assert_eq!(cache_control(&resp).as_deref(), Some("no-cache"), "{path}");
    }

    // A fingerprinted asset never changes under its name.
    let chunk = server.get("/_next/static/chunks/app-1a2b.js").await;
    assert_eq!(chunk.status_code(), 200);
    assert_eq!(cache_control(&chunk), None);
    // The index.html standing in for a missing one is still a document.
    let missing = server.get("/_next/static/chunks/gone.js").await;
    assert_eq!(missing.text(), "<html>index</html>");
    assert_eq!(cache_control(&missing).as_deref(), Some("no-cache"));

    // Revalidating keeps the copy: it is not modified, so nothing is resent.
    let first = server.get("/").await;
    let last_modified = first
        .headers()
        .get("last-modified")
        .and_then(|v| v.to_str().ok())
        .expect("last-modified")
        .to_owned();
    let again = server
        .get("/")
        .add_header("if-modified-since", last_modified)
        .await;
    assert_eq!(again.status_code(), 304);
    assert_eq!(cache_control(&again).as_deref(), Some("no-cache"));

    let api = server
        .post("/api/health")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({}))
        .await;
    assert_eq!(api.status_code(), 200);
    assert_eq!(cache_control(&api), None, "the API is not a static file");
}

#[tokio::test]
async fn get_folder_conversation_accepts_turn_window_params() {
    let (server, state, _data, _static) = build_test_server_with_state().await;
    let folder_id = codeg_lib::db::service::folder_service::add_folder(
        &state.db.conn,
        "/tmp/codeg-window-param-test",
    )
    .await
    .expect("seed folder")
    .id;
    let conv_id = codeg_lib::commands::conversations::create_conversation_core(
        &state.db.conn,
        folder_id,
        codeg_lib::models::AgentType::ClaudeCode,
        None,
    )
    .await
    .expect("create conversation");

    // tailTurns → windowed response: marker fields present even for an empty
    // transcript (offset/total 0, fingerprint = seed).
    let resp = server
        .post("/api/get_folder_conversation")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({ "conversationId": conv_id, "tailTurns": 50 }))
        .await;
    assert_eq!(resp.status_code(), 200);
    let body = resp.json::<Value>();
    assert_eq!(body["turns_offset"], 0);
    assert_eq!(body["turns_total"], 0);
    assert_eq!(body["assistant_turns_before_offset"], 0);
    assert_eq!(body["user_turns_before_offset"], 0);
    assert!(body["prefix_hash"].is_string());

    // No params → legacy full response: none of the window fields serialize.
    let resp = server
        .post("/api/get_folder_conversation")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({ "conversationId": conv_id }))
        .await;
    assert_eq!(resp.status_code(), 200);
    let body = resp.json::<Value>();
    assert!(body.get("turns_offset").is_none());
    assert!(body.get("user_turns_before_offset").is_none());
    assert!(body.get("prefix_hash").is_none());

    // Both selectors → invalid input.
    let resp = server
        .post("/api/get_folder_conversation")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({ "conversationId": conv_id, "tailTurns": 5, "fromIndex": 3 }))
        .await;
    assert!(
        resp.status_code().is_client_error(),
        "tailTurns+fromIndex must be rejected, got {}",
        resp.status_code()
    );
}

// ────────────────────────────────────────────────────────────────────────────
// codeg-mcp service status
// ────────────────────────────────────────────────────────────────────────────

/// The status endpoint has to answer even in a runtime that never bound a
/// broker socket — that IS the "not running" case the workspace indicator
/// exists to show, so a 500 here would blind exactly the situation it reports.
/// `AppState::new_for_test` installs no service handle, which is that runtime.
#[tokio::test]
async fn codeg_mcp_service_status_reports_a_socketless_runtime_as_stopped() {
    let (server, _data, _static) = build_test_server().await;
    let resp = server
        .post("/api/get_codeg_mcp_service_status")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({}))
        .await;
    assert_eq!(resp.status_code(), 200);
    let body = resp.json::<Value>();
    assert_eq!(body["state"], "stopped");
    assert_eq!(body["listening"], false);
    // No handle ⇒ nothing this process can start; the UI hides its button on
    // this flag rather than offering one that can only fail.
    assert_eq!(body["can_start"], false);
    // The switches ride along regardless of socket health, so the popover can
    // explain a healthy-but-toolless service without a second round trip.
    let groups = body["tool_groups"].as_array().expect("tool_groups array");
    let keys: Vec<&str> = groups.iter().filter_map(|g| g["key"].as_str()).collect();
    assert!(keys.contains(&"delegation"), "got {keys:?}");
    assert!(keys.contains(&"feedback"), "got {keys:?}");
}

/// Starting without a handle must fail loudly rather than report success the
/// UI would then paint as a running service.
#[tokio::test]
async fn starting_codeg_mcp_service_without_a_handle_is_rejected() {
    let (server, _data, _static) = build_test_server().await;
    let resp = server
        .post("/api/start_codeg_mcp_service")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({}))
        .await;
    assert_eq!(resp.status_code(), 422);
}

#[tokio::test]
async fn codeg_mcp_service_status_requires_a_token() {
    let (server, _data, _static) = build_test_server().await;
    let resp = server
        .post("/api/get_codeg_mcp_service_status")
        .json(&json!({}))
        .await;
    assert_eq!(resp.status_code(), 401);
}

// ────────────────────────────────────────────────────────────────────────────
// DeepSeek Harness model catalog
//
// Read-only side only: the update route writes the caller's real
// `$DSH_HOME/settings.yaml`, which a test must never do. The assertions stay
// content-agnostic for the same reason — the host may or may not have a
// harness settings document, and either is a valid answer here.
// ────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn deepseek_model_catalog_is_readable_and_shaped_for_the_panel() {
    let (server, _data, _static) = build_test_server().await;
    let resp = server
        .post("/api/acp_load_deepseek_model_catalog")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({}))
        .await;
    assert_eq!(resp.status_code(), 200);
    let body: Value = resp.json();
    // camelCase on the wire, and every field the panel branches on is present
    // — a missing document is reported in-band, never as an error status.
    assert!(body["path"].is_string(), "got {body}");
    assert!(body["exists"].is_boolean(), "got {body}");
    assert!(body["configured"].is_boolean(), "got {body}");
    assert!(body["models"].is_array(), "got {body}");
    assert!(body["error"].is_string() || body["error"].is_null(), "got {body}");
}

#[tokio::test]
async fn deepseek_model_catalog_requires_a_token() {
    let (server, _data, _static) = build_test_server().await;
    let resp = server
        .post("/api/acp_load_deepseek_model_catalog")
        .json(&json!({}))
        .await;
    assert_eq!(resp.status_code(), 401);
}

#[tokio::test]
async fn deepseek_provider_routes_are_readable_and_shaped_for_the_panel() {
    let (server, _data, _static) = build_test_server().await;
    let resp = server
        .post("/api/acp_load_deepseek_provider_routes")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({}))
        .await;
    assert_eq!(resp.status_code(), 200);
    let body: Value = resp.json();
    // Same contract as the catalog above: camelCase on the wire, and the
    // missing-document case is reported in-band rather than as an error.
    assert!(body["path"].is_string(), "got {body}");
    assert!(body["exists"].is_boolean(), "got {body}");
    assert!(body["configured"].is_boolean(), "got {body}");
    assert!(
        body["source"].is_string() || body["source"].is_null(),
        "got {body}"
    );
    assert!(body["routes"].is_array(), "got {body}");
    assert!(
        body["error"].is_string() || body["error"].is_null(),
        "got {body}"
    );
}

#[tokio::test]
async fn deepseek_provider_routes_require_a_token() {
    let (server, _data, _static) = build_test_server().await;
    let resp = server
        .post("/api/acp_load_deepseek_provider_routes")
        .json(&json!({}))
        .await;
    assert_eq!(resp.status_code(), 401);
}

// ────────────────────────────────────────────────────────────────────────────
// Computer use
//
// Served only by a codeg-server its operator let share the screen it runs on
// (`CODEG_COMPUTER_USE`): everywhere else every call is refused, and
// `computer_available` says so up front. Nothing here reaches a helper — no
// screen is read in a test.
// ────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn computer_use_is_refused_where_it_is_not_served() {
    let (server, _data, _static) = build_test_server().await;
    let auth = format!("Bearer {TEST_TOKEN}");
    let resp = server
        .post("/api/computer_available")
        .add_header("authorization", auth.clone())
        .json(&json!({}))
        .await;
    assert_eq!(resp.status_code(), 200);
    let body: Value = resp.json();
    assert_eq!(body["available"], false, "got {body}");
    assert!(body["platform"].is_string(), "got {body}");
    for (route, args) in [
        ("/api/computer_status", json!({})),
        ("/api/computer_shared_state", json!({})),
        (
            "/api/computer_share_window",
            json!({ "targetId": "w1", "level": "control" }),
        ),
        ("/api/computer_share_screen", json!({ "level": "read" })),
        ("/api/computer_stop", json!({})),
    ] {
        let resp = server
            .post(route)
            .add_header("authorization", auth.clone())
            .json(&args)
            .await;
        assert_eq!(resp.status_code(), 422, "{route}");
        let body: Value = resp.json();
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|m| m.contains("CODEG_COMPUTER_USE")),
            "{route}: {body}"
        );
    }
}

#[tokio::test]
async fn computer_use_requires_a_token() {
    let (server, _data, _static) = build_test_server().await;
    for route in ["/api/computer_available", "/api/computer_share_screen"] {
        let resp = server.post(route).json(&json!({ "level": "read" })).await;
        assert_eq!(resp.status_code(), 401, "{route}");
    }
}

/// A server let share its screen answers its web clients from its own
/// service — what is shared, and refusals of its own (here: computer use is
/// switched off, which a share needs first).
#[tokio::test]
async fn a_server_that_shares_its_screen_answers_its_web_clients() {
    let data_dir = tempfile::tempdir().expect("data dir");
    let static_dir = tempfile::tempdir().expect("static dir");
    let db = fresh_in_memory_db().await;
    let state = Arc::new(AppState::new_for_test(db, data_dir.path().to_path_buf()));
    let service = codeg_lib::commands::computer::ComputerService::start(
        codeg_lib::commands::computer::ComputerHost::Server {
            broadcaster: state.event_broadcaster.clone(),
            emitter: state.emitter.clone(),
        },
        state.computer_tools_config.clone(),
    );
    assert!(state.computer_service.set(service).is_ok());
    assert!(state.computer_tools_config.is_served());
    let router = build_router(
        state,
        TEST_TOKEN.to_string(),
        static_dir.path().to_path_buf(),
        Arc::new(ShutdownSignal::new()),
    );
    let server = TestServer::new(router).expect("test server");
    let auth = format!("Bearer {TEST_TOKEN}");

    let resp = server
        .post("/api/computer_available")
        .add_header("authorization", auth.clone())
        .json(&json!({}))
        .await;
    assert_eq!(resp.json::<Value>()["available"], true);

    let resp = server
        .post("/api/computer_shared_state")
        .add_header("authorization", auth.clone())
        .json(&json!({}))
        .await;
    assert_eq!(resp.status_code(), 200);
    assert_eq!(resp.json::<Value>(), json!({ "shared": [], "apps": [] }));

    let resp = server
        .post("/api/computer_share_screen")
        .add_header("authorization", auth.clone())
        .json(&json!({ "level": "read" }))
        .await;
    assert_eq!(resp.status_code(), 422);
    let body: Value = resp.json();
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|m| m.contains("switched off") || m.contains("not offered on Linux")),
        "got {body}"
    );

    let resp = server
        .post("/api/computer_stop_key_status")
        .add_header("authorization", auth)
        .json(&json!({}))
        .await;
    assert_eq!(resp.status_code(), 200);
    assert_eq!(resp.json::<Value>(), json!({}));
}

// ────────────────────────────────────────────────────────────────────────────
// Assistants
// ────────────────────────────────────────────────────────────────────────────

/// The collaboration settings' assistants are read only now: their list is
/// served (old links and delegation children read it), and the commands
/// that changed them are gone — the owner's assistants took their place.
#[tokio::test]
async fn assistants_are_listed_and_no_longer_changed_over_http() {
    let (server, _data, _static) = build_test_server().await;
    let auth = format!("Bearer {TEST_TOKEN}");
    let call = |path: &'static str, body: Value| {
        server
            .post(path)
            .add_header("authorization", auth.clone())
            .json(&body)
    };

    let resp = call("/api/assistant_list", json!({})).await;
    assert_eq!(resp.status_code(), 200);
    assert_eq!(resp.json::<Value>(), json!([]));

    for (path, body) in [
        ("/api/assistant_create", json!({ "draft": {} })),
        ("/api/assistant_update", json!({ "id": 1, "patch": {} })),
        ("/api/assistant_delete", json!({ "id": 1 })),
        ("/api/assistant_reorder", json!({ "ids": [1] })),
    ] {
        let resp = call(path, body).await;
        assert_ne!(resp.status_code(), 200, "{path} is gone");
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Harness catalog (Discover) and the SpaceRing image proxy
// ────────────────────────────────────────────────────────────────────────────
//
// Nothing here may reach spacering.net. The first test runs with the catalog
// switched off, where no command makes a request; the second only sends what
// is refused before a request is made. Both set `CODEG_HARNESS` for their
// duration (`temp_env` runs them one at a time), so neither depends on the
// environment the tests were started in.

/// The eight commands that ask the catalog, with arguments it would accept.
fn harness_commands() -> [(&'static str, Value); 8] {
    [
        ("/api/harness_config", json!({})),
        (
            "/api/harness_list",
            json!({ "q": "pdf", "kind": "skill", "sort": "popular" }),
        ),
        ("/api/harness_item", json!({ "itemRef": "anthropics/pdf" })),
        (
            "/api/harness_versions",
            json!({ "itemRef": "anthropics/pdf" }),
        ),
        (
            "/api/harness_readme",
            json!({ "itemRef": "anthropics/pdf" }),
        ),
        (
            "/api/harness_prompt",
            json!({ "itemRef": "anthropics/pdf" }),
        ),
        (
            "/api/harness_blob",
            json!({ "sha256": "9f2c0d1e".repeat(8) }),
        ),
        (
            "/api/srn_asset",
            json!({ "path": "/api/avatars/0199b5e2-6c4f-7d1a-9f2e-3c8a1b5d7e90/4f1c2a9e8b7d6c5a.png" }),
        ),
    ]
}

#[tokio::test]
async fn harness_commands_are_routed_and_refuse_when_the_catalog_is_switched_off() {
    temp_env::async_with_vars([("CODEG_HARNESS", Some("off"))], async {
        let (server, _data, _static) = build_test_server().await;

        // Not without the token, like every other command.
        let resp = server.post("/api/harness_status").json(&json!({})).await;
        assert_eq!(resp.status_code(), 401);

        // The status is how a client learns the catalog is off: it answers.
        let resp = server
            .post("/api/harness_status")
            .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
            .json(&json!({}))
            .await;
        assert_eq!(resp.status_code(), 200);
        let status: Value = resp.json();
        assert_eq!(status["enabled"], false);
        let origin = status["origin"].as_str().expect("an origin");
        assert!(
            origin.starts_with("http") && !origin.ends_with('/'),
            "{origin}"
        );
        assert_eq!(status.as_object().unwrap().len(), 2, "{status}");

        // Everything else is routed (not the 501 of an unknown command) and
        // refuses with the key the frontend sorts failures by.
        for (path, args) in harness_commands() {
            let resp = server
                .post(path)
                .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
                .json(&args)
                .await;
            assert_eq!(resp.status_code(), 403, "{path}");
            let error: Value = resp.json();
            assert_eq!(error["i18n_key"], "Harness.errors.disabled", "{path}");
            assert_eq!(error["code"], "permission_denied", "{path}");
        }
    })
    .await;
}

#[tokio::test]
async fn harness_commands_refuse_a_malformed_address_before_asking_the_catalog() {
    temp_env::async_with_vars([("CODEG_HARNESS", None::<&str>)], async {
        let (server, _data, _static) = build_test_server().await;
        let call = |path: &'static str, args: Value| {
            server
                .post(path)
                .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
                .json(&args)
        };

        let resp = call("/api/harness_status", json!({})).await;
        assert_eq!(resp.status_code(), 200);
        assert_eq!(resp.json::<Value>()["enabled"], true);

        for (path, args) in [
            ("/api/harness_item", json!({ "itemRef": "Anthropics/PDF" })),
            ("/api/harness_versions", json!({ "itemRef": "../etc" })),
            ("/api/harness_readme", json!({ "itemRef": "anthropics" })),
            (
                "/api/harness_prompt",
                json!({ "itemRef": "anthropics/pdf/prompt" }),
            ),
            ("/api/srn_asset", json!({ "path": "/api/me" })),
            (
                "/api/srn_asset",
                json!({ "path": "https://elsewhere.example/api/avatars/u/a.png" }),
            ),
            ("/api/srn_asset", json!({ "path": "/api/avatars/../me" })),
            (
                "/api/harness_blob",
                json!({ "sha256": "9F2C0D1E".repeat(8) }),
            ),
            ("/api/harness_blob", json!({ "sha256": "../config" })),
        ] {
            let resp = call(path, args.clone()).await;
            assert_eq!(resp.status_code(), 400, "{path} {args}");
            let error: Value = resp.json();
            assert_eq!(
                error["i18n_key"], "Harness.errors.invalidRef",
                "{path} {args}"
            );
        }

        // The argument is `itemRef`: another spelling is not an argument.
        let resp = call("/api/harness_item", json!({ "item_ref": "anthropics/pdf" })).await;
        assert_eq!(resp.status_code(), 422);
    })
    .await;
}

// ────────────────────────────────────────────────────────────────────────────
// Cross-client folder & chat-folder broadcast sync
// ────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn folder_open_endpoints_broadcast_folder_upsert() {
    use codeg_lib::web::event_bridge::FOLDER_CHANGED_EVENT;

    let (server, state, _data, _static) = build_test_server_with_state().await;
    let mut rx = state.event_broadcaster.subscribe();

    // 1. POST /api/open_folder broadcasts folder://changed Upsert.
    let open_resp = server
        .post("/api/open_folder")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({ "path": "/tmp/codeg-api-open-folder" }))
        .await;
    assert_eq!(open_resp.status_code(), 200, "body: {}", open_resp.text());
    let root: Value = open_resp.json();
    let root_id = root["id"].as_i64().expect("root folder id");

    let evt = rx
        .try_recv()
        .expect("POST /api/open_folder must broadcast folder://changed");
    assert_eq!(evt.channel, FOLDER_CHANGED_EVENT);
    assert_eq!(evt.payload["kind"], "upsert");
    assert_eq!(evt.payload["folder"]["id"], root_id);
    assert_eq!(evt.payload["folder"]["path"], "/tmp/codeg-api-open-folder");

    // 2. POST /api/open_worktree_folder broadcasts folder://changed Upsert with parent_id.
    let wt_resp = server
        .post("/api/open_worktree_folder")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({
            "path": "/tmp/codeg-api-open-worktree",
            "sourceFolderId": root_id,
        }))
        .await;
    assert_eq!(wt_resp.status_code(), 200, "body: {}", wt_resp.text());
    let wt: Value = wt_resp.json();
    let wt_id = wt["id"].as_i64().expect("worktree folder id");

    let evt = rx
        .try_recv()
        .expect("POST /api/open_worktree_folder must broadcast folder://changed");
    assert_eq!(evt.channel, FOLDER_CHANGED_EVENT);
    assert_eq!(evt.payload["kind"], "upsert");
    assert_eq!(evt.payload["folder"]["id"], wt_id);
    assert_eq!(evt.payload["folder"]["parent_id"], root_id);

    // 3. Close then reopen via POST /api/open_folder_by_id broadcasts folder://changed Upsert.
    codeg_lib::db::service::folder_service::set_folder_open(&state.db.conn, root_id as i32, false)
        .await
        .expect("close root");
    let reopen_resp = server
        .post("/api/open_folder_by_id")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({ "folderId": root_id }))
        .await;
    assert_eq!(
        reopen_resp.status_code(),
        200,
        "body: {}",
        reopen_resp.text()
    );

    let evt = rx
        .try_recv()
        .expect("POST /api/open_folder_by_id must broadcast folder://changed");
    assert_eq!(evt.channel, FOLDER_CHANGED_EVENT);
    assert_eq!(evt.payload["kind"], "upsert");
    assert_eq!(evt.payload["folder"]["id"], root_id);
}

#[tokio::test]
async fn create_chat_conversation_endpoint_broadcasts_folder_before_conversation() {
    use codeg_lib::web::event_bridge::{CONVERSATION_CHANGED_EVENT, FOLDER_CHANGED_EVENT};

    let (server, state, _data, _static) = build_test_server_with_state().await;
    let mut rx = state.event_broadcaster.subscribe();

    let resp = server
        .post("/api/create_chat_conversation")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({
            "agentType": "claude_code",
            "title": "Mobile chat",
        }))
        .await;
    assert_eq!(resp.status_code(), 200, "body: {}", resp.text());
    let body: Value = resp.json();
    let folder_id = body["folderId"].as_i64().expect("folderId");
    let conversation_id = body["conversationId"].as_i64().expect("conversationId");

    let first = rx
        .try_recv()
        .expect("folder://changed must precede conversation://changed");
    assert_eq!(first.channel, FOLDER_CHANGED_EVENT);
    assert_eq!(first.payload["kind"], "upsert");
    assert_eq!(first.payload["folder"]["id"], folder_id);
    assert_eq!(first.payload["folder"]["kind"], "chat");

    let second = rx
        .try_recv()
        .expect("conversation://changed must follow folder://changed");
    assert_eq!(second.channel, CONVERSATION_CHANGED_EVENT);
    assert_eq!(second.payload["kind"], "upsert");
    assert_eq!(second.payload["summary"]["id"], conversation_id);
    assert_eq!(second.payload["summary"]["folder_id"], folder_id);
    assert_eq!(second.payload["summary"]["kind"], "chat");

    assert!(rx.try_recv().is_err(), "no unexpected trailing events");
}

// ────────────────────────────────────────────────────────────────────────────
// Multimodal message body limits (> Axum's 2 MiB default)
// ────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn multimodal_message_routes_accept_bodies_larger_than_axum_default_2mib() {
    let (server, _data, _static) = build_test_server().await;

    // Simulate four attached base64 images totaling ~3 MiB — larger than Axum's
    // 2 MiB DefaultBodyLimit, well within MESSAGE_BODY_LIMIT (96 MiB).
    let image_chunk = "A".repeat(768 * 1024);
    let blocks: Vec<Value> = (0..4)
        .map(|_| {
            json!({
                "type": "image",
                "data": image_chunk,
                "mime_type": "image/png",
            })
        })
        .collect();

    let pa_resp = server
        .post("/api/personal_agent_send")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({
            "text": "four attached images",
            "blocks": blocks,
        }))
        .await;
    assert_ne!(
        pa_resp.status_code(),
        413,
        "personal_agent_send must not reject >2 MiB body with 413: {}",
        pa_resp.text()
    );

    let acp_resp = server
        .post("/api/acp_prompt")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({
            "connectionId": "missing-conn",
            "blocks": blocks,
        }))
        .await;
    assert_ne!(
        acp_resp.status_code(),
        413,
        "acp_prompt must not reject >2 MiB body with 413: {}",
        acp_resp.text()
    );

    let acp_send_resp = server
        .post("/api/acp_send_prompt")
        .add_header("authorization", format!("Bearer {TEST_TOKEN}"))
        .json(&json!({
            "connectionId": "missing-conn",
            "blocks": blocks,
            "clientMessageId": "msg-large-1",
        }))
        .await;
    assert_ne!(
        acp_send_resp.status_code(),
        413,
        "acp_send_prompt must not reject >2 MiB body with 413: {}",
        acp_send_resp.text()
    );
}
