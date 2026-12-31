use std::sync::Arc;

use axum::{
    extract::{DefaultBodyLimit, Extension},
    http::{header, HeaderValue, StatusCode, Uri},
    middleware::{self, Next},
    response::IntoResponse,
    routing::{any, get, post},
    Json, Router,
};

use crate::web::upload_limit::{
    message_body_limit, upload_attachment_body_limit, DEFAULT_MESSAGE_BODY_LIMIT,
    UPLOAD_ATTACHMENT_MULTIPART_OVERHEAD, UPLOAD_MAX_BYTES,
};
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};

use super::relay_guard::RequestChannel;
use super::shutdown::ShutdownSignal;
use super::{auth, handlers, ws};
use crate::app_state::AppState;
use tracing::Instrument;

/// Default body limit of `upload_attachment`. `UPLOAD_MAX_BYTES` is the *file
/// payload* default; the raw multipart body also carries boundary markers, the
/// `Content-Disposition` headers, and the `session_id` field — ~256-512 bytes
/// of overhead. Without a limit of its own, axum's default 2MiB body limit
/// would reject anything bigger before the handler ever sees a chunk. Padded
/// by 64KiB so the handler's own chunk-summing check (in `files.rs`) stays the
/// authoritative size boundary. Overridable at runtime via
/// `CODEG_UPLOAD_MAX_FILE_BYTES`.
pub const UPLOAD_ATTACHMENT_BODY_LIMIT: usize =
    UPLOAD_MAX_BYTES as usize + UPLOAD_ATTACHMENT_MULTIPART_OVERHEAD;

/// Default body limit for JSON endpoints that carry multimodal `blocks`
/// (`/api/personal_agent_send`, `/api/acp_prompt`, `/api/acp_send_prompt`,
/// `/api/submit_session_feedback`, and work-task endpoints). Stays within
/// `SW_MAX_REQUEST_BODY` (100 MiB) by default; overridable via
/// `CODEG_MAX_MESSAGE_BODY_BYTES`.
pub const MESSAGE_BODY_LIMIT: usize = DEFAULT_MESSAGE_BODY_LIMIT;

/// Body limit of `background_set`. A 64MiB image becomes ~85.4MiB once
/// base64-encoded and wrapped in the JSON envelope; axum's default 2MiB body
/// limit would 413 any real photo before the handler runs. This covers the
/// advertised ceiling; `backgrounds::validate_background` stays the
/// authoritative size boundary on the decoded bytes.
///
/// Every limit here that is not a `shellUpload` route must stay within what
/// the relay Shell's service worker forwards (`SW_MAX_REQUEST_BODY`); a test
/// in `relay_guard` holds every route to that.
pub const BACKGROUND_SET_BODY_LIMIT: usize = 96 * 1024 * 1024;

/// What one instance of the app router is built from.
pub struct AppRouterConfig {
    pub state: Arc<AppState>,
    /// The access check every protected route and WebSocket takes.
    pub auth: auth::WebAuth,
    pub static_dir: std::path::PathBuf,
    /// Ends this router's live WebSockets. Each router has its own: stopping
    /// the web service must not end the sockets a relay tunnel carries, nor
    /// the other way round.
    pub shutdown_signal: Arc<ShutdownSignal>,
    /// Codeg Web's SRN sign-in; `None` answers "not enabled".
    pub srn_web: Option<Arc<crate::srn::web::SrnWeb>>,
    /// Inserted into every request, so handlers can tell a direct-access
    /// browser from a device that came in through a relay.
    pub channel: RequestChannel,
}

/// Token-only authentication: the desktop app's web service and the tests.
pub fn build_router(
    state: Arc<AppState>,
    token: String,
    static_dir: std::path::PathBuf,
    shutdown_signal: Arc<ShutdownSignal>,
) -> Router {
    build_router_with_proxy_auth(state, token, None, static_dir, shutdown_signal)
}

/// `proxy_auth` turns on the opt-in proxy-JWT authentication beside the
/// token (`CODEG_AUTH=proxy-jwt`, standalone `codeg-server` only); `None` is
/// the same as `build_router`.
pub fn build_router_with_proxy_auth(
    state: Arc<AppState>,
    token: String,
    proxy_auth: Option<Arc<super::proxy_auth::ProxyJwtAuth>>,
    static_dir: std::path::PathBuf,
    shutdown_signal: Arc<ShutdownSignal>,
) -> Router {
    build_router_with_srn(
        state,
        token,
        proxy_auth,
        static_dir,
        shutdown_signal,
        crate::srn::web::installed(),
    )
}

/// [`build_router_with_proxy_auth`] with Codeg Web's SRN sign-in given
/// rather than the one this process set up (`srn::web::installed`); `None`
/// answers "not enabled".
pub fn build_router_with_srn(
    state: Arc<AppState>,
    token: String,
    proxy_auth: Option<Arc<super::proxy_auth::ProxyJwtAuth>>,
    static_dir: std::path::PathBuf,
    shutdown_signal: Arc<ShutdownSignal>,
    srn_web: Option<Arc<crate::srn::web::SrnWeb>>,
) -> Router {
    // The direct-access listener is up from here: its unused-hour count
    // (and the device sweeps) follow this router's lifetime.
    super::direct_devices::DirectDevices::global().note_listener(&state.db.conn, &shutdown_signal);
    build_app_router(AppRouterConfig {
        state,
        auth: auth::WebAuth {
            token,
            proxy: proxy_auth,
        },
        static_dir,
        shutdown_signal,
        srn_web,
        channel: RequestChannel::Direct,
    })
}

