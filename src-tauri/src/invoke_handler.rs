//! The desktop app's Tauri commands, registered in groups.
//!
//! A single `tauri::generate_handler!` over all of them expands into one
//! closure: a `match` with an arm per command, each arm inlining that
//! command's argument decoding, call and reply. LLVM optimizes that as one
//! function, on one thread, at a cost that grows faster than the function.
//! (On the macOS runners the server build of the same crates, which has no
//! such closure nor the rest of the desktop code, takes about a third of the
//! desktop build's cargo time.) Here each group is its own `generate_handler!`
//! in its own module, so the release build optimizes smaller functions spread
//! over codegen units, and [`handler`] routes each call to its group by
//! command name.
//!
//! A new command goes into the group listing its module's other commands
//! (any group would work; keep a group to about 40). A command's name is its
//! function's name — no command here uses `#[tauri::command(rename = …)]` —
//! and the router reads the names off the listed paths.

use std::collections::HashMap;

use tauri::ipc::Invoke;
use tauri::Wry;

type Handler = Box<dyn Fn(Invoke<Wry>) -> bool + Send + Sync>;

fn boxed<F>(handler: F) -> Handler
where
    F: Fn(Invoke<Wry>) -> bool + Send + Sync + 'static,
{
    Box::new(handler)
}

/// A group's commands: their paths as source text (`COMMANDS`, for the
/// router) and their `generate_handler!`.
macro_rules! command_group {
    ($($command:tt)*) => {
        pub(super) const COMMANDS: &str = stringify!($($command)*);

        pub(super) fn handler() -> super::Handler {
            super::boxed(tauri::generate_handler![$($command)*])
        }
    };
}

macro_rules! groups {
    ($($group:ident),* $(,)?) => {
        const GROUP_COMMANDS: &[&str] = &[$($group::COMMANDS),*];

        fn group_handlers() -> Vec<Handler> {
            vec![$($group::handler()),*]
        }
    };
}

/// The handler for `tauri::Builder::invoke_handler`: each command routed by
/// name to its group's handler. An unknown name returns `false`, as the one
/// `generate_handler!` did, so Tauri answers it the same way.
pub(crate) fn handler() -> impl Fn(Invoke<Wry>) -> bool + Send + Sync + 'static {
    let handlers = group_handlers();
    let route = route();
    move |invoke| {
        let group = route.get(invoke.message.command()).copied();
        match group {
            Some(group) => handlers[group](invoke),
            None => false,
        }
    }
}

/// Command name → index of its group.
fn route() -> HashMap<&'static str, usize> {
    let mut route = HashMap::new();
    for (group, &commands) in GROUP_COMMANDS.iter().enumerate() {
        for name in command_names(commands) {
            let earlier = route.insert(name, group);
            debug_assert!(earlier.is_none(), "command `{name}` is listed twice");
        }
    }
    route
}

