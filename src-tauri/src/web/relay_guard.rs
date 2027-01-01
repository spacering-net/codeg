//! Which way a request came in, and what a request that came in through a
//! relay may not reach.
//!
//! A device paired over a relay drives the app like a direct-access browser
//! does, with one exception: it never manages access itself. It cannot pair
//! further devices or approve pairings, change the relays or the SpaceRing
//! account this computer is registered with, or read or change the other ways
//! in (the direct-access token, command-line access) — any of which would let
//! it keep a way in after the person at this computer removes it. Nor does it
//! read a stored key, which would be of use without this computer.
//!
//! The one sanctioned exception: the Codeg app may add direct access for
//! itself (`POST /api/native/direct-route`, `web::handlers::native_routes`),
//! and group the direct device it already holds with itself
//! (`POST /api/native/group`). Either way the direct device is in its device
//! group (`web::device_groups`), so removing the phone removes that way in
//! too, and it cannot outlive the removal.

use axum::extract::Request;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::app_error::AppCommandError;

/// Which way a request reached the app router. Every router built by
/// `web::router::build_app_router` inserts it into the request's extensions.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RequestChannel {
    /// The web service's own listener (direct access), or codeg-server's.
    Direct,
    /// A relay tunnel (`web::runtime::build_relay_router`).
    Relay,
}

/// The `Host` the relay bridge gives every request it forwards. `.invalid`
/// can never be a real name, so neither the bridge for dev servers
/// (`browser_bridge::route_by_host`, which only claims names it handed out or
/// that carry a port) nor anything else mistakes it for one of its own.
pub const RELAY_HOST: &str = "relay.invalid";

/// Routes refused with 403 to a request that came in through a relay. Paths
/// as the router sees them; a trailing `*` matches every path starting with
/// what comes before it.
pub const RELAY_FORBIDDEN_ROUTES: &[&str] = &[
    // Relay access itself: the relays this computer uses, the SpaceRing
    // switch, pairing and its approvals, the paired devices, the host
    // identity. Only the person at this computer decides who gets in. The
    // prefix also covers commands added to the group later.
    "/api/relay_*",
    // The SpaceRing account of this computer (the desktop's `srn_*` sign-in,
    // codeg-server's instance login `srn_instance_*`): which account it is,
    // and which scopes it grants, decide who may register this computer with
    // the hosted relay. A prefix, so account commands added later are refused
    // too; `srn_asset` and `srn_account_summary` are let through below.
    "/api/srn_*",
    // Codeg Web's SpaceRing sign-in for direct-access browsers: session
    // cookies and the OAuth callback, meaningless and unwanted in a tunnel.
    "/api/account/srn",
    "/api/account/srn/*",
    "/auth/srn/*",
    // Direct access (the web service). Its status and its saved settings
    // carry the access token, and start / stop / settings open, close or
    // re-key a second way in that would outlive this device's removal. The
    // port probe and the count of connected browsers only serve that
    // settings page, which a relayed app does not show.
    "/api/get_web_server_status",
    "/api/get_web_service_config",
    "/api/update_web_service_config",
    "/api/start_web_server",
    "/api/stop_web_server",
    "/api/probe_web_service_port",
    "/api/web_service_*",
    // Direct access's devices: adding one would hand out a token that
    // outlives this device's removal, and listing or removing them is the
    // business of the person at this computer and the browsers themselves.
    // The prefix covers pairing by code too (the dialog's hold on the code,
    // the answers to the devices that scanned it).
    "/api/direct_devices_*",
    // The Codeg app's direct-access pairing (no token, the scanned code is
    // the credential): only ever over direct access itself.
    "/api/direct/pair",
    // Command-line access: turning it on opens a loopback listener and
    // publishes a token for it; its status names where that token is.
    "/api/cli_access_*",
    // A model provider's key as it is stored. Every other answer masks keys.
    "/api/model_provider_reveal_key",
];

/// Paths a [`RELAY_FORBIDDEN_ROUTES`] prefix would match that are allowed
/// anyway. Exact paths only.
pub const RELAY_ALLOWED_ROUTES: &[&str] = &[
    // The Harness catalog's image proxy (avatars and icons from
    // SpaceRing): no account, no credentials, just pictures.
    "/api/srn_asset",
    // Who this computer is signed in to SpaceRing as, and whether SpaceRing
    // confirmed it — what the account's own event already tells every
    // socket, a relayed one included. No authorization page, no scopes, no
    // problem; it changes nothing, and says the account is managed on the
    // computer.
    "/api/srn_account_summary",
];