/// The app router: the API, the event WebSocket, the static pages. The web
/// service (direct access) and every relay tunnel each build their own from
/// the same runtime; see `web::runtime::build_relay_router` for the relay's.
pub fn build_app_router(config: AppRouterConfig) -> Router {
    let AppRouterConfig {
        state,
        auth: web_auth,
        static_dir,
        shutdown_signal,
        srn_web,
        channel,
    } = config;

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    let web_auth_for_ws = web_auth.clone();
    let web_auth_for_srn = web_auth.clone();
    let token_for_cli_hello = web_auth.token.clone();
    let upload_attachment_body_limit = upload_attachment_body_limit();
    let message_body_limit = message_body_limit();

    let api = Router::new()
        .route("/health", post(health_check))
        // Debug endpoint: operator-facing snapshot of `EventBusMetrics`
        // (emit volume, lag/eviction counts, attach decision counts).
        // Sits behind the same auth middleware as every other route.
        .route(
            "/debug/event_metrics",
            get(handlers::event_metrics::get_event_metrics),
        )
        // ─── Conversations ───
        .route(
            "/list_conversations",
            post(handlers::conversations::list_conversations),
        )
        .route(
            "/get_conversation",
            post(handlers::conversations::get_conversation),
        )
        .route(
            "/list_all_conversations",
            post(handlers::conversations::list_all_conversations),
        )
        .route(
            "/list_child_conversations",
            post(handlers::conversations::list_child_conversations),
        )
        .route(
            "/get_delegation_settings",
            post(handlers::delegation::get_delegation_settings),
        )
        .route(
            "/set_delegation_settings",
            post(handlers::delegation::set_delegation_settings),
        )
        .route(
            "/get_codeg_mcp_service_status",
            post(handlers::mcp_service::get_codeg_mcp_service_status),
        )
        .route(
            "/start_codeg_mcp_service",
            post(handlers::mcp_service::start_codeg_mcp_service),
        )
        .route(
            "/set_codeg_mcp_tool_group",
            post(handlers::mcp_service::set_codeg_mcp_tool_group),
        )
        .route(
            "/get_feedback_settings",
            post(handlers::feedback::get_feedback_settings),
        )
        .route(
            "/set_feedback_settings",
            post(handlers::feedback::set_feedback_settings),
        )
        .route(
            "/submit_session_feedback",
            post(handlers::feedback::submit_session_feedback)
                .layer(DefaultBodyLimit::max(message_body_limit)),
        )
        .route(
            "/exchange_session_feedback_handle",
            post(handlers::feedback::exchange_session_feedback_handle),
        )
        .route(
            "/get_question_settings",
            post(handlers::question::get_question_settings),
        )
        .route(
            "/set_question_settings",
            post(handlers::question::set_question_settings),
        )
        .route(
            "/get_session_info_settings",
            post(handlers::session_info::get_session_info_settings),
        )
        .route(
            "/set_session_info_settings",
            post(handlers::session_info::set_session_info_settings),
        )
        .route(
            "/get_browser_tools_settings",
            post(handlers::browser_tools::get_browser_tools_settings),
        )
        .route(
            "/set_browser_tools_settings",
            post(handlers::browser_tools::set_browser_tools_settings),
        )
        .route(
            "/get_computer_tools_settings",
            post(handlers::computer_tools::get_computer_tools_settings),
        )
        .route(
            "/set_computer_tools_settings",
            post(handlers::computer_tools::set_computer_tools_settings),
        )
        .route(
            "/set_computer_tools_enabled",
            post(handlers::computer_tools::set_computer_tools_enabled),
        )
        .route(
            "/set_computer_tools_preferences",
            post(handlers::computer_tools::set_computer_tools_preferences),
        )
        // Computer use itself: answered only by a codeg-server let share the
        // screen it runs on (see `handlers::computer`).
        .route(
            "/computer_available",
            post(handlers::computer::computer_available),
        )
        .route(
            "/computer_status",
            post(handlers::computer::computer_status),
        )
        .route(
            "/computer_request_permission",
            post(handlers::computer::computer_request_permission),
        )
        .route(
            "/computer_open_permission_settings",
            post(handlers::computer::computer_open_permission_settings),
        )
        .route(
            "/computer_reveal_helper",
            post(handlers::computer::computer_reveal_helper),
        )
        .route(
            "/computer_list_shareable_windows",
            post(handlers::computer::computer_list_shareable_windows),
        )
        .route(
            "/computer_window_thumbnail",
            post(handlers::computer::computer_window_thumbnail),
        )
        .route(
            "/computer_share_window",
            post(handlers::computer::computer_share_window),
        )
        .route(
            "/computer_share_windows",
            post(handlers::computer::computer_share_windows),
        )
        .route(
            "/computer_shared_state",
            post(handlers::computer::computer_shared_state),
        )
        .route(
            "/computer_share_app",
            post(handlers::computer::computer_share_app),
        )
        .route(
            "/computer_share_screen",
            post(handlers::computer::computer_share_screen),
        )
        .route(
            "/computer_revoke_all",
            post(handlers::computer::computer_revoke_all),
        )
        .route("/computer_stop", post(handlers::computer::computer_stop))
        .route(
            "/computer_stop_key_status",
            post(handlers::computer::computer_stop_key_status),
        )
        .route(
            "/computer_driver_info",
            post(handlers::computer::computer_driver_info),
        )
        .route(
            "/computer_driver_install",
            post(handlers::computer::computer_driver_install),
        )
        .route(
            "/computer_driver_uninstall",
            post(handlers::computer::computer_driver_uninstall),
        )
        .route(
            "/get_chat_authoring_settings",
            post(handlers::chat_authoring::get_chat_authoring_settings),
        )
        .route(
            "/set_chat_authoring_settings",
            post(handlers::chat_authoring::set_chat_authoring_settings),
        )
        .route(
            "/get_folder_conversation",
            post(handlers::conversations::get_folder_conversation),
        )
        .route(
            "/list_opened_tabs",
            post(handlers::conversations::list_opened_tabs),
        )
        .route(
            "/save_opened_tabs",
            post(handlers::conversations::save_opened_tabs),
        )
        .route(
            "/import_local_conversations",
            post(handlers::conversations::import_local_conversations),
        )
        .route(
            "/scan_importable_sessions",
            post(handlers::conversations::scan_importable_sessions),
        )
        .route(
            "/import_selected_sessions",
            post(handlers::conversations::import_selected_sessions),
        )
        .route("/list_folders", post(handlers::conversations::list_folders))
        .route("/get_stats", post(handlers::conversations::get_stats))
        .route(
            "/get_sidebar_data",
            post(handlers::conversations::get_sidebar_data),
        )
        .route(
            "/create_conversation",
            post(handlers::conversations::create_conversation),
        )
        .route(
            "/create_ask_conversation",
            post(handlers::conversations::create_ask_conversation),
        )
        .route(
            "/list_ask_conversations",
            post(handlers::conversations::list_ask_conversations),
        )
        .route(
            "/list_check_conversations",
            post(handlers::conversations::list_check_conversations),
        )
        .route(
            "/detach_ask_conversation",
            post(handlers::conversations::detach_ask_conversation),
        )
        .route(
            "/create_chat_conversation",
            post(handlers::conversations::create_chat_conversation),
        )
        .route(
            "/create_chat_dir",
            post(handlers::conversations::create_chat_dir),
        )
        .route(
            "/update_conversation_status",
            post(handlers::conversations::update_conversation_status),
        )
        .route(
            "/update_conversation_title",
            post(handlers::conversations::update_conversation_title),
        )
        .route(
            "/update_conversation_pinned",
            post(handlers::conversations::update_conversation_pinned),
        )
        .route(
            "/mark_conversation_read",
            post(handlers::conversations::mark_conversation_read),
        )
        .route(
            "/delete_conversation",
            post(handlers::conversations::delete_conversation),
        )
        .route(
            "/move_conversations",
            post(handlers::conversations::move_conversations),
        )
        // ─── Folders ───
        .route(
            "/load_folder_history",
            post(handlers::folders::load_folder_history),
        )
        .route(
            "/list_open_folders",
            post(handlers::folders::list_open_folders),
        )
        .route(
            "/list_open_folder_details",
            post(handlers::folders::list_open_folder_details),
        )
        .route(
            "/list_all_folder_details",
            post(handlers::folders::list_all_folder_details),
        )
        .route("/get_folder", post(handlers::folders::get_folder))
        .route("/open_folder", post(handlers::folders::open_folder))
        .route("/open_in_code", post(handlers::folders::open_in_code))
        .route(
            "/open_worktree_folder",
            post(handlers::folders::open_worktree_folder),
        )
        .route(
            "/resolve_worktree_folder",
            post(handlers::folders::resolve_worktree_folder),
        )
        .route(
            "/open_folder_in_workspace",
            post(handlers::folders::open_folder_in_workspace),
        )
        .route(
            "/open_folder_by_id",
            post(handlers::folders::open_folder_by_id),
        )
        .route(
            "/remove_folder_from_workspace",
            post(handlers::folders::remove_folder_from_workspace),
        )
        .route(
            "/list_folder_groups",
            post(handlers::folders::list_folder_groups),
        )
        .route(
            "/create_folder_group",
            post(handlers::folders::create_folder_group),
        )
        .route(
            "/update_folder_group",
            post(handlers::folders::update_folder_group),
        )
        .route(
            "/delete_folder_group",
            post(handlers::folders::delete_folder_group),
        )
        .route(
            "/apply_sidebar_layout",
            post(handlers::folders::apply_sidebar_layout),
        )
        .route(
            "/set_folder_group",
            post(handlers::folders::set_folder_group),
        )
        .route(
            "/assistant_list",
            post(handlers::assistants::assistant_list),
        )
        .route(
            "/personal_agent_get",
            post(handlers::personal_agent::personal_agent_get),
        )
        .route(
            "/personal_agent_timeline",
            post(handlers::personal_agent::personal_agent_timeline),
        )
        .route(
            "/personal_agent_timeline_rows",
            post(handlers::personal_agent::personal_agent_timeline_rows),
        )
        .route(
            "/personal_agent_timeline_updated_since",
            post(handlers::personal_agent::personal_agent_timeline_updated_since),
        )
        .route(
            "/personal_agent_items",
            post(handlers::personal_agent::personal_agent_items),
        )
        .route(
            "/personal_agent_dispatches",
            post(handlers::personal_agent::personal_agent_dispatches),
        )
        .route(
            "/personal_agent_files",
            post(handlers::personal_agent::personal_agent_files),
        )
        .route(
            "/personal_agent_stats",
            post(handlers::personal_agent::personal_agent_stats),
        )
        .route(
            "/personal_agent_save",
            post(handlers::personal_agent::personal_agent_save),
        )
        .route(
            "/personal_agent_send",
            post(handlers::personal_agent::personal_agent_send)
                .layer(DefaultBodyLimit::max(message_body_limit)),
        )
        .route(
            "/personal_agent_cancel",
            post(handlers::personal_agent::personal_agent_cancel),
        )
        .route(
            "/personal_agent_message_nudge",
            post(handlers::personal_agent::personal_agent_message_nudge),
        )
        .route(
            "/personal_agent_pr_merge",
            post(handlers::personal_agent::personal_agent_pr_merge),
        )
        .route(
            "/personal_agent_dispatch_hand",
            post(handlers::personal_agent::personal_agent_dispatch_hand),
        )
        .route(
            "/personal_agent_work_retry",
            post(handlers::personal_agent::personal_agent_work_retry),
        )
        .route(
            "/personal_agent_cancel_turn",
            post(handlers::personal_agent::personal_agent_cancel_turn),
        )
        .route(
            "/personal_agent_stop_all",
            post(handlers::personal_agent::personal_agent_stop_all),
        )
        .route(
            "/personal_agent_bots",
            post(handlers::personal_agent::personal_agent_bots),
        )
        .route(
            "/personal_agent_outputs",
            post(handlers::personal_agent::personal_agent_outputs),
        )
        .route(
            "/personal_agent_output_read",
            post(handlers::personal_agent::personal_agent_output_read),
        )
        .route(
            "/personal_agent_roster_act",
            post(handlers::personal_agent::personal_agent_roster_act),
        )
        .route(
            "/personal_agent_turn_steps",
            post(handlers::personal_agent::personal_agent_turn_steps),
        )
        .route(
            "/personal_agent_item_act",
            post(handlers::personal_agent::personal_agent_item_act),
        )
        .route(
            "/personal_agent_item_undo",
            post(handlers::personal_agent::personal_agent_item_undo),
        )
        .route(
            "/personal_agent_presence",
            post(handlers::personal_agent::personal_agent_presence),
        )
        .route(
            "/personal_agent_profile",
            post(handlers::personal_agent::personal_agent_profile),
        )
        .route(
            "/personal_agent_profile_update",
            post(handlers::personal_agent::personal_agent_profile_update),
        )
        .route(
            "/personal_agent_grades",
            post(handlers::personal_agent::personal_agent_grades),
        )
        .route(
            "/personal_agent_history_search",
            post(handlers::personal_agent::personal_agent_history_search),
        )
        .route(
            "/personal_agent_history_status",
            post(handlers::personal_agent::personal_agent_history_status),
        )
        .route(
            "/personal_agent_history_rebuild",
            post(handlers::personal_agent::personal_agent_history_rebuild),
        )
        .route(
            "/personal_agent_today",
            post(handlers::personal_agent::personal_agent_today),
        )
        .route(
            "/personal_agent_activity",
            post(handlers::personal_agent::personal_agent_activity),
        )
        .route(
            "/personal_agent_activity_dismiss",
            post(handlers::personal_agent::personal_agent_activity_dismiss),
        )
        .route(
            "/personal_agent_notice_ignore",
            post(handlers::personal_agent::personal_agent_notice_ignore),
        )
        .route(
            "/notification_prefs_sync",
            post(handlers::personal_agent::notification_prefs_sync),
        )
        .route(
            "/personal_agent_avatar_png",
            post(handlers::personal_agent::personal_agent_avatar_png),
        )
        .route(
            "/personal_agent_card_act",
            post(handlers::personal_agent::personal_agent_card_act),
        )
        .route(
            "/personal_agent_dispatch_stop",
            post(handlers::personal_agent::personal_agent_dispatch_stop),
        )
        .route(
            "/personal_agent_ask_answer",
            post(handlers::personal_agent::personal_agent_ask_answer),
        )
        .route(
            "/personal_agent_conversation_target",
            post(handlers::personal_agent::personal_agent_conversation_target),
        )
        .route(
            "/personal_agent_settings_patch",
            post(handlers::personal_agent::personal_agent_settings_patch),
        )
        .route(
            "/personal_agent_bot_create",
            post(handlers::personal_agent::personal_agent_bot_create),
        )
        .route(
            "/personal_agent_bot_copy",
            post(handlers::personal_agent::personal_agent_bot_copy),
        )
        .route(
            "/personal_agent_bot_impact",
            post(handlers::personal_agent::personal_agent_bot_impact),
        )
        .route(
            "/personal_agent_bot_delete",
            post(handlers::personal_agent::personal_agent_bot_delete),
        )
        .route(
            "/personal_agent_choice_answer",
            post(handlers::personal_agent::personal_agent_choice_answer),
        )
        .route(
            "/personal_agent_meet_projects",
            post(handlers::personal_agent::personal_agent_meet_projects),
        )
        .route(
            "/personal_agent_starter",
            post(handlers::personal_agent::personal_agent_starter),
        )
        .route(
            "/personal_agent_thread",
            post(handlers::personal_agent::personal_agent_thread),
        )
        .route(
            "/personal_agent_compact",
            post(handlers::personal_agent::personal_agent_compact),
        )
        .route(
            "/personal_agent_new_session",
            post(handlers::personal_agent::personal_agent_new_session),
        )
        .route(
            "/personal_agent_resume_auto_compact",
            post(handlers::personal_agent::personal_agent_resume_auto_compact),
        )
        .route(
            "/personal_agent_keepalive",
            post(handlers::personal_agent::personal_agent_keepalive),
        )
        .route(
            "/personal_agent_resend",
            post(handlers::personal_agent::personal_agent_resend),
        )
        .route(
            "/personal_agent_mark_seen",
            post(handlers::personal_agent::personal_agent_mark_seen),
        )
        .route(
            "/personal_agent_notice_act",
            post(handlers::personal_agent::personal_agent_notice_act),
        )
        .route(
            "/personal_agent_routines",
            post(handlers::personal_agent::personal_agent_routines),
        )
        .route(
            "/personal_agent_routine_runs",
            post(handlers::personal_agent::personal_agent_routine_runs),
        )
        .route(
            "/personal_agent_routine_save",
            post(handlers::personal_agent::personal_agent_routine_save),
        )
        .route(
            "/personal_agent_routine_act",
            post(handlers::personal_agent::personal_agent_routine_act),
        )
        .route(
            "/personal_agent_rules",
            post(handlers::personal_agent::personal_agent_rules),
        )
        .route(
            "/personal_agent_rule_reset",
            post(handlers::personal_agent::personal_agent_rule_reset),
        )
        .route(
            "/personal_agent_answer_question",
            post(handlers::personal_agent::personal_agent_answer_question),
        )
        .route(
            "/personal_agent_answer_plan",
            post(handlers::personal_agent::personal_agent_answer_plan),
        )
        .route(
            "/personal_agent_respond_permission",
            post(handlers::personal_agent::personal_agent_respond_permission),
        )
        .route(
            "/personal_agent_file_save",
            post(handlers::personal_agent::personal_agent_file_save),
        )
        .route(
            "/personal_agent_file_delete",
            post(handlers::personal_agent::personal_agent_file_delete),
        )
        .route(
            "/personal_agent_skill_switch",
            post(handlers::personal_agent::personal_agent_skill_switch),
        )
        .route(
            "/personal_agent_check_message",
            post(handlers::personal_agent::personal_agent_check_message),
        )
        .route(
            "/personal_agent_checks",
            post(handlers::personal_agent::personal_agent_checks),
        )
        .route(
            "/personal_agent_set_workdir",
            post(handlers::personal_agent::personal_agent_set_workdir),
        )
        .route(
            "/list_conversation_tags",
            post(handlers::conversation_tags::list_conversation_tags),
        )
        .route(
            "/create_conversation_tag",
            post(handlers::conversation_tags::create_conversation_tag),
        )
        .route(
            "/update_conversation_tag",
            post(handlers::conversation_tags::update_conversation_tag),
        )
        .route(
            "/delete_conversation_tag",
            post(handlers::conversation_tags::delete_conversation_tag),
        )
        .route(
            "/reorder_conversation_tags",
            post(handlers::conversation_tags::reorder_conversation_tags),
        )
        .route(
            "/update_conversation_tags",
            post(handlers::conversation_tags::update_conversation_tags),
        )
        .route(
            "/get_conversation_branch_tag",
            post(handlers::conversation_tags::get_conversation_branch_tag),
        )
        .route(
            "/update_conversation_branch_tag",
            post(handlers::conversation_tags::update_conversation_branch_tag),
        )
        .route(
            "/update_folder_color",
            post(handlers::folders::update_folder_color),
        )
        .route(
            "/update_folder_alias",
            post(handlers::folders::update_folder_alias),
        )
        .route(
            "/update_folder_default_agent",
            post(handlers::folders::update_folder_default_agent),
        )
        .route(
            "/folder_set_source_limits",
            post(handlers::folders::folder_set_source_limits),
        )
        .route(
            "/list_folder_links",
            post(handlers::folder_links::list_folder_links),
        )
        .route(
            "/preview_folder_links",
            post(handlers::folder_links::preview_folder_links),
        )
        .route(
            "/create_folder_links",
            post(handlers::folder_links::create_folder_links),
        )
        .route(
            "/rename_folder_link",
            post(handlers::folder_links::rename_folder_link),
        )
        .route(
            "/repair_folder_link",
            post(handlers::folder_links::repair_folder_link),
        )
        .route(
            "/remove_folder_link",
            post(handlers::folder_links::remove_folder_link),
        )
        // ─── Canvas ───
        .route(
            "/canvas_list_boards",
            post(handlers::canvas::canvas_list_boards),
        )
        .route(
            "/canvas_create_board",
            post(handlers::canvas::canvas_create_board),
        )
        .route(
            "/canvas_update_board",
            post(handlers::canvas::canvas_update_board),
        )
        .route(
            "/canvas_delete_board",
            post(handlers::canvas::canvas_delete_board),
        )
        .route(
            "/canvas_list_nodes",
            post(handlers::canvas::canvas_list_nodes),
        )
        .route(
            "/canvas_create_node",
            post(handlers::canvas::canvas_create_node),
        )
        .route(
            "/canvas_group_into_region",
            post(handlers::canvas::canvas_group_into_region),
        )
        .route(
            "/canvas_update_node",
            post(handlers::canvas::canvas_update_node),
        )
        .route(
            "/canvas_move_nodes",
            post(handlers::canvas::canvas_move_nodes),
        )
        .route(
            "/canvas_detach_member",
            post(handlers::canvas::canvas_detach_member),
        )
        .route(
            "/canvas_delete_node",
            post(handlers::canvas::canvas_delete_node),
        )
        .route(
            "/canvas_delete_nodes",
            post(handlers::canvas::canvas_delete_nodes),
        )
        .route(
            "/add_folder_to_history",
            post(handlers::folders::add_folder_to_history),
        )
        .route(
            "/remove_folder_from_history",
            post(handlers::folders::remove_folder_from_history),
        )
        .route(
            "/create_folder_directory",
            post(handlers::folders::create_folder_directory),
        )
        .route("/get_git_branch", post(handlers::folders::get_git_branch))
        .route("/get_git_head", post(handlers::folders::get_git_head))
        .route(
            "/get_home_directory",
            post(handlers::folders::get_home_directory),
        )
        .route(
            "/list_directory_entries",
            post(handlers::folders::list_directory_entries),
        )
        .route(
            "/create_directory",
            post(handlers::folders::create_directory),
        )
        .route(
            "/list_directory_with_files",
            post(handlers::folders::list_directory_with_files),
        )
        .route("/get_file_tree", post(handlers::folders::get_file_tree))
        .route(
            "/list_workspace_files",
            post(handlers::folders::list_workspace_files),
        )
        .route(
            "/search_workspace_files",
            post(handlers::folders::search_workspace_files),
        )
        .route(
            "/cancel_workspace_file_search",
            post(handlers::folders::cancel_workspace_file_search),
        )
        .route(
            "/prepare_workspace_file_search",
            post(handlers::folders::prepare_workspace_file_search),
        )
        .route(
            "/start_workspace_state_stream",
            post(handlers::workspace_state::start_workspace_state_stream),
        )
        .route(
            "/stop_workspace_state_stream",
            post(handlers::workspace_state::stop_workspace_state_stream),
        )
        .route(
            "/get_workspace_snapshot",
            post(handlers::workspace_state::get_workspace_snapshot),
        )
        // ─── Window navigation ───
        .route(
            "/open_settings_window",
            post(handlers::folders::open_settings_window),
        )
        .route(
            "/open_commit_window",
            post(handlers::folders::open_commit_window),
        )
        .route(
            "/open_import_sessions_window",
            post(handlers::folders::open_import_sessions_window),
        )
        .route(
            "/open_merge_window",
            post(handlers::folders::open_merge_window),
        )
        .route(
            "/open_stash_window",
            post(handlers::folders::open_stash_window),
        )
        .route(
            "/open_push_window",
            post(handlers::folders::open_push_window),
        )
        // ─── Git (pure) ───
        .route("/git_status", post(handlers::git::git_status))
        .route("/git_init", post(handlers::git::git_init))
        .route("/git_log", post(handlers::git::git_log))
        .route("/git_current_user", post(handlers::git::git_current_user))
        .route("/git_commit_files", post(handlers::git::git_commit_files))
        .route(
            "/git_search_authors",
            post(handlers::git::git_search_authors),
        )
        .route(
            "/git_list_all_branches",
            post(handlers::git::git_list_all_branches),
        )
        .route("/git_list_branches", post(handlers::git::git_list_branches))
        .route(
            "/git_commit_branches",
            post(handlers::git::git_commit_branches),
        )
        .route("/git_show_file", post(handlers::git::git_show_file))
        .route(
            "/git_show_file_base64",
            post(handlers::git::git_show_file_base64),
        )
        .route("/git_diff", post(handlers::git::git_diff))
        .route(
            "/git_diff_with_branch",
            post(handlers::git::git_diff_with_branch),
        )
        .route("/git_show_diff", post(handlers::git::git_show_diff))
        .route("/git_list_remotes", post(handlers::git::git_list_remotes))
        .route("/git_add_remote", post(handlers::git::git_add_remote))
        .route("/git_remove_remote", post(handlers::git::git_remove_remote))
        .route(
            "/git_set_remote_url",
            post(handlers::git::git_set_remote_url),
        )
        .route("/git_new_branch", post(handlers::git::git_new_branch))
        .route("/git_checkout", post(handlers::git::git_checkout))
        .route("/git_reset", post(handlers::git::git_reset))
        .route("/git_merge", post(handlers::git::git_merge))
        .route("/git_rebase", post(handlers::git::git_rebase))
        .route("/git_worktree_add", post(handlers::git::git_worktree_add))
        .route("/git_push_info", post(handlers::git::git_push_info))
        .route(
            "/git_start_pull_merge",
            post(handlers::git::git_start_pull_merge),
        )
        .route(
            "/git_has_merge_head",
            post(handlers::git::git_has_merge_head),
        )
        .route("/git_is_tracked", post(handlers::git::git_is_tracked))
        .route("/git_rollback_file", post(handlers::git::git_rollback_file))
        .route("/git_add_files", post(handlers::git::git_add_files))
        .route(
            "/git_list_conflicts",
            post(handlers::git::git_list_conflicts),
        )
        .route(
            "/git_conflict_file_versions",
            post(handlers::git::git_conflict_file_versions),
        )
        .route(
            "/git_resolve_conflict",
            post(handlers::git::git_resolve_conflict),
        )
        .route(
            "/git_abort_operation",
            post(handlers::git::git_abort_operation),
        )
        .route(
            "/git_continue_operation",
            post(handlers::git::git_continue_operation),
        )
        .route("/git_stash_push", post(handlers::git::git_stash_push))
        .route("/git_stash_pop", post(handlers::git::git_stash_pop))
        .route("/git_stash_list", post(handlers::git::git_stash_list))
        .route("/git_stash_apply", post(handlers::git::git_stash_apply))
        .route("/git_stash_drop", post(handlers::git::git_stash_drop))
        .route("/git_stash_clear", post(handlers::git::git_stash_clear))
        .route("/git_stash_show", post(handlers::git::git_stash_show))
        // ─── Git (remote) ───
        .route("/git_pull", post(handlers::git::git_pull))
        .route("/git_push", post(handlers::git::git_push))
        .route("/git_fetch", post(handlers::git::git_fetch))
        .route(
            "/git_update_branch",
            post(handlers::git::git_update_branch),
        )
        .route("/git_commit", post(handlers::git::git_commit))
        .route(
            "/git_generate_commit_message",
            post(handlers::commit_message::git_generate_commit_message),
        )
        .route(
            "/git_generate_commit_message_cancel",
            post(handlers::commit_message::git_generate_commit_message_cancel),
        )
        .route(
            "/get_commit_message_settings",
            post(handlers::commit_message::get_commit_message_settings),
        )
        .route(
            "/set_commit_message_settings",
            post(handlers::commit_message::set_commit_message_settings),
        )
        .route(
            "/delete_commit_message_settings",
            post(handlers::commit_message::delete_commit_message_settings),
        )
        // ─── Voice input ───
        .route("/voice_get_status", post(handlers::voice::voice_get_status))
        .route("/voice_get_settings", post(handlers::voice::voice_get_settings))
        .route("/voice_set_settings", post(handlers::voice::voice_set_settings))
        .route("/voice_model_download", post(handlers::voice::voice_model_download))
        .route("/voice_model_cancel", post(handlers::voice::voice_model_cancel))
        .route("/voice_model_delete", post(handlers::voice::voice_model_delete))
        .route("/voice_prepare", post(handlers::voice::voice_prepare))
        .route("/voice_cloud_test", post(handlers::voice::voice_cloud_test))
        .route("/voice_start", post(handlers::voice::voice_start))
        .route(
            "/voice_append",
            // See `VOICE_APPEND_BODY_LIMIT`.
            post(handlers::voice::voice_append)
                .layer(DefaultBodyLimit::max(handlers::voice::VOICE_APPEND_BODY_LIMIT)),
        )
        .route("/voice_finish", post(handlers::voice::voice_finish))
        .route("/voice_polish_prepare", post(handlers::voice::voice_polish_prepare))
        .route("/voice_polish", post(handlers::voice::voice_polish))
        .route("/voice_cancel", post(handlers::voice::voice_cancel))
        .route(
            "/work_task_generate_pr_text",
            post(handlers::pr_text::work_task_generate_pr_text),
        )
        .route(
            "/work_task_generate_pr_text_cancel",
            post(handlers::pr_text::work_task_generate_pr_text_cancel),
        )
        .route(
            "/get_pr_text_settings",
            post(handlers::pr_text::get_pr_text_settings),
        )
        .route(
            "/set_pr_text_settings",
            post(handlers::pr_text::set_pr_text_settings),
        )
        .route(
            "/delete_pr_text_settings",
            post(handlers::pr_text::delete_pr_text_settings),
        )
        .route("/git_fetch_remote", post(handlers::git::git_fetch_remote))
        .route("/git_delete_branch", post(handlers::git::git_delete_branch))
        .route(
            "/git_remove_worktree",
            post(handlers::git::git_remove_worktree),
        )
        .route(
            "/git_delete_remote_branch",
            post(handlers::git::git_delete_remote_branch),
        )
        .route("/clone_repository", post(handlers::git::clone_repository))
        // ─── Files ───
        .route(
            "/read_file_preview",
            post(handlers::files::read_file_preview),
        )
        .route("/read_file_base64", post(handlers::files::read_file_base64))
        .route(
            "/read_workspace_file_base64",
            post(handlers::files::read_workspace_file_base64),
        )
        .route(
            "/read_file_for_edit",
            post(handlers::files::read_file_for_edit),
        )
        .route(
            "/save_file_content",
            post(handlers::files::save_file_content),
        )
        .route("/save_file_copy", post(handlers::files::save_file_copy))
        .route(
            "/rename_file_tree_entry",
            post(handlers::files::rename_file_tree_entry),
        )
        .route(
            "/move_file_tree_entry",
            post(handlers::files::move_file_tree_entry),
        )
        .route(
            "/delete_file_tree_entry",
            post(handlers::files::delete_file_tree_entry),
        )
        .route(
            "/create_file_tree_entry",
            post(handlers::files::create_file_tree_entry),
        )
        .route(
            "/upload_attachment",
            // See `UPLOAD_ATTACHMENT_BODY_LIMIT`.
            post(handlers::files::upload_attachment)
                .layer(DefaultBodyLimit::max(upload_attachment_body_limit)),
        )
        // ─── Workspace files (web upload/download) ───
        //
        // Issue #179: when codeg runs in server mode the user has no
        // native file dialog, so they need HTTP endpoints to move files
        // between the browser and the workspace. The upload handler
        // streams to a same-dir staging file then renames into place;
        // the download handlers stream files and walk-then-zip whole
        // directories. Disable axum's default multipart body limit here:
        // workspace files are user-owned bytes moving between the user's
        // browser and filesystem, not model-context attachments.
        .route(
            "/upload_workspace_file",
            post(handlers::workspace_files::upload_workspace_file)
                .layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/workspace_download_ticket",
            post(handlers::workspace_files::create_download_ticket),
        )
        // ─── Backup & restore ───
        //
        // Export builds an archive and returns a download ticket; restore
        // uploads the archive once (body limit disabled — it can be large),
        // then inspects + stages it by reference. The data swap happens on the
        // next process start; the client follows up with `restart_app`.
        .route(
            "/backup_create_ticket",
            post(handlers::backup::backup_create_ticket),
        )
        .route(
            "/backup_upload",
            post(handlers::backup::backup_upload).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/backup_prepare_source",
            post(handlers::backup::backup_prepare_source),
        )
        .route(
            "/backup_release_source",
            post(handlers::backup::backup_release_source),
        )
        .route(
            "/backup_scan_external_conflicts",
            post(handlers::backup::backup_scan_external_conflicts),
        )
        .route(
            "/backup_restore_stage",
            post(handlers::backup::backup_restore_stage),
        )
        .route("/backup_cancel", post(handlers::backup::backup_cancel))
        .route(
            "/backup_list_safety_snapshots",
            post(handlers::backup::backup_list_safety_snapshots),
        )
        .route("/backup_rollback", post(handlers::backup::backup_rollback))
        .route(
            "/backup_active_agents",
            post(handlers::backup::backup_active_agents),
        )
        .route(
            "/backup_discard_pending",
            post(handlers::backup::backup_discard_pending),
        )
        // ─── Configuration sync ───
        //
        // The WebDAV half is runtime-agnostic. Local file transfer is the
        // by-content pair: a browser has no path to name, and the payload is
        // tens of KB, so it travels in the JSON body rather than through the
        // upload-staging machinery above.
        .route(
            "/config_sync_get_settings",
            post(handlers::config_sync::config_sync_get_settings),
        )
        .route(
            "/config_sync_update_settings",
            post(handlers::config_sync::config_sync_update_settings),
        )
        .route(
            "/config_sync_get_state",
            post(handlers::config_sync::config_sync_get_state),
        )
        .route(
            "/config_sync_test_connection",
            post(handlers::config_sync::config_sync_test_connection),
        )
        .route(
            "/config_sync_upload_now",
            post(handlers::config_sync::config_sync_upload_now),
        )
        .route(
            "/config_sync_peek_remote",
            post(handlers::config_sync::config_sync_peek_remote),
        )
        .route(
            "/config_sync_download_apply",
            post(handlers::config_sync::config_sync_download_apply),
        )
        .route(
            "/config_sync_export_content",
            post(handlers::config_sync::config_sync_export_content),
        )
        .route(
            "/config_sync_peek_content",
            post(handlers::config_sync::config_sync_peek_content),
        )
        .route(
            "/config_sync_import_content",
            post(handlers::config_sync::config_sync_import_content),
        )
        .route(
            "/config_sync_list_rollbacks",
            post(handlers::config_sync::config_sync_list_rollbacks),
        )
        .route(
            "/config_sync_apply_rollback",
            post(handlers::config_sync::config_sync_apply_rollback),
        )
        .route(
            "/config_sync_mirror_appearance",
            post(handlers::config_sync::config_sync_mirror_appearance),
        )
        .route(
            "/download_workspace_file",
            post(handlers::workspace_files::download_workspace_file),
        )
        .route(
            "/download_workspace_dir",
            post(handlers::workspace_files::download_workspace_dir),
        )
        // ─── Folder commands ───
        .route(
            "/list_folder_commands",
            post(handlers::folder_commands::list_folder_commands),
        )
        .route(
            "/create_folder_command",
            post(handlers::folder_commands::create_folder_command),
        )
        .route(
            "/update_folder_command",
            post(handlers::folder_commands::update_folder_command),
        )
        .route(
            "/delete_folder_command",
            post(handlers::folder_commands::delete_folder_command),
        )
        .route(
            "/reorder_folder_commands",
            post(handlers::folder_commands::reorder_folder_commands),
        )
        .route(
            "/bootstrap_folder_commands_from_package_json",
            post(handlers::folder_commands::bootstrap_folder_commands_from_package_json),
        )
        // ─── MCP ───
        .route("/mcp_scan_local", post(handlers::mcp::mcp_scan_local))
        .route(
            "/mcp_list_marketplaces",
            post(handlers::mcp::mcp_list_marketplaces),
        )
        .route(
            "/mcp_search_marketplace",
            post(handlers::mcp::mcp_search_marketplace),
        )
        .route(
            "/mcp_get_marketplace_server_detail",
            post(handlers::mcp::mcp_get_marketplace_server_detail),
        )
        .route(
            "/mcp_install_from_marketplace",
            post(handlers::mcp::mcp_install_from_marketplace),
        )
        .route(
            "/mcp_upsert_local_server",
            post(handlers::mcp::mcp_upsert_local_server),
        )
        .route(
            "/mcp_set_server_apps",
            post(handlers::mcp::mcp_set_server_apps),
        )
        .route("/mcp_remove_server", post(handlers::mcp::mcp_remove_server))
        // The MCP engine behind the Harness page. The eight routes above
        // stay one release longer, for older clients of this server.
        .route("/mcp_inventory", post(handlers::mcp::mcp_inventory))
        .route("/mcp_apply", post(handlers::mcp::mcp_apply))
        .route(
            "/mcp_parse_snippet",
            post(handlers::mcp::mcp_parse_snippet),
        )
        // ─── Harness catalog (Discover) and the SpaceRing image proxy ───
        .route("/harness_status", post(handlers::harness::harness_status))
        .route("/harness_config", post(handlers::harness::harness_config))
        .route("/harness_list", post(handlers::harness::harness_list))
        .route("/harness_item", post(handlers::harness::harness_item))
        .route(
            "/harness_versions",
            post(handlers::harness::harness_versions),
        )
        .route(
            "/harness_releases",
            post(handlers::harness::harness_releases),
        )
        .route("/harness_readme", post(handlers::harness::harness_readme))
        .route("/harness_prompt", post(handlers::harness::harness_prompt))
        .route("/harness_blob", post(handlers::harness::harness_blob))
        .route("/srn_asset", post(handlers::harness::srn_asset))
        // ─── SpaceRing account (this Codeg's, both runtimes; refused through a relay but the summary) ───
        .route("/srn_account", post(handlers::srn_account::srn_account))
        .route(
            "/srn_account_summary",
            post(handlers::srn_account::srn_account_summary),
        )
        .route(
            "/srn_check_online",
            post(handlers::srn_account::srn_check_online),
        )
        .route(
            "/srn_cancel_sign_in",
            post(handlers::srn_account::srn_cancel_sign_in),
        )
        .route("/srn_sign_out", post(handlers::srn_account::srn_sign_out))
        .route(
            "/srn_instance_begin_login",
            post(handlers::srn_account::srn_instance_begin_login),
        )
        .route(
            "/srn_instance_complete",
            post(handlers::srn_account::srn_instance_complete),
        )
        // ─── Harness MCP installs and the record of what was installed ───
        .route(
            "/harness_mcp_plan",
            post(handlers::harness_mcp::harness_mcp_plan),
        )
        .route(
            "/harness_mcp_install",
            post(handlers::harness_mcp::harness_mcp_install),
        )
        .route(
            "/harness_installed",
            post(handlers::harness_mcp::harness_installed),
        )
        .route(
            "/harness_mcp_uninstall",
            post(handlers::harness_mcp::harness_mcp_uninstall),
        )
        // ─── Harness skill installs ───
        .route(
            "/harness_skill_plan",
            post(handlers::harness_skills::harness_skill_plan),
        )
        .route(
            "/harness_skill_install",
            post(handlers::harness_skills::harness_skill_install),
        )
        .route(
            "/harness_skill_uninstall",
            post(handlers::harness_skills::harness_skill_uninstall),
        )
        // ─── Harness plugin installs, updates, switches and repairs ───
        .route(
            "/harness_plugin_plan",
            post(handlers::harness_plugins::harness_plugin_plan),
        )
        .route(
            "/harness_plugin_install",
            post(handlers::harness_plugins::harness_plugin_install),
        )
        .route(
            "/harness_plugin_uninstall",
            post(handlers::harness_plugins::harness_plugin_uninstall),
        )
        .route(
            "/harness_plugin_plan_update",
            post(handlers::harness_plugins::harness_plugin_plan_update),
        )
        .route(
            "/harness_plugin_update",
            post(handlers::harness_plugins::harness_plugin_update),
        )
        .route(
            "/harness_plugin_set_host",
            post(handlers::harness_plugins::harness_plugin_set_host),
        )
        .route(
            "/harness_plugin_set_enabled",
            post(handlers::harness_plugins::harness_plugin_set_enabled),
        )
        .route(
            "/harness_plugin_repair",
            post(handlers::harness_plugins::harness_plugin_repair),
        )
        .route(
            "/harness_plugin_hook_trust",
            post(handlers::harness_plugins::harness_plugin_hook_trust),
        )
        // ─── The update check of what was installed from Harness ───
        .route(
            "/harness_updates",
            post(handlers::harness_updates::harness_updates),
        )
        .route(
            "/harness_check_updates",
            post(handlers::harness_updates::harness_check_updates),
        )
        // ─── Skills engine (Harness page: skills and skill packs) ───
        .route("/skills_inventory", post(handlers::skills::skills_inventory))
        .route(
            "/skills_apply_links",
            post(handlers::skills::skills_apply_links),
        )
        .route("/skills_adopt", post(handlers::skills::skills_adopt))
        .route(
            "/skills_repair_link",
            post(handlers::skills::skills_repair_link),
        )
        .route("/skills_backups", post(handlers::skills::skills_backups))
        .route(
            "/skills_backup_restore",
            post(handlers::skills::skills_backup_restore),
        )
        .route(
            "/skills_backup_delete",
            post(handlers::skills::skills_backup_delete),
        )
        // ─── Version control settings ───
        .route("/detect_git", post(handlers::version_control::detect_git))
        .route(
            "/test_git_path",
            post(handlers::version_control::test_git_path),
        )
        .route(
            "/get_git_settings",
            post(handlers::version_control::get_git_settings),
        )
        .route(
            "/update_git_settings",
            post(handlers::version_control::update_git_settings),
        )
        .route(
            "/get_github_accounts",
            post(handlers::version_control::get_github_accounts),
        )
        .route(
            "/update_github_accounts",
            post(handlers::version_control::update_github_accounts),
        )
        .route(
            "/validate_github_token",
            post(handlers::version_control::validate_github_token),
        )
        .route(
            "/validate_gitlab_token",
            post(handlers::version_control::validate_gitlab_token),
        )
        .route(
            "/validate_gitea_token",
            post(handlers::version_control::validate_gitea_token),
        )
        .route(
            "/validate_cnb_token",
            post(handlers::version_control::validate_cnb_token),
        )
        .route(
            "/save_account_token",
            post(handlers::version_control::save_account_token),
        )
        .route(
            "/get_account_token",
            post(handlers::version_control::get_account_token),
        )
        .route(
            "/delete_account_token",
            post(handlers::version_control::delete_account_token),
        )
        // ─── System settings ───
        .route(
            "/get_system_proxy_settings",
            post(handlers::system_settings::get_system_proxy_settings),
        )
        .route(
            "/get_system_terminal_settings",
            post(handlers::system_settings::get_system_terminal_settings),
        )
        .route(
            "/get_available_terminal_shells",
            post(handlers::system_settings::get_available_terminal_shells),
        )
        .route(
            "/probe_terminal_shell_path",
            post(handlers::system_settings::probe_terminal_shell_path),
        )
        .route(
            "/update_system_proxy_settings",
            post(handlers::system_settings::update_system_proxy_settings),
        )
        .route(
            "/update_system_language_settings",
            post(handlers::system_settings::update_system_language_settings),
        )
        .route(
            "/update_system_terminal_settings",
            post(handlers::system_settings::update_system_terminal_settings),
        )
        .route(
            "/get_continue_after_restart",
            post(handlers::after_restart::get_continue_after_restart),
        )
        .route(
            "/set_continue_after_restart",
            post(handlers::after_restart::set_continue_after_restart),
        )
        // ─── Logging ───
        .route(
            "/get_log_settings",
            post(handlers::logging::get_log_settings),
        )
        .route(
            "/set_log_settings",
            post(handlers::logging::set_log_settings),
        )
        .route("/get_recent_logs", post(handlers::logging::get_recent_logs))
        .route("/list_log_files", post(handlers::logging::list_log_files))
        .route("/read_log_file", post(handlers::logging::read_log_file))
        // ─── ACP ───
        .route(
            "/acp_get_agent_status",
            post(handlers::acp::acp_get_agent_status),
        )
        .route("/acp_list_agents", post(handlers::acp::acp_list_agents))
        .route(
            "/acp_env_diagnostics",
            post(handlers::acp::acp_env_diagnostics),
        )
        .route("/acp_connect", post(handlers::acp::acp_connect))
        .route(
            "/acp_open_connection",
            post(handlers::acp::acp_open_connection),
        )
        .route(
            "/acp_abandon_connect",
            post(handlers::acp::acp_abandon_connect),
        )
        .route("/acp_disconnect", post(handlers::acp::acp_disconnect))
        .route(
            "/acp_touch_connection",
            post(handlers::acp::acp_touch_connection),
        )
        .route(
            "/acp_prompt",
            post(handlers::acp::acp_prompt).layer(DefaultBodyLimit::max(message_body_limit)),
        )
        .route(
            "/acp_get_prompt_original",
            post(handlers::acp::acp_get_prompt_original),
        )
        .route("/acp_preflight", post(handlers::acp::acp_preflight))
        .route("/acp_set_mode", post(handlers::acp::acp_set_mode))
        .route(
            "/acp_set_config_option",
            post(handlers::acp::acp_set_config_option),
        )
        .route(
            "/acp_set_composer_mode",
            post(handlers::acp::acp_set_composer_mode),
        )
        .route(
            "/acp_goal_control",
            post(handlers::acp::acp_goal_control),
        )
        .route(
            "/acp_describe_agent_options",
            post(handlers::acp::acp_describe_agent_options),
        )
        .route("/acp_cancel", post(handlers::acp::acp_cancel))
        .route("/acp_fork", post(handlers::acp::acp_fork))
        .route(
            "/acp_stop_async_task",
            post(handlers::acp::acp_stop_async_task),
        )
        .route(
            "/acp_respond_permission",
            post(handlers::acp::acp_respond_permission),
        )
        .route(
            "/acp_answer_question",
            post(handlers::acp::acp_answer_question),
        )
        .route(
            "/acp_answer_plan_approval",
            post(handlers::acp::acp_answer_plan_approval),
        )
        .route(
            "/acp_list_connections",
            post(handlers::acp::acp_list_connections),
        )
        .route(
            "/get_inbox_summary",
            post(handlers::acp::get_inbox_summary),
        )
        .route(
            "/acp_get_session_snapshot",
            post(handlers::acp::acp_get_session_snapshot),
        )
        .route(
            "/acp_get_session_snapshot_by_conversation",
            post(handlers::acp::acp_get_session_snapshot_by_conversation),
        )
        .route(
            "/acp_find_connection_for_conversation",
            post(handlers::acp::acp_find_connection_for_conversation),
        )
        .route(
            "/acp_update_agent_env",
            post(handlers::acp::acp_update_agent_env),
        )
        .route(
            "/acp_update_agent_config",
            post(handlers::acp::acp_update_agent_config),
        )
        .route(
            "/acp_update_hermes_config",
            post(handlers::acp::acp_update_hermes_config),
        )
        .route(
            "/acp_cursor_auth_status",
            post(handlers::acp::acp_cursor_auth_status),
        )
        .route(
            "/acp_cursor_list_models",
            post(handlers::acp::acp_cursor_list_models),
        )
        .route(
            "/acp_qoder_auth_status",
            post(handlers::acp::acp_qoder_auth_status),
        )
        .route(
            "/acp_update_claude_model_picker",
            post(handlers::acp::acp_update_claude_model_picker),
        )
        .route(
            "/acp_update_kimi_code_config",
            post(handlers::acp::acp_update_kimi_code_config),
        )
        .route(
            "/acp_update_pi_config",
            post(handlers::acp::acp_update_pi_config),
        )
        .route(
            "/acp_load_pi_config",
            post(handlers::acp::acp_load_pi_config),
        )
        .route(
            "/acp_list_pi_model_capabilities",
            post(handlers::acp::acp_list_pi_model_capabilities),
        )
        .route(
            "/acp_load_deepseek_model_catalog",
            post(handlers::acp::acp_load_deepseek_model_catalog),
        )
        .route(
            "/acp_update_deepseek_model_catalog",
            post(handlers::acp::acp_update_deepseek_model_catalog),
        )
        .route(
            "/acp_load_deepseek_provider_routes",
            post(handlers::acp::acp_load_deepseek_provider_routes),
        )
        .route(
            "/acp_update_deepseek_provider_routes",
            post(handlers::acp::acp_update_deepseek_provider_routes),
        )
        .route(
            "/acp_antigravity_login_start",
            post(handlers::acp::acp_antigravity_login_start),
        )
        .route(
            "/acp_antigravity_login_finish",
            post(handlers::acp::acp_antigravity_login_finish),
        )
        .route(
            "/acp_antigravity_login_cancel",
            post(handlers::acp::acp_antigravity_login_cancel),
        )
        .route(
            "/acp_antigravity_sign_out",
            post(handlers::acp::acp_antigravity_sign_out),
        )
        .route(
            "/acp_cursor_trust_workspace",
            post(handlers::acp::acp_cursor_trust_workspace),
        )
        .route(
            "/acp_download_agent_binary",
            post(handlers::acp::acp_download_agent_binary),
        )
        .route(
            "/acp_update_system_agent",
            post(handlers::acp::acp_update_system_agent),
        )
        .route(
            "/acp_install_uv_tool",
            post(handlers::acp::acp_install_uv_tool),
        )
        .route(
            "/acp_detect_agent_local_version",
            post(handlers::acp::acp_detect_agent_local_version),
        )
        .route(
            "/acp_fetch_agent_latest_release",
            post(handlers::acp::acp_fetch_agent_latest_release),
        )
        .route(
            "/acp_prepare_npx_agent",
            post(handlers::acp::acp_prepare_npx_agent),
        )
        .route(
            "/acp_uninstall_agent",
            post(handlers::acp::acp_uninstall_agent),
        )
        .route(
            "/acp_reorder_agents",
            post(handlers::acp::acp_reorder_agents),
        )
        .route(
            "/acp_list_custom_agents",
            post(handlers::acp::acp_list_custom_agents),
        )
        .route(
            "/acp_save_custom_agent",
            post(handlers::acp::acp_save_custom_agent),
        )
        .route(
            "/acp_delete_custom_agent",
            post(handlers::acp::acp_delete_custom_agent),
        )
        .route(
            "/acp_fetch_registry_catalog",
            post(handlers::acp::acp_fetch_registry_catalog),
        )
        .route(
            "/acp_add_registry_agent",
            post(handlers::acp::acp_add_registry_agent),
        )
        .route(
            "/acp_current_platform",
            post(handlers::acp::acp_current_platform),
        )
        .route(
            "/acp_list_agent_skills",
            post(handlers::acp::acp_list_agent_skills),
        )
        .route(
            "/acp_list_agent_runtime_skills",
            post(handlers::acp::acp_list_agent_runtime_skills),
        )
        .route(
            "/acp_read_agent_skill",
            post(handlers::acp::acp_read_agent_skill),
        )
        .route(
            "/acp_save_agent_skill",
            post(handlers::acp::acp_save_agent_skill),
        )
        .route(
            "/acp_delete_agent_skill",
            post(handlers::acp::acp_delete_agent_skill),
        )
        .route(
            "/opencode_list_plugins",
            post(handlers::acp::opencode_list_plugins),
        )
        .route(
            "/opencode_provider_catalog",
            post(handlers::acp::opencode_provider_catalog),
        )
        .route(
            "/codex_bundled_catalog",
            post(handlers::acp::codex_bundled_catalog),
        )
        .route(
            "/opencode_list_integrations",
            post(handlers::opencode_credentials::opencode_list_integrations),
        )
        .route(
            "/opencode_connect_key",
            post(handlers::opencode_credentials::opencode_connect_key),
        )
        .route(
            "/opencode_disconnect_provider",
            post(handlers::opencode_credentials::opencode_disconnect_provider),
        )
        .route(
            "/codex_fetch_endpoint_catalog",
            post(handlers::acp::codex_fetch_endpoint_catalog),
        )
        .route(
            "/codex_catalog_plan_preview",
            post(handlers::acp::codex_catalog_plan_preview),
        )
        .route(
            "/codex_endpoint_catalog_published",
            post(handlers::acp::codex_endpoint_catalog_published),
        )
        .route(
            "/codex_endpoint_catalog_cached",
            post(handlers::acp::codex_endpoint_catalog_cached),
        )
        .route(
            "/codex_endpoint_catalog_status",
            post(handlers::acp::codex_endpoint_catalog_status),
        )
        .route(
            "/codex_refresh_endpoint_catalog",
            post(handlers::acp::codex_refresh_endpoint_catalog),
        )
        .route(
            "/opencode_add_plugin",
            post(handlers::acp::opencode_add_plugin),
        )
        .route(
            "/opencode_remove_plugin",
            post(handlers::acp::opencode_remove_plugin),
        )
        .route(
            "/acp_send_prompt",
            post(handlers::acp::acp_send_prompt).layer(DefaultBodyLimit::max(message_body_limit)),
        )
        .route("/acp_prompts_sent", post(handlers::acp::acp_prompts_sent))
        // ─── Experts ───
        .route("/experts_list", post(handlers::experts::experts_list))
        .route(
            "/experts_list_all_install_statuses",
            post(handlers::experts::experts_list_all_install_statuses),
        )
        .route(
            "/experts_apply_links",
            post(handlers::experts::experts_apply_links),
        )
        .route(
            "/experts_read_content",
            post(handlers::experts::experts_read_content),
        )
        .route(
            "/experts_open_central_dir",
            post(handlers::experts::experts_open_central_dir),
        )
        // ─── Generative UI (the ui-render skill) ───
        .route(
            "/generative_ui_skill_info",
            post(handlers::generative_ui::generative_ui_skill_info),
        )
        .route(
            "/generative_ui_list_all_install_statuses",
            post(handlers::generative_ui::generative_ui_list_all_install_statuses),
        )
        .route(
            "/generative_ui_apply_links",
            post(handlers::generative_ui::generative_ui_apply_links),
        )
        .route(
            "/generative_ui_read_content",
            post(handlers::generative_ui::generative_ui_read_content),
        )
        // ─── Science ───
        .route("/science_list", post(handlers::science::science_list))
        .route(
            "/science_list_all_install_statuses",
            post(handlers::science::science_list_all_install_statuses),
        )
        .route(
            "/science_apply_links",
            post(handlers::science::science_apply_links),
        )
        .route(
            "/science_read_content",
            post(handlers::science::science_read_content),
        )
        // ─── Custom skills ───
        .route("/custom_list", post(handlers::custom_skills::custom_list))
        .route(
            "/custom_list_all_install_statuses",
            post(handlers::custom_skills::custom_list_all_install_statuses),
        )
        .route(
            "/custom_apply_links",
            post(handlers::custom_skills::custom_apply_links),
        )
        .route(
            "/custom_read_skill",
            post(handlers::custom_skills::custom_read_skill),
        )
        .route(
            "/custom_create_skill",
            post(handlers::custom_skills::custom_create_skill),
        )
        .route(
            "/custom_save_skill",
            post(handlers::custom_skills::custom_save_skill),
        )
        .route(
            "/custom_duplicate_skill",
            post(handlers::custom_skills::custom_duplicate_skill),
        )
        .route(
            "/custom_import_skill",
            post(handlers::custom_skills::custom_import_skill),
        )
        .route(
            "/custom_import_from_agent",
            post(handlers::custom_skills::custom_import_from_agent),
        )
        .route(
            "/custom_delete_skills",
            post(handlers::custom_skills::custom_delete_skills),
        )
        // ─── Office tools ───
        // ─── Web-mode port bridge (dev servers on the host, shown in an iframe) ───
        .route(
            "/browser_bridge_status",
            post(handlers::browser_bridge::browser_bridge_status),
        )
        .route(
            "/browser_bridge_open",
            post(handlers::browser_bridge::browser_bridge_open),
        )
        .route(
            "/browser_bridge_close",
            post(handlers::browser_bridge::browser_bridge_close),
        )
        .route(
            "/officecli_detect",
            post(handlers::office_tools::officecli_detect),
        )
        .route(
            "/officecli_install",
            post(handlers::office_tools::officecli_install),
        )
        .route(
            "/officecli_uninstall",
            post(handlers::office_tools::officecli_uninstall),
        )
        .route(
            "/officecli_list_skills",
            post(handlers::office_tools::officecli_list_skills),
        )
        .route(
            "/officecli_sync_skills",
            post(handlers::office_tools::officecli_sync_skills),
        )
        .route(
            "/officecli_skill_list_all_install_statuses",
            post(handlers::office_tools::officecli_skill_list_all_install_statuses),
        )
        .route(
            "/officecli_skill_apply_links",
            post(handlers::office_tools::officecli_skill_apply_links),
        )
        .route(
            "/officecli_skill_read_content",
            post(handlers::office_tools::officecli_skill_read_content),
        )
        .route(
            "/officecli_render_html",
            post(handlers::office_tools::officecli_render_html),
        )
        .route(
            "/start_office_watch",
            post(handlers::office_tools::start_office_watch),
        )
        .route(
            "/stop_office_watch",
            post(handlers::office_tools::stop_office_watch),
        )
        .route(
            "/renew_office_watch",
            post(handlers::office_tools::renew_office_watch),
        )
        // ─── Project boot ───
        .route(
            "/detect_package_manager",
            post(handlers::project_boot::detect_package_manager),
        )
        .route(
            "/create_shadcn_project",
            post(handlers::project_boot::create_shadcn_project),
        )
        .route(
            "/detect_hyperframes_skills",
            post(handlers::project_boot::detect_hyperframes_skills),
        )
        .route(
            "/install_hyperframes_skills",
            post(handlers::project_boot::install_hyperframes_skills),
        )
        .route(
            "/create_hyperframes_project",
            post(handlers::project_boot::create_hyperframes_project),
        )
        // ─── Web Server ───
        .route(
            "/get_web_server_status",
            post(handlers::web_server::get_web_server_status),
        )
        .route(
            "/get_web_service_config",
            post(handlers::web_server::get_web_service_config),
        )
        .route(
            "/update_web_service_config",
            post(handlers::web_server::update_web_service_config),
        )
        .route(
            "/start_web_server",
            post(handlers::web_server::start_web_server),
        )
        .route(
            "/stop_web_server",
            post(handlers::web_server::stop_web_server),
        )
        .route(
            "/probe_web_service_port",
            post(handlers::web_server::probe_web_service_port),
        )
        .route(
            "/web_service_online_clients",
            post(handlers::web_server::web_service_online_clients),
        )
        // ─── Direct access devices ───
        // Each browser's own token; refused through a relay like the rest of
        // direct access (`relay_guard::RELAY_FORBIDDEN_ROUTES`).
        .route(
            "/direct_devices_list",
            post(handlers::direct_devices::direct_devices_list),
        )
        .route(
            "/direct_devices_register",
            post(handlers::direct_devices::direct_devices_register),
        )
        .route(
            "/direct_devices_remove",
            post(handlers::direct_devices::direct_devices_remove),
        )
        .route(
            "/direct_devices_remove_all",
            post(handlers::direct_devices::direct_devices_remove_all),
        )
        // Pairing by scanning the "Add device" dialog's code: the dialog's
        // hold on it, and the person's answers to the devices that scanned.
        .route(
            "/direct_devices_pairing_start",
            post(handlers::direct_devices::direct_devices_pairing_start),
        )
        .route(
            "/direct_devices_pairing_cancel",
            post(handlers::direct_devices::direct_devices_pairing_cancel),
        )
        .route(
            "/direct_devices_list_approvals",
            post(handlers::direct_devices::direct_devices_list_approvals),
        )
        .route(
            "/direct_devices_decide_approval",
            post(handlers::direct_devices::direct_devices_decide_approval),
        )
        // ─── The Codeg app adding its other way in ───
        // A phone that came in one way (directly, or through a relay) gets
        // the other for itself, in the same device group
        // (`web::device_groups`). `direct-route` is called through a relay,
        // the one exception to direct access being refused there.
        .route(
            "/native/direct-route",
            post(handlers::native_routes::direct_route),
        )
        .route(
            "/native/relay-route",
            post(handlers::native_routes::relay_route),
        )
        .route("/native/group", post(handlers::native_routes::group))
        .route("/native/forget", post(handlers::native_routes::forget))
        // ─── Relay access ───
        // Every one is refused when the request itself came in through a
        // relay (`relay_guard::RELAY_FORBIDDEN_ROUTES`).
        .route("/relay_get_status", post(handlers::relay::relay_get_status))
        .route(
            "/relay_set_srn_enabled",
            post(handlers::relay::relay_set_srn_enabled),
        )
        .route(
            "/relay_set_srn_region",
            post(handlers::relay::relay_set_srn_region),
        )
        .route(
            "/relay_refresh_srn_regions",
            post(handlers::relay::relay_refresh_srn_regions),
        )
        .route(
            "/relay_measure_srn_regions",
            post(handlers::relay::relay_measure_srn_regions),
        )
        .route(
            "/relay_get_srn_account_auto_approve",
            post(handlers::relay::relay_get_srn_account_auto_approve),
        )
        .route(
            "/relay_set_srn_account_auto_approve",
            post(handlers::relay::relay_set_srn_account_auto_approve),
        )
        .route(
            "/relay_set_use_proxy",
            post(handlers::relay::relay_set_use_proxy),
        )
        .route("/relay_add_own", post(handlers::relay::relay_add_own))
        .route("/relay_update_own", post(handlers::relay::relay_update_own))
        .route("/relay_remove_own", post(handlers::relay::relay_remove_own))
        .route(
            "/relay_start_pairing",
            post(handlers::relay::relay_start_pairing),
        )
        .route(
            "/relay_cancel_pairing",
            post(handlers::relay::relay_cancel_pairing),
        )
        .route(
            "/relay_list_devices",
            post(handlers::relay::relay_list_devices),
        )
        .route(
            "/relay_rename_device",
            post(handlers::relay::relay_rename_device),
        )
        .route(
            "/relay_remove_device",
            post(handlers::relay::relay_remove_device),
        )
        .route(
            "/relay_list_approvals",
            post(handlers::relay::relay_list_approvals),
        )
        .route(
            "/relay_decide_approval",
            post(handlers::relay::relay_decide_approval),
        )
        .route(
            "/relay_reset_identity",
            post(handlers::relay::relay_reset_identity),
        )
        // ─── Push to paired devices ───
        // Only for a request from a device: through a relay tunnel, or with
        // a direct-access device token (the Codeg app's native push); the
        // handlers answer 403 to anyone else. Web Push (`push_vapid_key`,
        // `push_subscribe`) is for relay devices alone. Not under `relay_*`,
        // which the tunnel refuses.
        .route("/push_get_status", post(handlers::push::push_get_status))
        .route("/push_vapid_key", post(handlers::push::push_vapid_key))
        .route("/push_subscribe", post(handlers::push::push_subscribe))
        .route(
            "/push_native_subscribe",
            post(handlers::push::push_native_subscribe),
        )
        .route("/push_unsubscribe", post(handlers::push::push_unsubscribe))
        .route("/push_settings", post(handlers::push::push_settings))
        .route("/push_test", post(handlers::push::push_test))
        .route(
            "/check_app_update",
            post(handlers::web_server::check_app_update),
        )
        .route(
            "/app_update_status",
            post(handlers::web_server::app_update_status),
        )
        .route(
            "/app_update_state",
            post(handlers::app_update::app_update_state),
        )
        .route(
            "/perform_app_update",
            post(handlers::app_update::perform_app_update),
        )
        .route("/restart_app", post(handlers::app_update::restart_app))
        .route("/rollback_app", post(handlers::app_update::rollback_app))
        // ─── Chat Channels ───
        .route(
            "/list_chat_channels",
            post(handlers::chat_channel::list_chat_channels),
        )
        .route(
            "/create_chat_channel",
            post(handlers::chat_channel::create_chat_channel),
        )
        .route(
            "/update_chat_channel",
            post(handlers::chat_channel::update_chat_channel),
        )
        .route(
            "/delete_chat_channel",
            post(handlers::chat_channel::delete_chat_channel),
        )
        .route(
            "/save_chat_channel_token",
            post(handlers::chat_channel::save_chat_channel_token),
        )
        .route(
            "/get_chat_channel_has_token",
            post(handlers::chat_channel::get_chat_channel_has_token),
        )
        .route(
            "/delete_chat_channel_token",
            post(handlers::chat_channel::delete_chat_channel_token),
        )
        .route(
            "/connect_chat_channel",
            post(handlers::chat_channel::connect_chat_channel),
        )
        .route(
            "/disconnect_chat_channel",
            post(handlers::chat_channel::disconnect_chat_channel),
        )
        .route(
            "/test_chat_channel",
            post(handlers::chat_channel::test_chat_channel),
        )
        .route(
            "/get_chat_channel_status",
            post(handlers::chat_channel::get_chat_channel_status),
        )
        .route(
            "/list_chat_channel_messages",
            post(handlers::chat_channel::list_chat_channel_messages),
        )
        .route(
            "/get_chat_command_prefix",
            post(handlers::chat_channel::get_chat_command_prefix),
        )
        .route(
            "/set_chat_command_prefix",
            post(handlers::chat_channel::set_chat_command_prefix),
        )
        .route(
            "/get_chat_event_filter",
            post(handlers::chat_channel::get_chat_event_filter),
        )
        .route(
            "/set_chat_event_filter",
            post(handlers::chat_channel::set_chat_event_filter),
        )
        .route(
            "/get_chat_event_webhooks",
            post(handlers::chat_channel::get_chat_event_webhooks),
        )
        .route(
            "/set_chat_event_webhooks",
            post(handlers::chat_channel::set_chat_event_webhooks),
        )
        .route(
            "/get_chat_event_top_level_only",
            post(handlers::chat_channel::get_chat_event_top_level_only),
        )
        .route(
            "/set_chat_event_top_level_only",
            post(handlers::chat_channel::set_chat_event_top_level_only),
        )
        .route(
            "/get_chat_message_language",
            post(handlers::chat_channel::get_chat_message_language),
        )
        .route(
            "/set_chat_message_language",
            post(handlers::chat_channel::set_chat_message_language),
        )
        .route(
            "/weixin_get_qrcode",
            post(handlers::chat_channel::weixin_get_qrcode),
        )
        .route(
            "/weixin_check_qrcode",
            post(handlers::chat_channel::weixin_check_qrcode),
        )
        // ─── Model Providers ───
        .route(
            "/list_model_providers",
            post(handlers::model_provider::list_model_providers),
        )
        .route(
            "/create_model_provider",
            post(handlers::model_provider::create_model_provider),
        )
        .route(
            "/update_model_provider",
            post(handlers::model_provider::update_model_provider),
        )
        .route(
            "/delete_model_provider",
            post(handlers::model_provider::delete_model_provider),
        )
        .route(
            "/model_provider_delete_impact",
            post(handlers::model_provider::model_provider_delete_impact),
        )
        // Relay-forbidden: it answers a key.
        .route(
            "/model_provider_reveal_key",
            post(handlers::model_provider::model_provider_reveal_key),
        )
        .route(
            "/model_provider_test",
            post(handlers::model_provider::model_provider_test),
        )
        .route(
            "/list_provider_models",
            post(handlers::model_provider::list_provider_models),
        )
        // ─── Quick Messages ───
        .route(
            "/quick_messages_list",
            post(handlers::quick_messages::quick_messages_list),
        )
        .route(
            "/quick_messages_create",
            post(handlers::quick_messages::quick_messages_create),
        )
        .route(
            "/quick_messages_update",
            post(handlers::quick_messages::quick_messages_update),
        )
        .route(
            "/quick_messages_delete",
            post(handlers::quick_messages::quick_messages_delete),
        )
        .route(
            "/quick_messages_reorder",
            post(handlers::quick_messages::quick_messages_reorder),
        )
        // ─── Automations ───
        .route(
            "/automation_list",
            post(handlers::automation::automation_list),
        )
        .route("/automation_get", post(handlers::automation::automation_get))
        .route(
            "/automation_runs",
            post(handlers::automation::automation_runs),
        )
        .route(
            "/automation_create",
            post(handlers::automation::automation_create),
        )
        .route(
            "/automation_update",
            post(handlers::automation::automation_update),
        )
        .route(
            "/automation_set_enabled",
            post(handlers::automation::automation_set_enabled),
        )
        .route(
            "/automation_delete",
            post(handlers::automation::automation_delete),
        )
        .route(
            "/automation_mark_seen",
            post(handlers::automation::automation_mark_seen),
        )
        .route(
            "/automation_compute_next_run",
            post(handlers::automation::automation_compute_next_run),
        )
        .route(
            "/automation_run_now",
            post(handlers::automation::automation_run_now),
        )
        .route(
            "/automation_cancel_run",
            post(handlers::automation::automation_cancel_run),
        )
        // ─── Token usage dashboard ───
        .route(
            "/token_usage_report",
            post(handlers::token_usage::token_usage_report),
        )
        .route(
            "/token_usage_facets",
            post(handlers::token_usage::token_usage_facets),
        )
        .route(
            "/token_usage_status",
            post(handlers::token_usage::token_usage_status),
        )
        .route(
            "/token_usage_sync",
            post(handlers::token_usage::token_usage_sync),
        )
        // ─── Usage limits ───
        .route(
            "/usage_limits_snapshot",
            post(handlers::usage_limits::usage_limits_snapshot),
        )
        .route(
            "/usage_limits_refresh",
            post(handlers::usage_limits::usage_limits_refresh),
        )
        .route(
            "/usage_limits_save_settings",
            post(handlers::usage_limits::usage_limits_save_settings),
        )
        // ─── Work tasks ───
        .route("/work_task_list", post(handlers::work_task::work_task_list))
        .route("/work_task_get", post(handlers::work_task::work_task_get))
        .route(
            "/work_task_events",
            post(handlers::work_task::work_task_events),
        )
        .route(
            "/work_task_attention_count",
            post(handlers::work_task::work_task_attention_count),
        )
        .route(
            "/work_task_create",
            post(handlers::work_task::work_task_create)
                .layer(DefaultBodyLimit::max(message_body_limit)),
        )
        .route(
            "/work_task_update",
            post(handlers::work_task::work_task_update)
                .layer(DefaultBodyLimit::max(message_body_limit)),
        )
        .route(
            "/work_task_reorder",
            post(handlers::work_task::work_task_reorder),
        )
        .route(
            "/work_task_delete",
            post(handlers::work_task::work_task_delete),
        )
        .route(
            "/work_task_start",
            post(handlers::work_task::work_task_start),
        )
        .route(
            "/work_task_start_all",
            post(handlers::work_task::work_task_start_all),
        )
        .route(
            "/work_task_retry",
            post(handlers::work_task::work_task_retry)
                .layer(DefaultBodyLimit::max(message_body_limit)),
        )
        .route(
            "/work_task_requeue",
            post(handlers::work_task::work_task_requeue)
                .layer(DefaultBodyLimit::max(message_body_limit)),
        )
        .route(
            "/work_task_schedule",
            post(handlers::work_task::work_task_schedule),
        )
        .route(
            "/work_task_return",
            post(handlers::work_task::work_task_return)
                .layer(DefaultBodyLimit::max(message_body_limit)),
        )
        .route(
            "/folder_forge_remote",
            post(handlers::forge::folder_forge_remote),
        )
        .route(
            "/forge_list_issues",
            post(handlers::forge::forge_list_issues),
        )
        .route(
            "/forge_issue_detail",
            post(handlers::forge::forge_issue_detail),
        )
        .route("/forge_read_image", post(handlers::forge::forge_read_image))
        .route(
            "/forge_tab_count",
            post(handlers::forge::forge_tab_count),
        )
        .route(
            "/forge_list_labels",
            post(handlers::forge::forge_list_labels),
        )
        .route(
            "/forge_list_comments",
            post(handlers::forge::forge_list_comments),
        )
        .route(
            "/forge_create_comment",
            post(handlers::forge::forge_create_comment),
        )
        .route(
            "/forge_set_item_state",
            post(handlers::forge::forge_set_item_state),
        )
        .route(
            "/forge_create_issue",
            post(handlers::forge::forge_create_issue),
        )
        .route(
            "/forge_change_detail",
            post(handlers::forge::forge_change_detail),
        )
        .route(
            "/forge_check_summaries",
            post(handlers::forge::forge_check_summaries),
        )
        .route(
            "/forge_approve_workflows",
            post(handlers::forge::forge_approve_workflows),
        )
        .route(
            "/forge_change_files",
            post(handlers::forge::forge_change_files),
        )
        .route("/forge_identity", post(handlers::forge::forge_identity))
        .route(
            "/forge_merge_options",
            post(handlers::forge::forge_merge_options),
        )
        .route(
            "/forge_merge_change",
            post(handlers::forge::forge_merge_change),
        )
        .route(
            "/work_task_create_from_forge",
            post(handlers::forge::work_task_create_from_forge),
        )
        .route(
            "/work_task_create_from_forge_issues",
            post(handlers::forge::work_task_create_from_forge_issues),
        )
        .route(
            "/work_task_lookup_by_source",
            post(handlers::forge::work_task_lookup_by_source),
        )
        .route(
            "/forge_settings_get",
            post(handlers::forge::forge_settings_get),
        )
        .route(
            "/forge_settings_set",
            post(handlers::forge::forge_settings_set),
        )
        .route(
            "/forge_auto_status",
            post(handlers::forge::forge_auto_status),
        )
        .route(
            "/forge_auto_scan_now",
            post(handlers::forge::forge_auto_scan_now),
        )
        .route(
            "/work_task_deliver_pr",
            post(handlers::work_task::work_task_deliver_pr),
        )
        .route(
            "/work_task_cancel",
            post(handlers::work_task::work_task_cancel),
        )
        .route(
            "/work_task_merge",
            post(handlers::work_task::work_task_merge),
        )
        .route(
            "/work_task_merge_unqueue",
            post(handlers::work_task::work_task_merge_unqueue),
        )
        .route(
            "/work_task_guide",
            post(handlers::work_task::work_task_guide)
                .layer(DefaultBodyLimit::max(message_body_limit)),
        )
        .route(
            "/work_task_add_note",
            post(handlers::work_task::work_task_add_note),
        )
        .route(
            "/work_task_stop_background_wait",
            post(handlers::work_task::work_task_stop_background_wait),
        )
        .route(
            "/work_task_complete",
            post(handlers::work_task::work_task_complete),
        )
        .route(
            "/work_task_archive",
            post(handlers::work_task::work_task_archive),
        )
        .route(
            "/work_task_defer",
            post(handlers::work_task::work_task_defer),
        )
        .route(
            "/work_task_set_writeback",
            post(handlers::work_task::work_task_set_writeback),
        )
        .route(
            "/work_task_cleanup",
            post(handlers::work_task::work_task_cleanup),
        )
        .route("/work_task_diff", post(handlers::work_task::work_task_diff))
        .route(
            "/work_task_changed_files",
            post(handlers::work_task::work_task_changed_files),
        )
        .route(
            "/work_task_uncommitted_files",
            post(handlers::work_task::work_task_uncommitted_files),
        )
        .route(
            "/work_task_settings_get",
            post(handlers::work_task::work_task_settings_get),
        )
        .route(
            "/work_task_settings_effective",
            post(handlers::work_task::work_task_settings_effective),
        )
        .route(
            "/work_task_settings_get_own",
            post(handlers::work_task::work_task_settings_get_own),
        )
        .route(
            "/work_task_settings_set",
            post(handlers::work_task::work_task_settings_set),
        )
        .route(
            "/work_task_settings_delete",
            post(handlers::work_task::work_task_settings_delete),
        )
        .route(
            "/work_task_template_list",
            post(handlers::work_task::work_task_template_list),
        )
        .route(
            "/work_task_template_save",
            post(handlers::work_task::work_task_template_save),
        )
        .route(
            "/work_task_template_delete",
            post(handlers::work_task::work_task_template_delete),
        )
        // ─── Workspace background ───
        .route(
            "/background_read",
            post(handlers::background::background_read),
        )
        .route(
            "/background_set",
            // See `BACKGROUND_SET_BODY_LIMIT`.
            post(handlers::background::background_set)
                .layer(DefaultBodyLimit::max(BACKGROUND_SET_BODY_LIMIT)),
        )
        .route(
            "/background_clear",
            post(handlers::background::background_clear),
        )
        .route(
            "/background_market_search",
            post(handlers::background::background_market_search),
        )
        .route(
            "/background_market_asset",
            post(handlers::background::background_market_asset),
        )
        .route(
            "/background_market_download",
            post(handlers::background::background_market_download),
        )
        // ─── Pet ───
        .route("/pet_list", post(handlers::pet::pet_list))
        .route("/pet_get", post(handlers::pet::pet_get))
        .route(
            "/pet_read_spritesheet",
            post(handlers::pet::pet_read_spritesheet),
        )
        .route("/pet_add", post(handlers::pet::pet_add))
        .route("/pet_update_meta", post(handlers::pet::pet_update_meta))
        .route(
            "/pet_replace_sprite",
            post(handlers::pet::pet_replace_sprite),
        )
        .route("/pet_delete", post(handlers::pet::pet_delete))
        .route(
            "/pet_list_importable_codex",
            post(handlers::pet::pet_list_importable_codex),
        )
        .route("/pet_import_codex", post(handlers::pet::pet_import_codex))
        .route(
            "/pet_codex_import_available",
            post(handlers::pet::pet_codex_import_available),
        )
        .route("/pet_get_settings", post(handlers::pet::pet_get_settings))
        .route("/pet_set_active", post(handlers::pet::pet_set_active))
        .route(
            "/pet_save_window_state",
            post(handlers::pet::pet_save_window_state),
        )
        .route(
            "/pet_marketplace_list",
            post(handlers::pet::pet_marketplace_list),
        )
        .route(
            "/pet_marketplace_install",
            post(handlers::pet::pet_marketplace_install),
        )
        .route(
            "/pet_marketplace_asset",
            post(handlers::pet::pet_marketplace_asset),
        )
        .route("/pet_celebrate", post(handlers::pet::pet_celebrate))
        .route(
            "/pet_get_current_state",
            post(handlers::pet::pet_get_current_state),
        )
        .route(
            "/pet_list_active_sessions",
            post(handlers::pet::pet_list_active_sessions),
        )
        // ─── Terminal ───
        .route("/terminal_spawn", post(handlers::terminal::terminal_spawn))
        .route("/terminal_write", post(handlers::terminal::terminal_write))
        .route(
            "/terminal_resize",
            post(handlers::terminal::terminal_resize),
        )
        .route(
            "/terminal_snapshot",
            post(handlers::terminal::terminal_snapshot),
        )
        .route("/terminal_kill", post(handlers::terminal::terminal_kill))
        .route("/terminal_list", post(handlers::terminal::terminal_list))
        .route(
            "/cli_access_status",
            post(handlers::cli_access::cli_access_status),
        )
        .route(
            "/cli_access_set_enabled",
            post(handlers::cli_access::cli_access_set_enabled),
        )
        // ─── Experimental settings ───
        .route(
            "/get_experimental_settings",
            post(handlers::experimental::get_experimental_settings),
        )
        .route(
            "/set_experimental_feature",
            post(handlers::experimental::set_experimental_feature),
        )
        // ─── Extensions ───
        // Every one answers "not enabled" while "Experimental: Extensions" is
        // off. The CLI's `extension` commands and the MCP relay are not here:
        // they are served on the loopback listener only (`cli_run::listener`).
        .route(
            "/extensions_contributions",
            post(handlers::extensions::extensions_contributions),
        )
        .route(
            "/extensions_set_shown_locale",
            post(handlers::extensions::extensions_set_shown_locale),
        )
        .route(
            "/extensions_contribution_deltas",
            post(handlers::extensions::extensions_contribution_deltas),
        )
        .route(
            "/extensions_panel_request",
            post(handlers::extensions::extensions_panel_request),
        )
        .route(
            "/extensions_command_invoke",
            post(handlers::extensions::extensions_command_invoke),
        )
        .route(
            "/extensions_frame_open",
            post(handlers::extensions::extensions_frame_open),
        )
        .route(
            "/extensions_frame_call",
            post(handlers::extensions::extensions_frame_call),
        )
        .route(
            "/extensions_frame_close",
            post(handlers::extensions::extensions_frame_close),
        )
        .route(
            "/extensions_list",
            post(handlers::extensions::extensions_list),
        )
        .route(
            "/extensions_get",
            post(handlers::extensions::extensions_get),
        )
        .route(
            "/extensions_parse_source",
            post(handlers::extensions::extensions_parse_source),
        )
        .route(
            "/extensions_preview_install",
            post(handlers::extensions::extensions_preview_install),
        )
        .route(
            "/extensions_preview_update",
            post(handlers::extensions::extensions_preview_update),
        )
        .route(
            "/extensions_confirm_install",
            post(handlers::extensions::extensions_confirm_install),
        )
        .route(
            "/extensions_discard_preview",
            post(handlers::extensions::extensions_discard_preview),
        )
        .route(
            "/extensions_set_enabled",
            post(handlers::extensions::extensions_set_enabled),
        )
        .route(
            "/extensions_uninstall",
            post(handlers::extensions::extensions_uninstall),
        )
        .route(
            "/extensions_restart",
            post(handlers::extensions::extensions_restart),
        )
        .route(
            "/extensions_check_updates",
            post(handlers::extensions::extensions_check_updates),
        )
        .route(
            "/extensions_logs",
            post(handlers::extensions::extensions_logs),
        )
        .route(
            "/extensions_settings_get",
            post(handlers::extensions::extensions_settings_get),
        )
        .route(
            "/extensions_settings_save",
            post(handlers::extensions::extensions_settings_save),
        )
        .route(
            "/extensions_settings_reset",
            post(handlers::extensions::extensions_settings_reset),
        )
        .route(
            "/extensions_settings_set_secret",
            post(handlers::extensions::extensions_settings_set_secret),
        )
        .route(
            "/extensions_set_auto_answer_permissions",
            post(handlers::extensions::extensions_set_auto_answer_permissions),
        )
        .route(
            "/extensions_set_keep_pages_alive",
            post(handlers::extensions::extensions_set_keep_pages_alive),
        )
        .route(
            "/extensions_open_url_origins",
            post(handlers::extensions::extensions_open_url_origins),
        )
        .route(
            "/extensions_set_open_url_origin",
            post(handlers::extensions::extensions_set_open_url_origin),
        )
        .route(
            "/extensions_sources_get",
            post(handlers::extensions::extensions_sources_get),
        )
        .route(
            "/extensions_index_add",
            post(handlers::extensions::extensions_index_add),
        )
        .route(
            "/extensions_index_remove",
            post(handlers::extensions::extensions_index_remove),
        )
        .route(
            "/extensions_index_refresh",
            post(handlers::extensions::extensions_index_refresh),
        )
        .route(
            "/extensions_index_entries",
            post(handlers::extensions::extensions_index_entries),
        )
        .route(
            "/extensions_npm_set_registry",
            post(handlers::extensions::extensions_npm_set_registry),
        )
        .route(
            "/extensions_npm_set_token",
            post(handlers::extensions::extensions_npm_set_token),
        )
        .route(
            "/extensions_dev_link",
            post(handlers::extensions::extensions_dev_link),
        )
        .route(
            "/extensions_dev_unlink",
            post(handlers::extensions::extensions_dev_unlink),
        )
        // Phase two (plan §8.5).
        .route(
            "/extensions_contrib_request",
            post(handlers::extensions::extensions_contrib_request),
        )
        .route(
            "/extensions_timeline_items",
            post(handlers::extensions::extensions_timeline_items),
        )
        // Agent management: each module brings its routes. None of them is
        // relay-forbidden (`REACHABLE_ROUTE_MODULES` in `web::relay_guard`).
        .merge(handlers::sources::routes())
        .merge(handlers::agent_readiness::routes())
        .merge(handlers::agent_auth::routes())
        .merge(handlers::agent_trust::routes())
        .merge(handlers::conversation_source::routes())
        .merge(handlers::conversation_search::routes())
        .merge(handlers::conversation_stop::routes())
        .merge(handlers::history_transcript::routes())
        .merge(handlers::onboarding::routes())
        .merge(handlers::transcript::routes())
        // `codeg-cli` against this runtime with the main token (how CI reaches
        // a remote server); the loopback listener serves the same handlers.
        .merge(crate::cli_run::http::routes(state.cli_runs.clone()))
        // Catch-all
        .fallback(api_not_found)
        .layer(middleware::from_fn(move |req, next| {
            auth::require_auth(req, next, web_auth.clone())
        }));

    // Public endpoints — no token required.
    // The login page needs to read the user's preferred language before
    // authenticating so it can render in their chosen locale.
    let public_api = Router::new()
        // Image URLs carry short-lived, per-resource capabilities issued by
        // forge_read_image. <img> cannot attach a Bearer header.
        .route(
            "/forge_image/{key}",
            get(crate::forge::image_cache::serve_image),
        )
        .route(
            "/get_system_language_settings",
            post(handlers::system_settings::get_system_language_settings),
        )
        // The Codeg app pairing over direct access: finding which address
        // reaches this Codeg, then presenting the scanned pairing code (the
        // code is the credential) and waiting for the person's answer.
        // Refused through a relay (`relay_guard::RELAY_FORBIDDEN_ROUTES`).
        .route(
            "/direct/pair",
            get(handlers::direct_devices::direct_pair_probe)
                .post(handlers::direct_devices::direct_pair),
        )
        // The CLI's challenge, answered before any token is sent; signed with
        // the main token here (no port: a proxy may hide it).
        .merge(crate::cli_run::http::public_routes(
            state.cli_runs.clone(),
            crate::cli_run::http::HelloKey {
                token: token_for_cli_hello,
                port: None,
            },
        ))
        // Forge webhooks for the repository panel's auto-processing. No forge
        // can send codeg's bearer token, so the delivery authenticates itself:
        // its HMAC signature (GitHub / Gitea) or secret token (GitLab) is
        // checked against the folders' webhook secrets before anything else
        // happens. See `handlers::forge::forge_webhook`.
        .route(
            "/forge_webhook",
            post(handlers::forge::forge_webhook).layer(DefaultBodyLimit::max(
                handlers::forge::WEBHOOK_BODY_LIMIT,
            )),
        )
        .route(
            "/workspace_download/{ticket}",
            get(handlers::workspace_files::download_by_ticket),
        )
        .route(
            "/backup_download/{ticket}",
            get(handlers::backup::backup_download),
        )
        // iframe panels' resources (extensions plan §8.4 P7b): an iframe's
        // sub-resource request cannot carry a Bearer header, so every URL
        // carries a short-lived capability bound to one frame and only
        // reaches that revision's `ui/` files. See
        // `extensions::frame::resources`.
        .route(
            "/extensions/frame/{capability}/{*path}",
            get(crate::extensions::frame::resources::frame_resource),
        )
        // Office watch preview proxy (server mode): the iframe can't carry a
        // Bearer header, so these self-authenticate via a per-watch `?cap=`
        // capability + an SSRF port whitelist. `any` so OPTIONS (CORS preflight)
        // and POST (officecli's /api/edit, /api/selection) reach the handler,
        // not just GET. See `handlers::office_watch_proxy`.
        .route(
            "/office-watch-proxy/{port}",
            any(handlers::office_watch_proxy::proxy_root),
        )
        .route(
            "/office-watch-proxy/{port}/",
            any(handlers::office_watch_proxy::proxy_root),
        )
        .route(
            "/office-watch-proxy/{port}/{*rest}",
            any(handlers::office_watch_proxy::proxy),
        );

    // Wrap every API request in an `http` span (method, path, request id) so a
    // single request's logs — including auth rejections — are correlatable in
    // the viewer. `.instrument()` the downstream future; never `.enter()` across
    // an await, which corrupts the span stack.
    //
    // Layer order: the protected router's `auth::require_auth` layer was added
    // (above) BEFORE this `.layer()`, and this layer is applied to the MERGED
    // router, so it is the OUTERMOST layer. The instrumented `next.run(req)`
    // future therefore wraps routing + auth + handler — auth-reject logs land
    // inside the `http` span.
    let api = public_api.merge(api).layer(middleware::from_fn(
        |req: axum::extract::Request, next: Next| async move {
            let method = req.method().clone();
            // A frame resource's path carries its capability: never logged.
            let path = crate::extensions::frame::resources::redact_resource_path(req.uri().path())
                .into_owned();
            let request_id = uuid::Uuid::new_v4();
            let span = tracing::info_span!("http", %method, %path, %request_id);
            next.run(req).instrument(span).await
        },
    ));

    // WebSocket routes (auth via Sec-WebSocket-Protocol)
    let ws_route = Router::new()
        .route("/ws/events", get(ws::ws_handler))
        .route(
            crate::web::browser_tunnel::frame::TUNNEL_PATH,
            get(crate::web::browser_tunnel::ws_handler),
        )
        .layer(middleware::from_fn(move |req, next| {
            auth::require_auth(req, next, web_auth_for_ws.clone())
        }));

    // Static file serving.
    // Next.js static export produces "folder.html" for "/folder" route.
    // We use a middleware to rewrite "/folder" → "/folder.html" before ServeDir.
    let fallback =
        ServeDir::new(&static_dir).fallback(ServeFile::new(static_dir.join("index.html")));
    let static_files: Router = Router::new()
        .fallback_service(fallback)
        .layer(middleware::from_fn(static_cache_control));

    let static_dir_for_mw = static_dir.clone();
    let html_rewrite = middleware::from_fn(move |req: axum::extract::Request, next: Next| {
        let dir = static_dir_for_mw.clone();
        async move {
            let path = req.uri().path();
            // If path has no extension (not a file) and a .html version exists, rewrite
            if path != "/"
                && !path.contains('.')
                && !path.starts_with("/api")
                && !path.starts_with("/ws")
            {
                let html_path = format!("{}.html", path.trim_end_matches('/'));
                let html_file = dir.join(html_path.trim_start_matches('/'));
                if html_file.exists() {
                    // Rebuild URI with .html suffix preserving query string
                    let new_path = if let Some(q) = req.uri().query() {
                        format!("{}?{}", html_path, q)
                    } else {
                        html_path
                    };
                    if let Ok(new_uri) = new_path.parse::<Uri>() {
                        let (mut parts, body) = req.into_parts();
                        parts.uri = new_uri;
                        let req = axum::extract::Request::from_parts(parts, body);
                        return next.run(req).await;
                    }
                }
            }
            next.run(req).await
        }
    });

    // Codeg Web's SRN sign-in (`srn::web::routes`): its own instance-access
    // check on three routes, none on the callback. Merged after the layers
    // above so the wildcard CORS (meant for Bearer clients) does not cover
    // it, and matched ahead of the static pages and the API's catch-all.
    let srn_routes = crate::srn::web::routes::router(srn_web, web_auth_for_srn);

    Router::new()
        .nest("/api", api)
        .merge(ws_route)
        .fallback_service(static_files)
        .layer(html_rewrite)
        .layer(cors)
        .merge(srn_routes)
        .layer(Extension(state))
        .layer(Extension(shutdown_signal))
        // Compress API JSON and static text assets. Allowlist predicate —
        // binary downloads keep their exact Content-Length (the remote
        // proxy's progress source) and SSE stays unbuffered; see
        // `web::compression`.
        .layer(crate::web::compression::compression_layer())
        // Outermost, and outside everything above on purpose: a request
        // addressed to a bridge hostname is a dev server's, not codeg's, and
        // is answered by the bridge exactly as a listener of its own would —
        // no CORS, no compression, no body limit, no static fallback. Only
        // when `CODEG_BRIDGE_HOST_PATTERN` is set; every other request goes
        // straight through. See `web::browser_bridge`.
        .layer(middleware::from_fn(
            crate::web::browser_bridge::route_by_host,
        ))
        // Which way the request came in, for every handler (the event
        // WebSocket counts only direct-access browsers). Outermost, so nothing
        // inside can run without it.
        .layer(Extension(channel))
}