/// The command names in a group's `COMMANDS`: each path's last segment.
fn command_names(commands: &'static str) -> impl Iterator<Item = &'static str> {
    commands
        .split(',')
        .filter_map(|path| path.rsplit("::").next().map(str::trim))
        .filter(|name| !name.is_empty())
}

groups![
    group_01, group_02, group_03, group_04, group_05, group_06, group_07, group_08, group_09,
    group_10, group_11, group_12, group_13, group_14, group_15, group_16, group_17, group_18,
    group_19, group_20, group_21, group_22, group_23, group_24, extensions, relay, direct,
    sources, agent_readiness, agent_auth, agent_trust, conversation_source, conversation_stop,
    onboarding, transcript, history_transcript, conversation_search,
    voice,
];

/// `crate::commands::browser`
mod group_01 {
    command_group! {
        crate::commands::browser::browser_capabilities,
        crate::commands::browser::browser_open_tab,
        crate::commands::browser::browser_close,
        crate::commands::browser::browser_set_bounds,
        crate::commands::browser::browser_set_window_viewport,
        crate::commands::browser::browser_set_visible,
        crate::commands::browser::browser_freeze_frame,
        crate::commands::browser::browser_navigate,
        crate::commands::browser::browser_reload,
        crate::commands::browser::browser_go_back,
        crate::commands::browser::browser_go_forward,
        crate::commands::browser::browser_stop,
        crate::commands::browser::browser_open_devtools,
        crate::commands::browser::browser_get_state,
        crate::commands::browser::browser_list_tabs,
        crate::commands::browser::browser_list_services,
        crate::commands::browser::browser_clear_data,
        crate::commands::browser::browser_find,
        crate::commands::browser::browser_list_downloads,
        crate::commands::browser::browser_reveal_download,
        crate::commands::browser::browser_clear_downloads,
        crate::commands::browser::browser_set_host_rules,
        crate::commands::browser::browser_set_sign_in_user_agent,
        crate::commands::browser::browser_set_blank_page_theme,
        crate::commands::browser::browser_remove_profile,
        crate::commands::browser::browser_doc_open,
        crate::commands::browser::browser_doc_set_mode,
        crate::commands::browser::browser_doc_state,
        crate::commands::browser::browser_agent_grant,
        crate::commands::browser::browser_agent_snapshot,
        crate::commands::browser::browser_agent_act,
        crate::commands::browser::browser_agent_console,
        crate::commands::browser::browser_agent_capture,
        crate::commands::browser::browser_agent_eval,
        crate::commands::browser::browser_eval_decide,
        crate::commands::browser::browser_answer_open_request,
        crate::commands::browser::browser_pick_element,
        crate::commands::browser::browser_pick_cancel,
        crate::commands::browser::browser_page_capture,
        crate::commands::browser::browser_page_console,
    }
}

/// `crate::commands::conversations`, `crate::commands::assistants`
mod group_02 {
    command_group! {
        crate::commands::conversations::list_conversations,
        crate::commands::conversations::get_conversation,
        crate::commands::conversations::list_all_conversations,
        crate::commands::conversations::list_child_conversations,
        crate::commands::conversations::list_opened_tabs,
        crate::commands::conversations::save_opened_tabs,
        crate::commands::conversations::import_local_conversations,
        crate::commands::conversations::scan_importable_sessions,
        crate::commands::conversations::import_selected_sessions,
        crate::commands::conversations::get_folder_conversation,
        crate::commands::conversations::list_folders,
        crate::commands::conversations::get_stats,
        crate::commands::conversations::get_sidebar_data,
        crate::commands::conversations::create_conversation,
        crate::commands::conversations::create_ask_conversation,
        crate::commands::conversations::list_ask_conversations,
        crate::commands::conversations::list_check_conversations,
        crate::commands::conversations::detach_ask_conversation,
        crate::commands::conversations::create_chat_conversation,
        crate::commands::conversations::create_chat_dir,
        crate::commands::conversations::update_conversation_status,
        crate::commands::conversations::update_conversation_title,
        crate::commands::conversations::update_conversation_pinned,
        crate::commands::conversations::mark_conversation_read,
        crate::commands::conversations::delete_conversation,
        crate::commands::conversations::move_conversations,
        crate::commands::assistants::assistant_list,
    }
}

/// `crate::commands::personal_agent`
mod group_03 {
    command_group! {
        crate::commands::personal_agent::personal_agent_get,
        crate::commands::personal_agent::personal_agent_timeline,
        crate::commands::personal_agent::personal_agent_timeline_rows,
        crate::commands::personal_agent::personal_agent_timeline_updated_since,
        crate::commands::personal_agent::personal_agent_items,
        crate::commands::personal_agent::personal_agent_dispatches,
        crate::commands::personal_agent::personal_agent_files,
        crate::commands::personal_agent::personal_agent_stats,
        crate::commands::personal_agent::personal_agent_save,
        crate::commands::personal_agent::personal_agent_send,
        crate::commands::personal_agent::personal_agent_cancel,
        crate::commands::personal_agent::personal_agent_message_nudge,
        crate::commands::personal_agent::personal_agent_pr_merge,
        crate::commands::personal_agent::personal_agent_dispatch_hand,
        crate::commands::personal_agent::personal_agent_work_retry,
        crate::commands::personal_agent::personal_agent_cancel_turn,
        crate::commands::personal_agent::personal_agent_stop_all,
        crate::commands::personal_agent::personal_agent_bots,
        crate::commands::personal_agent::personal_agent_roster_act,
        crate::commands::personal_agent::personal_agent_outputs,
        crate::commands::personal_agent::personal_agent_output_read,
        crate::commands::personal_agent::personal_agent_turn_steps,
        crate::commands::personal_agent::personal_agent_item_act,
        crate::commands::personal_agent::personal_agent_item_undo,
        crate::commands::personal_agent::personal_agent_presence,
        crate::commands::personal_agent::personal_agent_profile,
        crate::commands::personal_agent::personal_agent_profile_update,
        crate::commands::personal_agent::personal_agent_grades,
        crate::commands::personal_agent::personal_agent_history_search,
        crate::commands::personal_agent::personal_agent_history_status,
        crate::commands::personal_agent::personal_agent_history_rebuild,
        crate::commands::personal_agent::personal_agent_today,
        crate::commands::personal_agent::personal_agent_activity,
        crate::commands::personal_agent::personal_agent_activity_dismiss,
        crate::commands::personal_agent::personal_agent_notice_ignore,
        crate::commands::personal_agent::notification_prefs_sync,
    }
}

/// `crate::commands::personal_agent`
mod group_04 {
    command_group! {
        crate::commands::personal_agent::personal_agent_avatar_png,
        crate::commands::personal_agent::personal_agent_card_act,
        crate::commands::personal_agent::personal_agent_dispatch_stop,
        crate::commands::personal_agent::personal_agent_ask_answer,
        crate::commands::personal_agent::personal_agent_conversation_target,
        crate::commands::personal_agent::personal_agent_settings_patch,
        crate::commands::personal_agent::personal_agent_bot_create,
        crate::commands::personal_agent::personal_agent_bot_copy,
        crate::commands::personal_agent::personal_agent_bot_impact,
        crate::commands::personal_agent::personal_agent_bot_delete,
        crate::commands::personal_agent::personal_agent_choice_answer,
        crate::commands::personal_agent::personal_agent_meet_projects,
        crate::commands::personal_agent::personal_agent_starter,
        crate::commands::personal_agent::personal_agent_thread,
        crate::commands::personal_agent::personal_agent_compact,
        crate::commands::personal_agent::personal_agent_new_session,
        crate::commands::personal_agent::personal_agent_resume_auto_compact,
        crate::commands::personal_agent::personal_agent_keepalive,
        crate::commands::personal_agent::personal_agent_resend,
        crate::commands::personal_agent::personal_agent_mark_seen,
        crate::commands::personal_agent::personal_agent_notice_act,
        crate::commands::personal_agent::personal_agent_routines,
        crate::commands::personal_agent::personal_agent_routine_runs,
        crate::commands::personal_agent::personal_agent_routine_save,
        crate::commands::personal_agent::personal_agent_routine_act,
        crate::commands::personal_agent::personal_agent_rules,
        crate::commands::personal_agent::personal_agent_rule_reset,
        crate::commands::personal_agent::personal_agent_answer_question,
        crate::commands::personal_agent::personal_agent_answer_plan,
        crate::commands::personal_agent::personal_agent_respond_permission,
        crate::commands::personal_agent::personal_agent_file_save,
        crate::commands::personal_agent::personal_agent_file_delete,
        crate::commands::personal_agent::personal_agent_skill_switch,
        crate::commands::personal_agent::personal_agent_check_message,
        crate::commands::personal_agent::personal_agent_checks,
        crate::commands::personal_agent::personal_agent_set_workdir,
    }
}

/// `crate::commands::conversation_tags`
mod group_05 {
    command_group! {
        crate::commands::conversation_tags::list_conversation_tags,
        crate::commands::conversation_tags::create_conversation_tag,
        crate::commands::conversation_tags::update_conversation_tag,
        crate::commands::conversation_tags::delete_conversation_tag,
        crate::commands::conversation_tags::reorder_conversation_tags,
        crate::commands::conversation_tags::update_conversation_tags,
        crate::commands::conversation_tags::get_conversation_branch_tag,
        crate::commands::conversation_tags::update_conversation_branch_tag,
    }
}

/// `crate::commands::folders`
mod group_06 {
    command_group! {
        crate::commands::folders::load_folder_history,
        crate::commands::folders::get_folder,
        crate::commands::folders::list_open_folder_details,
        crate::commands::folders::list_all_folder_details,
        crate::commands::folders::open_folder,
        crate::commands::folders::open_worktree_folder,
        crate::commands::folders::resolve_worktree_folder,
        crate::commands::folders::open_folder_in_workspace,
        crate::commands::folders::open_folder_by_id,
        crate::commands::folders::remove_folder_from_workspace,
        crate::commands::folders::list_folder_groups,
        crate::commands::folders::create_folder_group,
        crate::commands::folders::update_folder_group,
        crate::commands::folders::delete_folder_group,
        crate::commands::folders::apply_sidebar_layout,
        crate::commands::folders::set_folder_group,
        crate::commands::folders::update_folder_color,
        crate::commands::folders::update_folder_alias,
        crate::commands::folders::update_folder_default_agent,
        crate::commands::folders::folder_set_source_limits,
        crate::commands::folders::add_folder_to_history,
        crate::commands::folders::remove_folder_from_history,
        crate::commands::folders::create_folder_directory,
        crate::commands::folders::clone_repository,
        crate::commands::folders::get_git_branch,
        crate::commands::folders::get_git_head,
        crate::commands::folders::git_init,
        crate::commands::folders::git_pull,
        crate::commands::folders::git_start_pull_merge,
        crate::commands::folders::git_has_merge_head,
        crate::commands::folders::git_fetch,
        crate::commands::folders::git_update_branch,
    }
}

/// `crate::commands::folders`
mod group_07 {
    command_group! {
        crate::commands::folders::git_push_info,
        crate::commands::folders::git_push,
        crate::commands::folders::git_new_branch,
        crate::commands::folders::git_worktree_add,
        crate::commands::folders::git_checkout,
        crate::commands::folders::git_reset,
        crate::commands::folders::git_list_branches,
        crate::commands::folders::git_stash_push,
        crate::commands::folders::git_stash_pop,
        crate::commands::folders::git_stash_list,
        crate::commands::folders::git_stash_apply,
        crate::commands::folders::git_stash_drop,
        crate::commands::folders::git_stash_clear,
        crate::commands::folders::git_stash_show,
        crate::commands::folders::git_status,
        crate::commands::folders::git_is_tracked,
        crate::commands::folders::git_diff,
        crate::commands::folders::git_diff_with_branch,
        crate::commands::folders::git_show_diff,
        crate::commands::folders::git_show_file,
        crate::commands::folders::git_show_file_base64,
        crate::commands::folders::git_commit,
        crate::commands::folders::git_rollback_file,
        crate::commands::folders::git_add_files,
        crate::commands::folders::git_list_all_branches,
        crate::commands::folders::git_list_remotes,
        crate::commands::folders::git_fetch_remote,
        crate::commands::folders::git_add_remote,
        crate::commands::folders::git_remove_remote,
        crate::commands::folders::git_set_remote_url,
        crate::commands::folders::git_merge,
    }
}

/// `crate::commands::folders`
mod group_08 {
    command_group! {
        crate::commands::folders::git_rebase,
        crate::commands::folders::git_delete_branch,
        crate::commands::folders::git_remove_worktree,
        crate::commands::folders::git_delete_remote_branch,
        crate::commands::folders::git_list_conflicts,
        crate::commands::folders::git_conflict_file_versions,
        crate::commands::folders::git_resolve_conflict,
        crate::commands::folders::git_abort_operation,
        crate::commands::folders::git_continue_operation,
        crate::commands::folders::get_home_directory,
        crate::commands::folders::list_directory_entries,
        crate::commands::folders::list_directory_with_files,
        crate::commands::folders::get_file_tree,
        crate::commands::folders::list_workspace_files,
        crate::commands::folders::read_file_base64,
        crate::commands::folders::read_workspace_file_base64,
        crate::commands::folders::read_file_preview,
        crate::commands::folders::read_file_for_edit,
        crate::commands::folders::save_file_content,
        crate::commands::folders::save_file_copy,
        crate::commands::folders::rename_file_tree_entry,
        crate::commands::folders::move_file_tree_entry,
        crate::commands::folders::delete_file_tree_entry,
        crate::commands::folders::create_file_tree_entry,
        crate::commands::folders::git_log,
        crate::commands::folders::git_current_user,
        crate::commands::folders::git_commit_files,
        crate::commands::folders::git_search_authors,
        crate::commands::folders::git_commit_branches,
    }
}

/// `crate::commands::open_in`, `crate::commands::folder_links`, `crate::commands::canvas`,
/// `crate::commands::commit_message`, `crate::commands::pr_text`,
/// `crate::commands::workspace_state`, `crate::commands::create_directory`,
/// `crate::commands::workspace_file_search`
mod group_09 {
    command_group! {
        crate::commands::open_in::open_in_code,
        crate::commands::open_in::open_local_file,
        crate::commands::folder_links::list_folder_links,
        crate::commands::folder_links::preview_folder_links,
        crate::commands::folder_links::create_folder_links,
        crate::commands::folder_links::rename_folder_link,
        crate::commands::folder_links::repair_folder_link,
        crate::commands::folder_links::remove_folder_link,
        crate::commands::canvas::canvas_list_boards,
        crate::commands::canvas::canvas_create_board,
        crate::commands::canvas::canvas_update_board,
        crate::commands::canvas::canvas_delete_board,
        crate::commands::canvas::canvas_list_nodes,
        crate::commands::canvas::canvas_create_node,
        crate::commands::canvas::canvas_group_into_region,
        crate::commands::canvas::canvas_update_node,
        crate::commands::canvas::canvas_move_nodes,
        crate::commands::canvas::canvas_detach_member,
        crate::commands::canvas::canvas_delete_node,
        crate::commands::canvas::canvas_delete_nodes,
        crate::commands::commit_message::git_generate_commit_message,
        crate::commands::commit_message::git_generate_commit_message_cancel,
        crate::commands::commit_message::get_commit_message_settings,
        crate::commands::commit_message::set_commit_message_settings,
        crate::commands::commit_message::delete_commit_message_settings,
        crate::commands::pr_text::work_task_generate_pr_text,
        crate::commands::pr_text::work_task_generate_pr_text_cancel,
        crate::commands::pr_text::get_pr_text_settings,
        crate::commands::pr_text::set_pr_text_settings,
        crate::commands::pr_text::delete_pr_text_settings,
        crate::commands::workspace_state::start_workspace_state_stream,
        crate::commands::workspace_state::stop_workspace_state_stream,
        crate::commands::workspace_state::get_workspace_snapshot,
        crate::commands::create_directory::create_directory,
        crate::commands::workspace_file_search::search_workspace_files,
        crate::commands::workspace_file_search::cancel_workspace_file_search,
        crate::commands::workspace_file_search::prepare_workspace_file_search,
    }
}

/// `crate::commands::windows`, `crate::commands::remote_workspace`,
/// `crate::commands::workspace_windows`
mod group_10 {
    command_group! {
        crate::commands::windows::open_folder_window,
        crate::commands::windows::open_commit_window,
        crate::commands::windows::open_settings_window,
        crate::commands::windows::open_merge_window,
        crate::commands::windows::open_stash_window,
        crate::commands::windows::open_push_window,
        crate::commands::windows::open_project_boot_window,
        crate::commands::windows::open_import_sessions_window,
        crate::commands::windows::open_welcome_window,
        crate::commands::windows::open_local_workspace,
        crate::commands::windows::open_pet_window,
        crate::commands::windows::close_pet_window,
        crate::commands::windows::pet_window_record_position,
        crate::commands::windows::pet_show_context_menu,
        crate::commands::windows::toggle_pet_panel,
        crate::commands::windows::close_pet_panel,
        crate::commands::windows::resize_pet_panel,
        crate::commands::windows::focus_conversation,
        crate::commands::windows::open_personal_agent_page,
        crate::commands::windows::update_traffic_light_position,
        crate::commands::windows::update_appearance_mode,
        crate::commands::windows::set_tray_locale,
        crate::commands::remote_workspace::list_remote_workspace_connections,
        crate::commands::remote_workspace::create_remote_workspace_connection,
        crate::commands::remote_workspace::update_remote_workspace_connection,
        crate::commands::remote_workspace::delete_remote_workspace_connection,
        crate::commands::remote_workspace::test_remote_workspace_connection,
        crate::commands::remote_workspace::get_remote_workspace_connection,
        crate::commands::remote_workspace::reorder_remote_workspace_connections,
        crate::commands::remote_workspace::open_remote_workspace,
        crate::commands::workspace_windows::take_workspace_restore_failures,
    }
}

/// `crate::commands::remote_proxy`, `crate::deep_link`, `crate::commands::pet`,
/// `crate::commands::background`
mod group_11 {
    command_group! {
        crate::commands::remote_proxy::remote_http_call,
        crate::commands::remote_proxy::remote_cache_forge_image,
        crate::commands::remote_proxy::remote_upload_attachment,
        crate::commands::remote_proxy::remote_upload_workspace_paths,
        crate::commands::remote_proxy::remote_cancel_workspace_transfer,
        crate::commands::remote_proxy::remote_download_workspace_file,
        crate::commands::remote_proxy::remote_download_workspace_dir,
        crate::commands::remote_proxy::read_local_file_for_upload,
        crate::commands::remote_proxy::remote_ws_subscribe,
        crate::commands::remote_proxy::remote_ws_unsubscribe,
        crate::commands::remote_proxy::remote_ws_send_text,
        crate::deep_link::take_pending_deep_link,
        crate::deep_link::take_pending_harness_link,
        crate::commands::pet::pet_list,
        crate::commands::pet::pet_get,
        crate::commands::pet::pet_read_spritesheet,
        crate::commands::pet::pet_add,
        crate::commands::pet::pet_update_meta,
        crate::commands::pet::pet_replace_sprite,
        crate::commands::pet::pet_delete,
        crate::commands::pet::pet_list_importable_codex,
        crate::commands::pet::pet_import_codex,
        crate::commands::pet::pet_codex_import_available,
        crate::commands::pet::pet_get_settings,
        crate::commands::pet::pet_set_active,
        crate::commands::pet::pet_save_window_state,
        crate::commands::pet::pet_marketplace_list,
        crate::commands::pet::pet_marketplace_install,
        crate::commands::pet::pet_marketplace_asset,
        crate::commands::pet::pet_celebrate,
        crate::commands::pet::pet_get_current_state,
        crate::commands::pet::pet_list_active_sessions,
        crate::commands::background::background_read,
        crate::commands::background::background_set,
        crate::commands::background::background_clear,
        crate::commands::background::background_market_search,
        crate::commands::background::background_market_asset,
        crate::commands::background::background_market_download,
    }
}

/// `crate::commands::app_update`, `crate::commands::project_boot`,
/// `crate::commands::system_settings`, `crate::commands::logging`, `crate::commands::collab`, `crate::commands::delegation`,
/// `crate::commands::mcp_service`, `crate::commands::feedback`, `crate::commands::question`,
/// `crate::commands::session_info`, `crate::commands::after_restart`
mod group_12 {
    command_group! {
        crate::commands::app_update::app_update_state,
        crate::commands::app_update::perform_app_update,
        crate::commands::app_update::restart_app,
        crate::commands::project_boot::detect_package_manager,
        crate::commands::project_boot::create_shadcn_project,
        crate::commands::project_boot::detect_hyperframes_skills,
        crate::commands::project_boot::install_hyperframes_skills,
        crate::commands::project_boot::create_hyperframes_project,
        crate::commands::system_settings::get_system_proxy_settings,
        crate::commands::system_settings::update_system_proxy_settings,
        crate::commands::system_settings::get_system_language_settings,
        crate::commands::system_settings::update_system_language_settings,
        crate::commands::system_settings::get_system_terminal_settings,
        crate::commands::system_settings::update_system_terminal_settings,
        crate::commands::system_settings::get_available_terminal_shells,
        crate::commands::system_settings::probe_terminal_shell_path,
        crate::commands::system_settings::get_system_rendering_settings,
        crate::commands::system_settings::update_system_rendering_settings,
        crate::commands::system_settings::get_system_autostart_settings,
        crate::commands::system_settings::update_system_autostart_settings,
        crate::commands::system_settings::get_system_close_behavior_settings,
        crate::commands::system_settings::update_system_close_behavior_settings,
        crate::commands::system_settings::resolve_close_request,
        crate::commands::logging::get_log_settings,
        crate::commands::logging::set_log_settings,
        crate::commands::logging::get_recent_logs,
        crate::commands::logging::list_log_files,
        crate::commands::logging::open_logs_dir,
        crate::commands::collab::get_collab_tree,
        crate::commands::collab::get_collab_at_work,
        crate::commands::collab::stop_collab_agent,
        crate::commands::delegation::get_delegation_settings,
        crate::commands::delegation::set_delegation_settings,
        crate::commands::mcp_service::get_codeg_mcp_service_status,
        crate::commands::mcp_service::start_codeg_mcp_service,
        crate::commands::mcp_service::set_codeg_mcp_tool_group,
        crate::commands::feedback::get_feedback_settings,
        crate::commands::feedback::set_feedback_settings,
        crate::commands::feedback::submit_session_feedback,
        crate::commands::feedback::exchange_session_feedback_handle,
        crate::commands::question::get_question_settings,
        crate::commands::question::set_question_settings,
        crate::commands::question::list_pending_questions,
        crate::commands::session_info::get_session_info_settings,
        crate::commands::session_info::set_session_info_settings,
        crate::commands::after_restart::get_continue_after_restart,
        crate::commands::after_restart::set_continue_after_restart,
    }
}

/// `crate::commands::chat_authoring`, `crate::commands::browser_tools`,
/// `crate::commands::computer_tools`, `crate::commands::computer`,
/// `crate::commands::version_control`
mod group_13 {
    command_group! {
        crate::commands::chat_authoring::get_chat_authoring_settings,
        crate::commands::chat_authoring::set_chat_authoring_settings,
        crate::commands::browser_tools::get_browser_tools_settings,
        crate::commands::browser_tools::set_browser_tools_settings,
        crate::commands::computer_tools::get_computer_tools_settings,
        crate::commands::computer_tools::set_computer_tools_settings,
        crate::commands::computer_tools::set_computer_tools_enabled,
        crate::commands::computer_tools::set_computer_tools_preferences,
        crate::commands::computer::computer_status,
        crate::commands::computer::computer_request_permission,
        crate::commands::computer::computer_open_permission_settings,
        crate::commands::computer::computer_reveal_helper,
        crate::commands::computer::computer_list_shareable_windows,
        crate::commands::computer::computer_window_thumbnail,
        crate::commands::computer::computer_share_window,
        crate::commands::computer::computer_share_windows,
        crate::commands::computer::computer_share_app,
        crate::commands::computer::computer_share_screen,
        crate::commands::computer::computer_revoke_all,
        crate::commands::computer::computer_stop,
        crate::commands::computer::computer_shared_state,
        crate::commands::computer::computer_stop_key_status,
        crate::commands::computer::computer_indicator_fit,
        crate::commands::computer::computer_driver_info,
        crate::commands::computer::computer_driver_install,
        crate::commands::computer::computer_driver_uninstall,
        crate::commands::version_control::detect_git,
        crate::commands::version_control::test_git_path,
        crate::commands::version_control::get_git_settings,
        crate::commands::version_control::update_git_settings,
        crate::commands::version_control::get_github_accounts,
        crate::commands::version_control::validate_github_token,
        crate::commands::version_control::validate_gitlab_token,
        crate::commands::version_control::validate_gitea_token,
        crate::commands::version_control::validate_cnb_token,
        crate::commands::version_control::update_github_accounts,
        crate::commands::version_control::save_account_token,
        crate::commands::version_control::get_account_token,
        crate::commands::version_control::delete_account_token,
    }
}

/// `crate::commands::acp`, `crate::commands::inbox`
mod group_14 {
    command_group! {
        crate::commands::acp::acp_preflight,
        crate::commands::acp::acp_cursor_auth_status,
        crate::commands::acp::acp_cursor_list_models,
        crate::commands::acp::acp_qoder_auth_status,
        crate::commands::acp::acp_connect,
        crate::commands::acp::acp_prompt,
        crate::commands::acp::acp_get_prompt_original,
        crate::commands::acp::acp_set_mode,
        crate::commands::acp::acp_set_config_option,
        crate::commands::acp::acp_set_composer_mode,
        crate::commands::acp::acp_goal_control,
        crate::commands::acp::acp_describe_agent_options,
        crate::commands::acp::acp_cancel,
        crate::commands::acp::acp_fork,
        crate::commands::acp::acp_stop_async_task,
        crate::commands::acp::acp_respond_permission,
        crate::commands::acp::acp_answer_question,
        crate::commands::acp::acp_answer_plan_approval,
        crate::commands::acp::acp_disconnect,
        crate::commands::acp::acp_touch_connection,
        crate::commands::acp::acp_list_connections,
        crate::commands::inbox::get_inbox_summary,
        crate::commands::acp::acp_get_session_snapshot,
        crate::commands::acp::acp_get_session_snapshot_by_conversation,
        crate::commands::acp::acp_find_connection_for_conversation,
        crate::commands::acp::acp_list_agents,
        crate::commands::acp::acp_get_agent_status,
        crate::commands::acp::acp_env_diagnostics,
        crate::commands::acp::acp_download_agent_binary,
        crate::commands::acp::acp_update_system_agent,
        crate::commands::acp::acp_install_uv_tool,
        crate::commands::acp::acp_detect_agent_local_version,
        crate::commands::acp::acp_fetch_agent_latest_release,
    }
}

/// `crate::commands::acp`
mod group_15 {
    command_group! {
        crate::commands::acp::acp_prepare_npx_agent,
        crate::commands::acp::acp_uninstall_agent,
        crate::commands::acp::acp_update_agent_env,
        crate::commands::acp::acp_update_agent_config,
        crate::commands::acp::acp_update_hermes_config,
        crate::commands::acp::acp_update_claude_model_picker,
        crate::commands::acp::acp_update_kimi_code_config,
        crate::commands::acp::acp_update_pi_config,
        crate::commands::acp::acp_load_pi_config,
        crate::commands::acp::acp_list_pi_model_capabilities,
        crate::commands::acp::acp_antigravity_login_start,
        crate::commands::acp::acp_antigravity_login_finish,
        crate::commands::acp::acp_antigravity_login_cancel,
        crate::commands::acp::acp_antigravity_sign_out,
        crate::commands::acp::acp_cursor_trust_workspace,
        crate::commands::acp::acp_open_hermes_setup_terminal,
        crate::commands::acp::acp_reveal_hermes_home,
        crate::commands::acp::acp_reorder_agents,
        crate::commands::acp::opencode_list_plugins,
        crate::commands::acp::opencode_provider_catalog,
        crate::commands::acp::codex_bundled_catalog,
        crate::commands::acp::opencode_add_plugin,
        crate::commands::acp::opencode_remove_plugin,
        crate::commands::acp::acp_prompts_sent,
    }
}

/// `crate::commands::deepseek_settings`, `crate::commands::custom_agents`,
/// `crate::commands::agent_skills::skill_page`, `crate::commands::agent_skills`,
/// `crate::commands::opencode_credentials`, `crate::commands::codex_catalog`,
/// `crate::commands::experts`, `crate::commands::science`, `crate::commands::generative_ui`
mod group_16 {
    command_group! {
        crate::commands::deepseek_settings::acp_load_deepseek_model_catalog,
        crate::commands::deepseek_settings::acp_update_deepseek_model_catalog,
        crate::commands::deepseek_settings::acp_load_deepseek_provider_routes,
        crate::commands::deepseek_settings::acp_update_deepseek_provider_routes,
        crate::commands::custom_agents::acp_list_custom_agents,
        crate::commands::custom_agents::acp_save_custom_agent,
        crate::commands::custom_agents::acp_delete_custom_agent,
        crate::commands::custom_agents::acp_fetch_registry_catalog,
        crate::commands::custom_agents::acp_add_registry_agent,
        crate::commands::custom_agents::acp_current_platform,
        crate::commands::agent_skills::skill_page::acp_list_agent_skills,
        crate::commands::agent_skills::skill_page::acp_save_agent_skill,
        crate::commands::agent_skills::skill_page::acp_delete_agent_skill,
        crate::commands::agent_skills::acp_list_agent_runtime_skills,
        crate::commands::agent_skills::acp_read_agent_skill,
        crate::commands::opencode_credentials::opencode_list_integrations,
        crate::commands::opencode_credentials::opencode_connect_key,
        crate::commands::opencode_credentials::opencode_disconnect_provider,
        crate::commands::codex_catalog::codex_catalog_plan_preview,
        crate::commands::codex_catalog::codex_fetch_endpoint_catalog,
        crate::commands::codex_catalog::codex_endpoint_catalog_published,
        crate::commands::codex_catalog::codex_endpoint_catalog_cached,
        crate::commands::codex_catalog::codex_endpoint_catalog_status,
        crate::commands::codex_catalog::codex_refresh_endpoint_catalog,
        crate::commands::experts::experts_list,
        crate::commands::experts::experts_list_all_install_statuses,
        crate::commands::experts::experts_apply_links,
        crate::commands::experts::experts_read_content,
        crate::commands::experts::experts_open_central_dir,
        crate::commands::science::science_list,
        crate::commands::science::science_list_all_install_statuses,
        crate::commands::science::science_apply_links,
        crate::commands::science::science_read_content,
        crate::commands::generative_ui::generative_ui_skill_info,
        crate::commands::generative_ui::generative_ui_list_all_install_statuses,
        crate::commands::generative_ui::generative_ui_apply_links,
        crate::commands::generative_ui::generative_ui_read_content,
    }
}

/// `crate::commands::custom_skills`, `crate::commands::office_tools`,
/// `crate::commands::folder_commands`, `crate::commands::local_command`,
/// `crate::commands::quick_messages`
mod group_17 {
    command_group! {
        crate::commands::custom_skills::custom_list,
        crate::commands::custom_skills::custom_list_all_install_statuses,
        crate::commands::custom_skills::custom_apply_links,
        crate::commands::custom_skills::custom_read_skill,
        crate::commands::custom_skills::custom_create_skill,
        crate::commands::custom_skills::custom_save_skill,
        crate::commands::custom_skills::custom_duplicate_skill,
        crate::commands::custom_skills::custom_import_skill,
        crate::commands::custom_skills::custom_import_from_agent,
        crate::commands::custom_skills::custom_delete_skills,
        crate::commands::office_tools::officecli_detect,
        crate::commands::office_tools::officecli_install,
        crate::commands::office_tools::officecli_uninstall,
        crate::commands::office_tools::officecli_list_skills,
        crate::commands::office_tools::officecli_sync_skills,
        crate::commands::office_tools::officecli_skill_list_all_install_statuses,
        crate::commands::office_tools::officecli_skill_apply_links,
        crate::commands::office_tools::officecli_skill_read_content,
        crate::commands::office_tools::officecli_render_html,
        crate::commands::office_tools::start_office_watch,
        crate::commands::office_tools::stop_office_watch,
        crate::commands::office_tools::renew_office_watch,
        crate::commands::folder_commands::list_folder_commands,
        crate::commands::folder_commands::create_folder_command,
        crate::commands::folder_commands::update_folder_command,
        crate::commands::folder_commands::delete_folder_command,
        crate::commands::folder_commands::reorder_folder_commands,
        crate::commands::folder_commands::bootstrap_folder_commands_from_package_json,
        crate::commands::local_command::run_local_command,
        crate::commands::quick_messages::quick_messages_list,
        crate::commands::quick_messages::quick_messages_create,
        crate::commands::quick_messages::quick_messages_update,
        crate::commands::quick_messages::quick_messages_delete,
        crate::commands::quick_messages::quick_messages_reorder,
    }
}

/// `crate::commands::automation`, `crate::commands::token_usage`,
/// `crate::commands::usage_limits`
mod group_18 {
    command_group! {
        crate::commands::automation::automation_list,
        crate::commands::automation::automation_get,
        crate::commands::automation::automation_runs,
        crate::commands::automation::automation_create,
        crate::commands::automation::automation_update,
        crate::commands::automation::automation_set_enabled,
        crate::commands::automation::automation_delete,
        crate::commands::automation::automation_mark_seen,
        crate::commands::automation::automation_compute_next_run,
        crate::commands::automation::automation_run_now,
        crate::commands::automation::automation_cancel_run,
        crate::commands::token_usage::token_usage_report,
        crate::commands::token_usage::token_usage_facets,
        crate::commands::token_usage::token_usage_status,
        crate::commands::token_usage::token_usage_sync,
        crate::commands::usage_limits::usage_limits_snapshot,
        crate::commands::usage_limits::usage_limits_refresh,
        crate::commands::usage_limits::usage_limits_save_settings,
    }
}

/// `crate::commands::work_task`, `crate::commands::task_board_commands`
mod group_19 {
    command_group! {
        crate::commands::work_task::work_task_list,
        crate::commands::work_task::work_task_get,
        crate::commands::work_task::work_task_events,
        crate::commands::work_task::work_task_attention_count,
        crate::commands::work_task::work_task_create,
        crate::commands::work_task::work_task_reorder,
        crate::commands::work_task::work_task_delete,
        crate::commands::work_task::work_task_start,
        crate::commands::work_task::work_task_start_all,
        crate::commands::work_task::work_task_retry,
        crate::commands::work_task::work_task_requeue,
        crate::commands::work_task::work_task_schedule,
        crate::commands::work_task::work_task_return,
        crate::commands::work_task::work_task_cancel,
        crate::commands::work_task::work_task_stop_background_wait,
        crate::commands::work_task::work_task_guide,
        crate::commands::work_task::work_task_add_note,
        crate::commands::work_task::work_task_merge,
        crate::commands::work_task::work_task_merge_unqueue,
        crate::commands::work_task::work_task_deliver_pr,
        crate::commands::work_task::work_task_complete,
        crate::commands::work_task::work_task_archive,
        crate::commands::work_task::work_task_defer,
        crate::commands::work_task::work_task_set_writeback,
        crate::commands::work_task::work_task_cleanup,
        crate::commands::work_task::work_task_diff,
        crate::commands::work_task::work_task_changed_files,
        crate::commands::work_task::work_task_uncommitted_files,
        crate::commands::work_task::work_task_settings_get,
        crate::commands::work_task::work_task_settings_get_own,
        crate::commands::work_task::work_task_settings_effective,
        crate::commands::work_task::work_task_settings_set,
        crate::commands::work_task::work_task_settings_delete,
        crate::commands::work_task::work_task_template_list,
        crate::commands::work_task::work_task_template_save,
        crate::commands::work_task::work_task_template_delete,
        crate::commands::task_board_commands::work_task_update,
    }
}

/// `crate::commands::forge`, `crate::commands::terminal`, `crate::commands::mcp`
mod group_20 {
    command_group! {
        crate::commands::forge::folder_forge_remote,
        crate::commands::forge::forge_list_issues,
        crate::commands::forge::forge_issue_detail,
        crate::commands::forge::forge_read_image,
        crate::commands::forge::forge_tab_count,
        crate::commands::forge::forge_list_labels,
        crate::commands::forge::forge_list_comments,
        crate::commands::forge::forge_create_comment,
        crate::commands::forge::forge_set_item_state,
        crate::commands::forge::forge_create_issue,
        crate::commands::forge::forge_change_detail,
        crate::commands::forge::forge_check_summaries,
        crate::commands::forge::forge_approve_workflows,
        crate::commands::forge::forge_change_files,
        crate::commands::forge::forge_identity,
        crate::commands::forge::forge_merge_options,
        crate::commands::forge::forge_merge_change,
        crate::commands::forge::work_task_create_from_forge,
        crate::commands::forge::work_task_create_from_forge_issues,
        crate::commands::forge::work_task_lookup_by_source,
        crate::commands::forge::forge_settings_get,
        crate::commands::forge::forge_settings_set,
        crate::commands::forge::forge_auto_status,
        crate::commands::forge::forge_auto_scan_now,
        crate::commands::terminal::terminal_spawn,
        crate::commands::terminal::terminal_write,
        crate::commands::terminal::terminal_resize,
        crate::commands::terminal::terminal_snapshot,
        crate::commands::terminal::terminal_kill,
        crate::commands::terminal::terminal_list,
        crate::commands::mcp::mcp_scan_local,
        crate::commands::mcp::mcp_list_marketplaces,
        crate::commands::mcp::mcp_search_marketplace,
        crate::commands::mcp::mcp_get_marketplace_server_detail,
        crate::commands::mcp::mcp_install_from_marketplace,
        crate::commands::mcp::mcp_upsert_local_server,
        crate::commands::mcp::mcp_set_server_apps,
        crate::commands::mcp::mcp_remove_server,
    }
}

/// `crate::commands::mcp_engine`, `crate::commands::harness`, `crate::commands::harness_mcp`,
/// `crate::commands::harness_skills`, `crate::commands::harness_plugins`,
/// `crate::commands::harness_updates`, `crate::commands::srn`
mod group_21 {
    command_group! {
        crate::commands::mcp_engine::mcp_inventory,
        crate::commands::mcp_engine::mcp_apply,
        crate::commands::mcp_engine::mcp_parse_snippet,
        crate::commands::harness::harness_status,
        crate::commands::harness::harness_config,
        crate::commands::harness::harness_list,
        crate::commands::harness::harness_item,
        crate::commands::harness::harness_versions,
        crate::commands::harness::harness_releases,
        crate::commands::harness::harness_readme,
        crate::commands::harness::harness_prompt,
        crate::commands::harness::harness_blob,
        crate::commands::harness::srn_asset,
        crate::commands::harness_mcp::harness_mcp_plan,
        crate::commands::harness_mcp::harness_mcp_install,
        crate::commands::harness_mcp::harness_installed,
        crate::commands::harness_mcp::harness_mcp_uninstall,
        crate::commands::harness_skills::harness_skill_plan,
        crate::commands::harness_skills::harness_skill_install,
        crate::commands::harness_skills::harness_skill_uninstall,
        crate::commands::harness_plugins::harness_plugin_plan,
        crate::commands::harness_plugins::harness_plugin_install,
        crate::commands::harness_plugins::harness_plugin_uninstall,
        crate::commands::harness_plugins::harness_plugin_plan_update,
        crate::commands::harness_plugins::harness_plugin_update,
        crate::commands::harness_plugins::harness_plugin_set_host,
        crate::commands::harness_plugins::harness_plugin_set_enabled,
        crate::commands::harness_plugins::harness_plugin_repair,
        crate::commands::harness_plugins::harness_plugin_hook_trust,
        crate::commands::harness_updates::harness_updates,
        crate::commands::harness_updates::harness_check_updates,
        crate::commands::srn::srn_account,
        crate::commands::srn::srn_sign_in,
        crate::commands::srn::srn_reopen_sign_in,
        crate::commands::srn::srn_cancel_sign_in,
        crate::commands::srn::srn_check_online,
        crate::commands::srn::srn_sign_out,
        crate::commands::srn::srn_open_manage_connections,
    }
}

/// `crate::skills::commands`, `crate::commands::notification`, `crate::commands::file_io`,
/// `crate::commands::clipboard`, `crate::commands::config_sync`
mod group_22 {
    command_group! {
        crate::skills::commands::skills_inventory,
        crate::skills::commands::skills_apply_links,
        crate::skills::commands::skills_adopt,
        crate::skills::commands::skills_repair_link,
        crate::skills::commands::skills_backups,
        crate::skills::commands::skills_backup_restore,
        crate::skills::commands::skills_backup_delete,
        crate::commands::notification::send_notification,
        crate::commands::notification::notification_identity,
        crate::commands::notification::open_system_notification_settings,
        crate::commands::file_io::save_binary_file,
        crate::commands::file_io::save_text_file,
        crate::commands::file_io::save_pasted_attachment,
        crate::commands::clipboard::copy_files_to_clipboard,
        crate::commands::clipboard::read_clipboard_files,
        crate::commands::clipboard::read_primary_selection,
        crate::commands::config_sync::config_sync_export_file,
        crate::commands::config_sync::config_sync_peek_file,
        crate::commands::config_sync::config_sync_import_file,
        crate::commands::config_sync::config_sync_get_settings,
        crate::commands::config_sync::config_sync_update_settings,
        crate::commands::config_sync::config_sync_get_state,
        crate::commands::config_sync::config_sync_test_connection,
        crate::commands::config_sync::config_sync_upload_now,
        crate::commands::config_sync::config_sync_peek_remote,
        crate::commands::config_sync::config_sync_download_apply,
        crate::commands::config_sync::config_sync_export_content,
        crate::commands::config_sync::config_sync_peek_content,
        crate::commands::config_sync::config_sync_import_content,
        crate::commands::config_sync::config_sync_list_rollbacks,
        crate::commands::config_sync::config_sync_apply_rollback,
        crate::commands::config_sync::config_sync_mirror_appearance,
    }
}

/// `crate::commands::backup`, `crate::commands::chat_channel`, `crate::commands::model_provider`
mod group_23 {
    command_group! {
        crate::commands::backup::backup_create,
        crate::commands::backup::backup_prepare_source,
        crate::commands::backup::backup_release_source,
        crate::commands::backup::backup_scan_external_conflicts,
        crate::commands::backup::backup_restore_stage,
        crate::commands::backup::backup_cancel,
        crate::commands::backup::backup_list_safety_snapshots,
        crate::commands::backup::backup_rollback,
        crate::commands::backup::backup_discard_pending,
        crate::commands::backup::backup_active_agents,
        crate::commands::chat_channel::list_chat_channels,
        crate::commands::chat_channel::create_chat_channel,
        crate::commands::chat_channel::update_chat_channel,
        crate::commands::chat_channel::delete_chat_channel,
        crate::commands::chat_channel::save_chat_channel_token,
        crate::commands::chat_channel::get_chat_channel_has_token,
        crate::commands::chat_channel::delete_chat_channel_token,
        crate::commands::chat_channel::connect_chat_channel,
        crate::commands::chat_channel::disconnect_chat_channel,
        crate::commands::chat_channel::test_chat_channel,
        crate::commands::chat_channel::get_chat_channel_status,
        crate::commands::chat_channel::list_chat_channel_messages,
        crate::commands::chat_channel::get_chat_command_prefix,
        crate::commands::chat_channel::set_chat_command_prefix,
        crate::commands::chat_channel::get_chat_event_filter,
        crate::commands::chat_channel::set_chat_event_filter,
        crate::commands::chat_channel::get_chat_event_webhooks,
        crate::commands::chat_channel::set_chat_event_webhooks,
        crate::commands::chat_channel::get_chat_event_top_level_only,
        crate::commands::chat_channel::set_chat_event_top_level_only,
        crate::commands::chat_channel::get_chat_message_language,
        crate::commands::chat_channel::set_chat_message_language,
        crate::commands::chat_channel::weixin_get_qrcode,
        crate::commands::chat_channel::weixin_check_qrcode,
        crate::commands::model_provider::list_model_providers,
        crate::commands::model_provider::create_model_provider,
        crate::commands::model_provider::update_model_provider,
        crate::commands::model_provider::delete_model_provider,
        crate::commands::model_provider::model_provider_delete_impact,
        crate::commands::model_provider::model_provider_reveal_key,
        crate::commands::model_provider::model_provider_test,
        crate::commands::model_provider::list_provider_models,
    }
}

/// `crate::web`, `crate::commands::cli_access`, `crate::commands::experimental`
mod group_24 {
    command_group! {
        crate::web::start_web_server,
        crate::web::stop_web_server,
        crate::web::get_web_server_status,
        crate::web::get_web_service_config,
        crate::web::update_web_service_config,
        crate::web::probe_web_service_port,
        crate::web::web_service_online_clients,
        crate::commands::cli_access::cli_access_status,
        crate::commands::cli_access::cli_access_set_enabled,
        crate::commands::cli_access::cli_tool_status,
        crate::commands::cli_access::cli_tool_install,
        crate::commands::experimental::get_experimental_settings,
        crate::commands::experimental::set_experimental_feature,
    }
}

/// `crate::commands::extensions`, the extension system's commands
mod extensions {
    command_group! {
        crate::commands::extensions::extensions_contributions,
        crate::commands::extensions::extensions_set_shown_locale,
        crate::commands::extensions::extensions_contribution_deltas,
        crate::commands::extensions::extensions_panel_request,
        crate::commands::extensions::extensions_command_invoke,
        crate::commands::extensions::extensions_frame_open,
        crate::commands::extensions::extensions_frame_call,
        crate::commands::extensions::extensions_frame_close,
        crate::commands::extensions::extensions_frame_resource_base,
        crate::commands::extensions::extensions_list,
        crate::commands::extensions::extensions_get,
        crate::commands::extensions::extensions_parse_source,
        crate::commands::extensions::extensions_preview_install,
        crate::commands::extensions::extensions_preview_update,
        crate::commands::extensions::extensions_confirm_install,
        crate::commands::extensions::extensions_discard_preview,
        crate::commands::extensions::extensions_set_enabled,
        crate::commands::extensions::extensions_uninstall,
        crate::commands::extensions::extensions_restart,
        crate::commands::extensions::extensions_check_updates,
        crate::commands::extensions::extensions_logs,
        crate::commands::extensions::extensions_settings_get,
        crate::commands::extensions::extensions_settings_save,
        crate::commands::extensions::extensions_settings_reset,
        crate::commands::extensions::extensions_settings_set_secret,
        crate::commands::extensions::extensions_set_auto_answer_permissions,
        crate::commands::extensions::extensions_set_keep_pages_alive,
        crate::commands::extensions::extensions_open_url_origins,
        crate::commands::extensions::extensions_set_open_url_origin,
        crate::commands::extensions::extensions_sources_get,
        crate::commands::extensions::extensions_index_add,
        crate::commands::extensions::extensions_index_remove,
        crate::commands::extensions::extensions_index_refresh,
        crate::commands::extensions::extensions_index_entries,
        crate::commands::extensions::extensions_npm_set_registry,
        crate::commands::extensions::extensions_npm_set_token,
        crate::commands::extensions::extensions_dev_link,
        crate::commands::extensions::extensions_dev_unlink,
        crate::commands::extensions::extensions_contrib_request,
        crate::commands::extensions::extensions_timeline_items,
    }
}

/// `crate::commands::relay`, relay access (remote access through a relay)
mod relay {
    command_group! {
        crate::commands::relay::relay_get_status,
        crate::commands::relay::relay_set_srn_enabled,
        crate::commands::relay::relay_set_srn_region,
        crate::commands::relay::relay_refresh_srn_regions,
        crate::commands::relay::relay_measure_srn_regions,
        crate::commands::relay::relay_get_srn_account_auto_approve,
        crate::commands::relay::relay_set_srn_account_auto_approve,
        crate::commands::relay::relay_set_use_proxy,
        crate::commands::relay::relay_add_own,
        crate::commands::relay::relay_update_own,
        crate::commands::relay::relay_remove_own,
        crate::commands::relay::relay_start_pairing,
        crate::commands::relay::relay_cancel_pairing,
        crate::commands::relay::relay_list_devices,
        crate::commands::relay::relay_rename_device,
        crate::commands::relay::relay_remove_device,
        crate::commands::relay::relay_list_approvals,
        crate::commands::relay::relay_decide_approval,
        crate::commands::relay::relay_reset_identity,
    }
}

/// `crate::commands::direct_devices`, the direct-access browsers with their
/// own token (registering one is web only: it takes the shared token)
mod direct {
    command_group! {
        crate::commands::direct_devices::direct_devices_list,
        crate::commands::direct_devices::direct_devices_remove,
        crate::commands::direct_devices::direct_devices_remove_all,
        crate::commands::direct_devices::direct_devices_pairing_start,
        crate::commands::direct_devices::direct_devices_pairing_cancel,
        crate::commands::direct_devices::direct_devices_list_approvals,
        crate::commands::direct_devices::direct_devices_decide_approval,
    }
}

/// `crate::commands::sources`
mod sources {
    command_group! {
        crate::commands::sources::sources_list,
        crate::commands::sources::source_preview,
        crate::commands::sources::source_get_env,
        crate::commands::sources::source_built_in_providers,
        crate::commands::sources::source_add_found,
        crate::commands::sources::source_add_login,
        crate::commands::sources::source_add_finish,
        crate::commands::sources::source_add_cancel,
        crate::commands::sources::source_add_key,
        crate::commands::sources::source_add_provider,
        crate::commands::sources::source_add_built_in,
        crate::commands::sources::source_save_as_provider,
        crate::commands::sources::source_use_in_terminal,
        crate::commands::sources::source_update,
        crate::commands::sources::sources_reorder,
        crate::commands::sources::source_policy_set,
        crate::commands::sources::source_repair_sharing,
        crate::commands::sources::source_remove_impact,
        crate::commands::sources::source_remove,
        crate::commands::sources::source_upgrade_notes,
        crate::commands::sources::source_upgrade_note_seen,
    }
}

/// `crate::commands::agent_readiness` (task B7)
mod agent_readiness {
    command_group! {
        crate::commands::agent_readiness::agent_readiness_list,
        crate::commands::agent_readiness::agent_readiness_refresh,
        crate::commands::agent_readiness::agent_readiness_apply_fix,
        crate::commands::agent_readiness::agent_readiness_upgrade,
        crate::commands::agent_readiness::agent_readiness_cancel_install,
        crate::commands::agent_readiness::agent_readiness_install_plan,
        crate::commands::agent_readiness::agent_readiness_diagnostics,
        crate::commands::agent_readiness::agent_readiness_choose_binary,
        crate::commands::agent_readiness::agent_readiness_run_update,
    }
}

/// `crate::commands::agent_auth` (task B8)
mod agent_auth {
    command_group! {
        crate::commands::agent_auth::agent_auth_start,
        crate::commands::agent_auth::agent_auth_submit_code,
        crate::commands::agent_auth::agent_auth_cancel,
        crate::commands::agent_auth::agent_auth_sign_out,
        crate::commands::agent_auth::agent_auth_flow,
    }
}

/// `crate::commands::agent_trust` (task B9b)
mod agent_trust {
    command_group! {
        crate::commands::agent_trust::agent_trust_list,
        crate::commands::agent_trust::agent_trust_revoke,
    }
}

/// `crate::commands::conversation_source`
mod conversation_source {
    command_group! {
        crate::commands::conversation_source::conversation_source_get,
        crate::commands::conversation_source::source_switch_options,
        crate::commands::conversation_source::source_switch,
        crate::commands::conversation_source::conversation_set_stays,
        crate::commands::conversation_source::agent_switch_options,
        crate::commands::conversation_source::agent_switch_settle,
    }
}

/// `crate::commands::conversation_stop`
mod conversation_stop {
    command_group! {
        crate::commands::conversation_stop::conversation_stop_get,
        crate::commands::conversation_stop::conversation_stops_list,
        crate::commands::conversation_stop::source_stop_answer,
    }
}

/// `crate::commands::conversation_search`
mod conversation_search {
    command_group! {
        crate::commands::conversation_search::conversation_search,
        crate::commands::conversation_search::conversation_search_locate,
        crate::commands::conversation_search::conversation_search_status,
        crate::commands::conversation_search::conversation_search_set_enabled,
        crate::commands::conversation_search::conversation_find,
    }
}

/// `crate::commands::history_transcript` (task A24)
mod history_transcript {
    command_group! {
        crate::commands::history_transcript::conversation_history_transcript,
        crate::commands::history_transcript::conversation_history_transcript_page,
        crate::commands::history_transcript::conversation_history_transcript_outline,
        crate::commands::history_transcript::conversation_history_session_transcript,
        crate::commands::history_transcript::conversation_reply_stats,
        crate::commands::history_transcript::conversation_history_transcript_items,
        crate::commands::history_transcript::conversation_history_session_transcript_items,
    }
}

/// `crate::commands::onboarding` (task B13)
mod onboarding {
    command_group! {
        crate::commands::onboarding::onboarding_state,
        crate::commands::onboarding::onboarding_set_step,
        crate::commands::onboarding::onboarding_finish,
        crate::commands::onboarding::onboarding_should_offer_guide,
        crate::commands::onboarding::onboarding_upgraded_agents,
    }
}

/// `crate::commands::transcript` (task A2p2)
mod transcript {
    command_group! {
        crate::commands::transcript::conversation_transcript_snapshot,
        crate::commands::transcript::conversation_transcript_page,
        crate::commands::transcript::conversation_transcript_outline,
        crate::commands::transcript::conversation_transcript_items,
        crate::commands::transcript::conversation_request_respond,
    }
}

/// `crate::commands::voice`, `crate::commands::voice_mic`, voice input
mod voice {
    command_group! {
        crate::commands::voice::voice_get_status,
        crate::commands::voice::voice_get_settings,
        crate::commands::voice::voice_set_settings,
        crate::commands::voice::voice_model_download,
        crate::commands::voice::voice_model_cancel,
        crate::commands::voice::voice_model_delete,
        crate::commands::voice::voice_prepare,
        crate::commands::voice::voice_cloud_test,
        crate::commands::voice::voice_start,
        crate::commands::voice::voice_append,
        crate::commands::voice::voice_finish,
        crate::commands::voice::voice_polish_prepare,
        crate::commands::voice::voice_polish,
        crate::commands::voice::voice_cancel,
        crate::commands::voice_mic::voice_mic_permission,
        crate::commands::voice_mic::voice_open_mic_settings,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{command_names, route, GROUP_COMMANDS};

    #[test]
    fn every_command_is_listed_in_exactly_one_group() {
        let mut seen = HashSet::new();
        for &commands in GROUP_COMMANDS {
            for name in command_names(commands) {
                assert!(
                    name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric()),
                    "{name:?} is not a command name"
                );
                assert!(seen.insert(name), "command `{name}` is listed twice");
            }
        }
        assert_eq!(route().len(), seen.len());
        assert_eq!(route().get("browser_capabilities"), Some(&0));
    }

    #[test]
    fn command_names_are_the_paths_last_segments() {
        let names: Vec<_> = command_names("crate :: a :: b, c :: d,").collect();
        assert_eq!(names, ["b", "d"]);
    }
}