/// The routes whose uploads the relay Shell sends itself (`shellUpload`),
/// streamed in slices rather than through its service worker, so their body
/// limits are not bound by `codeg_relay_proto::SW_MAX_REQUEST_BODY`.
pub const SHELL_UPLOAD_ROUTES: &[&str] = &[
    "/api/upload_attachment",
    "/api/upload_workspace_file",
    "/api/backup_upload",
];

/// The detail of the 403, for clients that want to tell it apart.
pub const RELAY_FORBIDDEN_DETAIL: &str = "relay_forbidden";

/// The path a route check should look at: percent-decoded, without empty or
/// `.` segments, lower-cased. The router itself matches the raw path, so a
/// spelling it would not route is harmless either way; this just makes sure
/// no spelling of a refused route slips past.
fn normalize(path: &str) -> String {
    let decoded = percent_encoding::percent_decode_str(path).decode_utf8_lossy();
    let segments: Vec<&str> = decoded
        .split('/')
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .collect();
    format!("/{}", segments.join("/")).to_ascii_lowercase()
}

fn matches(pattern: &str, path: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => path.starts_with(prefix),
        None => path == pattern,
    }
}

/// Whether a request for `path` that came in through a relay is refused.
pub fn is_relay_forbidden(path: &str) -> bool {
    let candidates = [path.to_string(), normalize(path)];
    candidates.iter().any(|candidate| {
        !RELAY_ALLOWED_ROUTES.contains(&candidate.as_str())
            && RELAY_FORBIDDEN_ROUTES
                .iter()
                .any(|pattern| matches(pattern, candidate))
    })
}