/// Only `/_next/static/` is fingerprinted: a new build puts its scripts and
/// styles there under new names. Everything else keeps its name from one
/// release to the next, the HTML documents above all, and ServeDir sends no
/// freshness of its own, so a browser would apply heuristic freshness (a tenth
/// of the file's age) and could open the previous release for hours after the
/// server was upgraded. `no-cache` still lets it keep its copy, revalidated on
/// every use.
async fn static_cache_control(
    req: axum::extract::Request,
    next: Next,
) -> axum::response::Response {
    let fingerprinted = req.uri().path().starts_with("/_next/static/");
    let mut response = next.run(req).await;
    // An asset that is not there is answered with index.html, which must not
    // be kept under the asset's name either.
    let html = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/html"));
    if !fingerprinted || html {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    }
    response
}

async fn health_check(Extension(state): Extension<Arc<AppState>>) -> impl IntoResponse {
    // Include the running version so the upgrade UI can confirm — using only a
    // local signal — that a restart actually landed on the new version (and
    // wasn't auto-rolled-back by the supervisor) without depending on the
    // remote update manifest.
    //
    // `nativeContract`: the version of the contract between this computer's
    // `/mobile` page and the Codeg mobile app, which shows the page in its
    // WebView (`apps/codeg-mobile`, `codeg_mobile_core::NATIVE_CONTRACT`).
    // The app refuses a computer that reports none, or a lower one.
    //
    // `relayHostId`: this computer's relay identity, when it has one, so the
    // app can tell that a computer it reaches directly is one it also paired
    // through a relay (`web::device_groups`). Only callers already let in
    // see it, and it is no secret to them: the relay pairing link has it.
    let mut body = serde_json::json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "nativeContract": NATIVE_CONTRACT,
    });
    if let Some(host_id) = handlers::direct_devices::relay_host_id(&state) {
        body["relayHostId"] = serde_json::Value::String(host_id);
    }
    Json(body)
}

/// See `health_check`. Raised together with `codeg_mobile_core::NATIVE_CONTRACT`
/// when the page starts relying on something new from the app.
const NATIVE_CONTRACT: u32 = 1;

async fn api_not_found(uri: axum::http::Uri) -> impl IntoResponse {
    // A mistyped frame resource URL carries a capability: never logged.
    let path = crate::extensions::frame::resources::redact_resource_path(uri.path());
    let command = path.trim_start_matches('/');
    tracing::info!("[WEB] Unimplemented API endpoint: {}", command);
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(serde_json::json!({
            "code": "not_implemented",
            "message": format!("API endpoint '{}' is not available in web mode", command),
        })),
    )
}

#[cfg(test)]
mod tests {
    use crate::web::relay_guard::is_relay_forbidden;

    const ROUTER: &str = include_str!("router.rs");

    /// Each `(module, name)` is the route `/api/<name>`, answered by
    /// `handlers::<module>::<name>`.
    fn assert_routed(routes: &[(&str, &str)]) {
        for (module, name) in routes {
            assert!(
                ROUTER.contains(&format!("\"/{name}\"")),
                "`{name}` has no route"
            );
            assert!(
                ROUTER.contains(&format!("handlers::{module}::{name})")),
                "`/{name}` is not answered by handlers::{module}::{name}"
            );
        }
    }