/// Middleware of the relay router: refuses [`RELAY_FORBIDDEN_ROUTES`] before
/// routing, authentication or anything else runs.
pub async fn refuse_relay_forbidden(request: Request, next: Next) -> Response {
    if is_relay_forbidden(request.uri().path()) {
        return AppCommandError::permission_denied("Not available through a relay")
            .with_detail(RELAY_FORBIDDEN_DETAIL)
            .into_response();
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::http::StatusCode;
    use axum::routing::{get, post};
    use axum::Router;
    use axum_test::TestServer;
    use serde_json::{json, Value};

    use super::*;
    use crate::app_state::AppState;
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::web::browser_bridge::HostPattern;
    use crate::web::runtime::{build_relay_router, SharedWebRuntime};
    use crate::web::shutdown::ShutdownSignal;

    /// Every command of the remote-access client (`src/lib/remote-access/api.ts`).
    fn remote_access_commands() -> Vec<String> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../src/lib/remote-access/api.ts"
        );
        let source = std::fs::read_to_string(path).expect("read remote-access api.ts");
        let mut names = Vec::new();
        let mut rest = source.as_str();
        while let Some(at) = rest.find(".call(") {
            rest = &rest[at + ".call(".len()..];
            let quoted = rest.trim_start();
            if let Some(body) = quoted.strip_prefix('"') {
                if let Some(end) = body.find('"') {
                    names.push(body[..end].to_string());
                }
            }
        }
        names
    }

    #[test]
    fn prefixes_and_exact_paths() {
        assert!(is_relay_forbidden("/api/relay_get_status"));
        assert!(is_relay_forbidden("/api/relay_anything_added_later"));
        assert!(is_relay_forbidden("/api/srn_instance_begin_login"));
        assert!(is_relay_forbidden("/api/srn_instance_complete"));
        assert!(is_relay_forbidden("/api/srn_account"));
        assert!(is_relay_forbidden("/api/srn_sign_in"));
        assert!(is_relay_forbidden("/api/account/srn"));
        assert!(is_relay_forbidden("/api/account/srn/login"));
        assert!(is_relay_forbidden("/auth/srn/callback"));
        assert!(is_relay_forbidden("/api/get_web_server_status"));
        assert!(is_relay_forbidden("/api/update_web_service_config"));
        assert!(is_relay_forbidden("/api/web_service_online_clients"));
        assert!(is_relay_forbidden("/api/cli_access_set_enabled"));
        assert!(is_relay_forbidden("/api/model_provider_reveal_key"));
        for name in [
            "direct_devices_list",
            "direct_devices_register",
            "direct_devices_remove",
            "direct_devices_remove_all",
            "direct_devices_pairing_start",
            "direct_devices_pairing_cancel",
            "direct_devices_list_approvals",
            "direct_devices_decide_approval",
            "direct/pair",
        ] {
            assert!(is_relay_forbidden(&format!("/api/{name}")), "{name}");
        }

        // Exact entries are exact.
        assert!(!is_relay_forbidden("/api/get_web_server_status_extra"));
        // Let through on purpose.
        assert!(!is_relay_forbidden("/api/srn_asset"));
        assert!(!is_relay_forbidden("/api/srn_account_summary"));
        // …and exactly: what the account's prefix covers stays refused.
        for path in [
            "/api/srn_account",
            "/api/srn_account_summary_extra",
            "/api/srn_account_summary/x",
            "/api/srn_sign_out",
            "/api/srn_cancel_sign_in",
            "/api/srn_check_online",
            "/api/srn_instance_begin_login",
            "/api/srn_instance_complete",
        ] {
            assert!(is_relay_forbidden(path), "{path} must be refused");
        }
        // Ordinary app routes.
        for path in [
            "/",
            "/workspace",
            "/api/health",
            "/api/list_conversations",
            "/api/acp_prompt",
            "/api/upload_attachment",
            "/api/cli_run_start",
            "/api/list_model_providers",
            "/api/model_provider_test",
            "/api/model_provider_delete_impact",
            // Web Push is a relayed device's own business: only a tunnel
            // carries the device id it needs.
            "/api/push_get_status",
            "/api/push_vapid_key",
            "/api/push_subscribe",
            "/api/push_unsubscribe",
            "/api/push_settings",
            "/api/push_test",
            "/ws/events",
            "/_next/static/chunks/app.js",
        ] {
            assert!(!is_relay_forbidden(path), "{path} must pass");
        }
    }

    #[test]
    fn other_spellings_of_a_refused_route_are_refused() {
        for path in [
            "/api//relay_get_status",
            "/api/relay_get_status/",
            "/api/./relay_get_status",
            "/api/%72elay_get_status",
            "/API/Relay_Get_Status",
            "//auth/srn/callback",
            "/api/get_web_server_status/",
        ] {
            assert!(is_relay_forbidden(path), "{path} must be refused");
        }
    }

    #[test]
    fn every_remote_access_command_is_refused_through_a_relay() {
        let names = remote_access_commands();
        assert!(names.len() >= 15, "found only {names:?} in api.ts");
        for name in &names {
            assert!(
                is_relay_forbidden(&format!("/api/{name}")),
                "`{name}` must be refused through a relay"
            );
        }
    }

    /// Each command of the remote-access client is a route here and a Tauri
    /// command, under the same name.
    #[test]
    fn every_remote_access_command_is_registered() {
        let root = env!("CARGO_MANIFEST_DIR");
        let read = |path: &str| std::fs::read_to_string(format!("{root}/{path}")).unwrap();
        let router = read("src/web/router.rs");
        let commands = read("src/invoke_handler.rs");
        for name in remote_access_commands() {
            assert!(
                router.contains(&format!("\"/{name}\"")),
                "`{name}` has no route in web/router.rs"
            );
            assert!(
                commands.contains(&format!("::{name},")),
                "`{name}` is not a Tauri command in invoke_handler.rs"
            );
        }
    }

    #[test]
    fn the_relay_host_is_never_a_bridge_name() {
        for raw in [
            "auto",
            "{port}.invalid",
            "relay{port}.invalid",
            "p{port}-x.invalid",
        ] {
            let pattern = HostPattern::parse(raw).expect(raw);
            assert_eq!(pattern.target_of(RELAY_HOST), None, "{raw}");
        }
    }

    /// The handler modules `router.rs` merges in with their own `routes()`,
    /// each with the decision that a relayed device reaches all of them: they
    /// manage agents and read conversations, not who may reach this computer
    /// (DESIGN §8A "Phone and relay").
    const REACHABLE_ROUTE_MODULES: &[&str] = &[
        "sources",
        "agent_readiness",
        "agent_auth",
        "agent_trust",
        "conversation_search",
        "conversation_source",
        "conversation_stop",
        "history_transcript",
        "onboarding",
        "transcript",
    ];

    fn read_web_source(name: &str) -> String {
        let path = format!("{}/src/web/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {path}: {err}"))
    }

    /// Every module `router.rs` merges as `handlers::<module>::routes()`.
    fn merged_route_modules() -> Vec<String> {
        read_web_source("router.rs")
            .split(".merge(handlers::")
            .skip(1)
            .filter_map(|rest| rest.split_once("::routes()"))
            .map(|(module, _)| module.to_string())
            .collect()
    }

    /// The paths a handler module's own `routes()` registers.
    fn routes_of_module(module: &str) -> Vec<String> {
        let source = read_web_source(&format!("handlers/{module}.rs"));
        let code = source.split("#[cfg(test)]").next().unwrap_or_default();
        code.split(".route(")
            .skip(1)
            .map(|rest| {
                let route = rest
                    .trim_start()
                    .strip_prefix('"')
                    .and_then(|rest| rest.split('"').next())
                    .unwrap_or_else(|| panic!("{module}: a route without a literal path"));
                format!("/api{route}")
            })
            .collect()
    }

    /// A module merged into the router needs a decision above, and every
    /// route it has, or gets later, then answers through the real relay
    /// router. Asked with GET, which these POST routes refuse with 405: the
    /// request got past the guard and the token to a route that exists, and
    /// no handler ran.
    #[tokio::test]
    async fn every_agent_management_route_is_reachable_through_a_relay() {
        let mut merged = merged_route_modules();
        merged.sort();
        let mut decided = REACHABLE_ROUTE_MODULES.to_vec();
        decided.sort_unstable();
        assert_eq!(
            merged, decided,
            "decide whether a relayed device may reach a module's routes: list it in \
             REACHABLE_ROUTE_MODULES, or refuse it in RELAY_FORBIDDEN_ROUTES with a test"
        );

        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let static_dir = dir.path().join("static");
        std::fs::create_dir_all(&static_dir).unwrap();
        std::fs::write(static_dir.join("index.html"), "<html>index</html>").unwrap();
        let runtime = SharedWebRuntime {
            state: Arc::new(AppState::new_for_test(db, dir.path().join("app"))),
            static_dir,
        };
        let router = build_relay_router(
            &runtime,
            "internal-relay-token".to_string(),
            Arc::new(ShutdownSignal::new()),
        );
        let server = TestServer::new(router).unwrap();

        let mut routes = Vec::new();
        for module in REACHABLE_ROUTE_MODULES {
            routes.extend(routes_of_module(module));
        }
        for expected in [
            "/api/source_add_login",
            "/api/agent_readiness_run_update",
            "/api/agent_auth_sign_out",
            "/api/agent_trust_revoke",
            "/api/conversation_history_transcript",
            "/api/onboarding_state",
            "/api/conversation_transcript_snapshot",
            "/api/conversation_request_respond",
        ] {
            assert!(
                routes.iter().any(|route| route == expected),
                "{expected} is not among {routes:?}"
            );
        }
        for route in &routes {
            assert!(!is_relay_forbidden(route), "{route} is refused through a relay");
            let answer = server
                .get(route)
                .authorization_bearer("internal-relay-token")
                .await;
            assert_eq!(
                answer.status_code(),
                StatusCode::METHOD_NOT_ALLOWED,
                "{route}"
            );
        }
    }

    async fn guarded_server() -> TestServer {
        let app = Router::new()
            .route("/api/relay_get_status", post(|| async { "reached" }))
            .route("/api/srn_asset", post(|| async { "reached" }))
            .route("/api/list_folders", post(|| async { "reached" }))
            .route("/auth/srn/callback", get(|| async { "reached" }))
            .layer(axum::middleware::from_fn(refuse_relay_forbidden));
        TestServer::new(app).unwrap()
    }

    #[tokio::test]
    async fn the_guard_answers_403_json_and_lets_the_rest_through() {
        let server = guarded_server().await;

        let refused = server.post("/api/relay_get_status").await;
        assert_eq!(refused.status_code(), StatusCode::FORBIDDEN);
        let body: Value = refused.json();
        assert_eq!(body["code"], "permission_denied");
        assert_eq!(body["detail"], RELAY_FORBIDDEN_DETAIL);

        let refused = server.get("/auth/srn/callback").await;
        assert_eq!(refused.status_code(), StatusCode::FORBIDDEN);

        for path in ["/api/srn_asset", "/api/list_folders"] {
            let passed = server.post(path).await;
            assert_eq!(passed.status_code(), StatusCode::OK, "{path}");
            assert_eq!(passed.text(), "reached");
        }
    }

    /// The real relay router: its own token, the guard in front of it.
    #[tokio::test]
    async fn the_relay_router_takes_its_own_token_and_refuses_management() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let static_dir = dir.path().join("static");
        std::fs::create_dir_all(&static_dir).unwrap();
        std::fs::write(static_dir.join("index.html"), "<html>index</html>").unwrap();
        let runtime = SharedWebRuntime {
            state: Arc::new(AppState::new_for_test(db, dir.path().join("app"))),
            static_dir,
        };
        let router = build_relay_router(
            &runtime,
            "internal-relay-token".to_string(),
            Arc::new(ShutdownSignal::new()),
        );
        let server = TestServer::new(router).unwrap();

        let ok = server
            .post("/api/health")
            .authorization_bearer("internal-relay-token")
            .json(&json!({}))
            .await;
        assert_eq!(ok.status_code(), StatusCode::OK);

        let unauthorized = server.post("/api/health").json(&json!({})).await;
        assert_eq!(unauthorized.status_code(), StatusCode::UNAUTHORIZED);

        for path in [
            "/api/relay_get_status",
            "/api/get_web_server_status",
            "/api/get_web_service_config",
            "/api/cli_access_status",
            "/api/model_provider_reveal_key",
            "/api/web_service_online_clients",
            "/api/direct_devices_list",
            "/api/direct_devices_register",
            "/api/direct_devices_remove",
            "/api/direct_devices_remove_all",
            "/api/direct_devices_pairing_start",
            "/api/direct_devices_decide_approval",
            "/api/direct/pair",
        ] {
            let refused = server
                .post(path)
                .authorization_bearer("internal-relay-token")
                .json(&json!({}))
                .await;
            assert_eq!(refused.status_code(), StatusCode::FORBIDDEN, "{path}");
        }
        // The app's pairing takes no token, and through a relay it is
        // refused either way, its probe included.
        for path in ["/api/direct/pair", "/api/direct/pair/", "/api/Direct/Pair"] {
            let refused = server.get(path).await;
            assert_eq!(refused.status_code(), StatusCode::FORBIDDEN, "{path}");
        }
        let refused = server
            .post("/api/direct/pair")
            .json(&json!({ "code": "x", "name": "Codeg iOS" }))
            .await;
        assert_eq!(refused.status_code(), StatusCode::FORBIDDEN);

        // Refused before authentication: a request without the token learns
        // nothing more than one with it.
        let refused = server.post("/api/relay_get_status").await;
        assert_eq!(refused.status_code(), StatusCode::FORBIDDEN);

        // The SpaceRing account: its summary reads, read-only; the account
        // itself and everything that changes it stay out of reach.
        let summary = server
            .post("/api/srn_account_summary")
            .authorization_bearer("internal-relay-token")
            .json(&json!({}))
            .await;
        assert_eq!(summary.status_code(), StatusCode::OK);
        let body: Value = summary.json();
        assert_eq!(body["manage"], "onComputer");
        assert!(body.get("authorizationUrl").is_none());
        assert!(body.get("relayScope").is_none());
        for path in [
            "/api/srn_account",
            "/api/srn_sign_out",
            "/api/srn_cancel_sign_in",
            "/api/srn_check_online",
            "/api/srn_instance_begin_login",
            "/api/srn_instance_complete",
        ] {
            let refused = server
                .post(path)
                .authorization_bearer("internal-relay-token")
                .json(&json!({}))
                .await;
            assert_eq!(refused.status_code(), StatusCode::FORBIDDEN, "{path}");
        }
    }

    /// Widens either an integer limit or the protocol constant, whatever
    /// integer type each has, for comparing them.
    fn widen<T>(value: T) -> u128
    where
        T: TryInto<u128>,
        T::Error: std::fmt::Debug,
    {
        value.try_into().expect("a body limit fits in u128")
    }

    /// The body limit of each `.layer(DefaultBodyLimit::…)` in `router.rs`,
    /// with the route it sits on: `Some(argument)` for `max(argument)`,
    /// `None` for `disable()`.
    fn body_limits_in_router() -> Vec<(String, Option<String>)> {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/web/router.rs");
        let source = std::fs::read_to_string(path).expect("read web/router.rs");
        let needle = concat!("DefaultBodyLimit", "::");
        let mut found = Vec::new();
        let mut offset = 0;
        while let Some(at) = source[offset..].find(needle) {
            let start = offset + at;
            offset = start + needle.len();
            let line_start = source[..start].rfind('\n').map_or(0, |i| i + 1);
            if source[line_start..start].trim_start().starts_with("//") {
                continue;
            }
            let route_at = source[..start]
                .rfind(".route(")
                .expect("a body limit outside any route");
            let route = source[route_at..]
                .split('"')
                .nth(1)
                .expect("the route's path")
                .to_string();
            let call = &source[offset..];
            let limit = if call.starts_with("disable()") {
                None
            } else {
                let argument = call
                    .strip_prefix("max(")
                    .and_then(|args| args.split(')').next())
                    .expect("max(…) or disable()");
                let argument: String = argument.chars().filter(|c| !c.is_whitespace()).collect();
                Some(argument.trim_end_matches(',').to_string())
            };
            found.push((format!("/api{route}"), limit));
        }
        found
    }

    /// A request the Shell's service worker forwards may be up to
    /// `SW_MAX_REQUEST_BODY`; every route not uploaded with `shellUpload`
    /// must accept no more than that, or it would work on direct access and
    /// fail through a relay.
    #[test]
    fn body_limits_fit_through_the_shell_service_worker() {
        let sw_max = widen(codeg_relay_proto::SW_MAX_REQUEST_BODY);
        let named: &[(&str, usize)] = &[
            (
                "upload_attachment_body_limit",
                crate::web::router::UPLOAD_ATTACHMENT_BODY_LIMIT,
            ),
            ("message_body_limit", crate::web::router::MESSAGE_BODY_LIMIT),
            (
                "BACKGROUND_SET_BODY_LIMIT",
                crate::web::router::BACKGROUND_SET_BODY_LIMIT,
            ),
            (
                "handlers::forge::WEBHOOK_BODY_LIMIT",
                crate::web::handlers::forge::WEBHOOK_BODY_LIMIT,
            ),
            (
                "handlers::voice::VOICE_APPEND_BODY_LIMIT",
                crate::web::handlers::voice::VOICE_APPEND_BODY_LIMIT,
            ),
        ];

        let limits = body_limits_in_router();
        assert!(limits.len() >= 5, "found only {limits:?}");
        for (route, limit) in &limits {
            let shell_upload = SHELL_UPLOAD_ROUTES.contains(&route.as_str());
            match limit {
                None => assert!(
                    shell_upload,
                    "{route} disables its body limit but is not a shellUpload route"
                ),
                Some(argument) => {
                    let value = named
                        .iter()
                        .find(|(name, _)| *name == argument.as_str())
                        .map(|(_, value)| *value)
                        .unwrap_or_else(|| {
                            panic!(
                                "{route}: body limit `{argument}` must be a named constant \
                                 listed in this test"
                            )
                        });
                    assert!(
                        shell_upload || widen(value) <= sw_max,
                        "{route}: body limit {value} exceeds SW_MAX_REQUEST_BODY {sw_max}"
                    );
                }
            }
        }
        // Every shellUpload route is actually in the router.
        for route in SHELL_UPLOAD_ROUTES {
            assert!(
                limits.iter().any(|(found, _)| found == route),
                "{route} has no body limit of its own in router.rs"
            );
        }

        // Routers merged in from elsewhere: `codeg-cli`'s start (a prompt plus
        // 256KiB of JSON around it, `cli_run::http`) and the SpaceRing
        // sign-in's 4KiB bodies.
        assert!(widen(crate::cli_run::service::MAX_PROMPT_BYTES + 256 * 1024) <= sw_max);
        assert!(widen(4096_usize) <= sw_max);
    }
}