    /// Push serves requests from devices, those that came in through a
    /// relay tunnel among them, so the tunnel must let it through. (Direct
    /// access reaches every route; the handlers tell the devices apart.)
    #[test]
    fn push_routes_are_reachable_through_a_relay() {
        let names = [
            "push_get_status",
            "push_vapid_key",
            "push_subscribe",
            "push_native_subscribe",
            "push_unsubscribe",
            "push_settings",
            "push_test",
        ];
        assert_routed(&names.map(|name| ("push", name)));
        for name in names {
            assert!(
                !is_relay_forbidden(&format!("/api/{name}")),
                "`{name}` must be reachable through a relay"
            );
        }
    }

    /// Managing direct access, or the SpaceRing region, is never done from a
    /// device that came in through a relay.
    #[test]
    fn direct_device_and_region_routes_are_refused_through_a_relay() {
        let routes = [
            ("direct_devices", "direct_devices_list"),
            ("direct_devices", "direct_devices_register"),
            ("direct_devices", "direct_devices_remove"),
            ("direct_devices", "direct_devices_remove_all"),
            ("relay", "relay_set_srn_region"),
            ("relay", "relay_refresh_srn_regions"),
            ("relay", "relay_measure_srn_regions"),
            ("relay", "relay_get_srn_account_auto_approve"),
            ("relay", "relay_set_srn_account_auto_approve"),
            ("relay", "relay_set_use_proxy"),
        ];
        assert_routed(&routes);
        for (_, name) in routes {
            assert!(
                is_relay_forbidden(&format!("/api/{name}")),
                "`{name}` must be refused through a relay"
            );
        }
    }
}
