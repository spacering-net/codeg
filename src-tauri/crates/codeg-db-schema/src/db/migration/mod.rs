use sea_orm_migration::prelude::*;

mod m20260211_000001_init;
mod m20260219_000001_folder_command;
mod m20260221_000001_folder_is_open;
mod m20260226_000001_agent_setting;
mod m20260227_000001_folder_parent_branch;
mod m20260330_000001_chat_channel;
mod m20260401_000001_chat_channel_sender_context;
mod m20260404_000001_model_provider;
mod m20260406_000001_agent_setting_model_provider;
mod m20260420_000001_opened_tabs;
mod m20260422_000001_folder_sort_order;
mod m20260423_000001_drop_folder_parent_branch;
mod m20260424_000001_folder_color;
mod m20260424_000002_quick_message;
mod m20260513_000001_remote_workspace_connection;
mod m20260518_000001_model_provider_single_type_and_model;
mod m20260522_000001_delegation_columns;
mod m20260607_000001_folder_parent_id;
mod m20260608_000001_conversation_title_locked;
mod m20260610_000001_conversation_pinned_at;
mod m20260611_000001_folder_is_chat;
mod m20260612_000001_conversation_folder_kind;
mod m20260621_000001_automation;
mod m20260630_000001_conversation_parent_id_index;
mod m20260703_000001_chat_channel_thread_binding;
mod m20260717_000001_folder_alias;
mod m20260726_000001_custom_agent;
mod m20260727_000001_custom_agent_skills;
mod m20260728_000001_custom_agent_skills_dir;
mod m20260728_000002_custom_agent_source;
mod m20260801_000001_work_task;
mod m20260801_000002_work_task_p2;
mod m20260801_000003_work_task_template;
mod m20260803_000001_folder_link;
mod m20260803_000001_token_usage;
mod m20260807_000001_work_task_scheduled_at;
mod m20260808_000001_custom_agent_supports_mcp;
mod m20260817_000001_work_task_conversation_title;
mod m20260818_000001_work_task_source;
mod m20260819_000001_work_task_completion_kind;
mod m20260825_000001_remote_workspace_connection_headers;
mod m20260829_000001_folder_group;
mod m20260830_000001_canvas_node;
mod m20260831_000001_canvas_node_group_grid;
mod m20260907_000001_canvas_node_path;
mod m20260929_000001_canvas_board;
mod m20260930_000001_agent_setting_drop_adapter_channel;
mod m20261006_000001_conversation_tag;
mod m20261015_000001_kiro_builtin_agent;
mod m20261015_000001_work_task_deferred_at;
mod m20261016_000001_assistant;
mod m20261016_000002_conversation_assistant;
mod m20261017_000002_conversation_source;
mod m20261020_000001_folder_command_run_local;
mod m20261022_000001_tool_approval;
mod m20261022_000001_work_task_delivery;
mod m20261106_000001_work_task_source_key;
mod m20261112_000001_work_task_writeback_drafts;
mod m20261116_000001_srn_web;
mod m20261123_000001_conversation_selector_state;
mod m20261125_000001_personal_agent;
mod m20261125_000002_personal_agent_item_closure;
mod m20261125_000003_personal_agent_indexes;
mod m20261128_000001_personal_agent_watch_error_kind;
mod m20261130_000001_model_provider_protocols;
mod m20261201_000001_personal_agent_handoff;
mod m20261206_000001_personal_agent_turn_step;
mod m20261207_000001_extensions;
mod m20261208_000001_extension_timeline;
mod m20261209_000001_work_task_extension_source;
mod m20261216_000001_relay;
mod m20261217_000001_direct_device;
mod m20261218_000001_conversation_read_state;
mod m20261220_000001_device_group;
mod m20261221_000001_native_push;
mod m20261222_000001_agent_instances;
mod m20261222_000002_native_cutover;
mod m20261225_000001_conversation_cut_off;
mod m20261226_000001_sources;
mod m20261227_000001_conversation_background_work;
mod m20261229_000001_agent_switch;
mod m20261229_000002_turn_failed;
mod m20261229_000003_sent_prompt;
mod m20261230_000001_conversation_search;
mod m20261230_000002_left_route;
mod m20261230_000003_custom_agent_client_capabilities;
mod m20261231_000001_next_keep_all;
mod m20261231_000002_agent_collab;
mod m20270102_000001_agent_collab_ids;
mod m20270102_000002_collab_message_crossed;

/// What some migrations froze of the app's code as it was when they were
/// written, so what they convert never changes with it. Public so the root
/// crate can test that the live code still agrees.
#[doc(hidden)]
pub mod frozen {
    pub use super::m20261125_000001_personal_agent::default_avatar_json;
    pub use super::m20261130_000001_model_provider_protocols::legacy;
}

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20260211_000001_init::Migration),
            Box::new(m20260219_000001_folder_command::Migration),
            Box::new(m20260221_000001_folder_is_open::Migration),
            Box::new(m20260226_000001_agent_setting::Migration),
            Box::new(m20260227_000001_folder_parent_branch::Migration),
            Box::new(m20260330_000001_chat_channel::Migration),
            Box::new(m20260401_000001_chat_channel_sender_context::Migration),
            Box::new(m20260404_000001_model_provider::Migration),
            Box::new(m20260406_000001_agent_setting_model_provider::Migration),
            Box::new(m20260420_000001_opened_tabs::Migration),
            Box::new(m20260422_000001_folder_sort_order::Migration),
            Box::new(m20260423_000001_drop_folder_parent_branch::Migration),
            Box::new(m20260424_000001_folder_color::Migration),
            Box::new(m20260424_000002_quick_message::Migration),
            Box::new(m20260513_000001_remote_workspace_connection::Migration),
            Box::new(m20260518_000001_model_provider_single_type_and_model::Migration),
            Box::new(m20260522_000001_delegation_columns::Migration),
            Box::new(m20260607_000001_folder_parent_id::Migration),
            Box::new(m20260608_000001_conversation_title_locked::Migration),
            Box::new(m20260610_000001_conversation_pinned_at::Migration),
            Box::new(m20260611_000001_folder_is_chat::Migration),
            Box::new(m20260612_000001_conversation_folder_kind::Migration),
            Box::new(m20260621_000001_automation::Migration),
            Box::new(m20260630_000001_conversation_parent_id_index::Migration),
            Box::new(m20260703_000001_chat_channel_thread_binding::Migration),
            Box::new(m20260717_000001_folder_alias::Migration),
            Box::new(m20260726_000001_custom_agent::Migration),
            Box::new(m20260727_000001_custom_agent_skills::Migration),
            Box::new(m20260728_000001_custom_agent_skills_dir::Migration),
            Box::new(m20260728_000002_custom_agent_source::Migration),
            Box::new(m20260801_000001_work_task::Migration),
            Box::new(m20260801_000002_work_task_p2::Migration),
            Box::new(m20260801_000003_work_task_template::Migration),
            Box::new(m20260803_000001_folder_link::Migration),
            Box::new(m20260803_000001_token_usage::Migration),
            Box::new(m20260807_000001_work_task_scheduled_at::Migration),
            Box::new(m20260808_000001_custom_agent_supports_mcp::Migration),
            Box::new(m20260817_000001_work_task_conversation_title::Migration),
            Box::new(m20260818_000001_work_task_source::Migration),
            Box::new(m20260819_000001_work_task_completion_kind::Migration),
            Box::new(m20260825_000001_remote_workspace_connection_headers::Migration),
            Box::new(m20260829_000001_folder_group::Migration),
            Box::new(m20260830_000001_canvas_node::Migration),
            Box::new(m20260831_000001_canvas_node_group_grid::Migration),
            Box::new(m20260907_000001_canvas_node_path::Migration),
            Box::new(m20260929_000001_canvas_board::Migration),
            Box::new(m20260930_000001_agent_setting_drop_adapter_channel::Migration),
            Box::new(m20261006_000001_conversation_tag::Migration),
            Box::new(m20261015_000001_kiro_builtin_agent::Migration),
            Box::new(m20261015_000001_work_task_deferred_at::Migration),
            Box::new(m20261016_000001_assistant::Migration),
            Box::new(m20261016_000002_conversation_assistant::Migration),
            Box::new(m20261017_000002_conversation_source::Migration),
            Box::new(m20261020_000001_folder_command_run_local::Migration),
            Box::new(m20261022_000001_tool_approval::Migration),
            Box::new(m20261022_000001_work_task_delivery::Migration),
            Box::new(m20261106_000001_work_task_source_key::Migration),
            Box::new(m20261112_000001_work_task_writeback_drafts::Migration),
            Box::new(m20261116_000001_srn_web::Migration),
            Box::new(m20261123_000001_conversation_selector_state::Migration),
            Box::new(m20261125_000001_personal_agent::Migration),
            Box::new(m20261125_000002_personal_agent_item_closure::Migration),
            Box::new(m20261125_000003_personal_agent_indexes::Migration),
            Box::new(m20261128_000001_personal_agent_watch_error_kind::Migration),
            Box::new(m20261130_000001_model_provider_protocols::Migration),
            Box::new(m20261201_000001_personal_agent_handoff::Migration),
            Box::new(m20261206_000001_personal_agent_turn_step::Migration),
            Box::new(m20261207_000001_extensions::Migration),
            Box::new(m20261208_000001_extension_timeline::Migration),
            Box::new(m20261209_000001_work_task_extension_source::Migration),
            Box::new(m20261216_000001_relay::Migration),
            Box::new(m20261217_000001_direct_device::Migration),
            Box::new(m20261218_000001_conversation_read_state::Migration),
            Box::new(m20261220_000001_device_group::Migration),
            Box::new(m20261221_000001_native_push::Migration),
            Box::new(m20261222_000001_agent_instances::Migration),
            Box::new(m20261222_000002_native_cutover::Migration),
            Box::new(m20261225_000001_conversation_cut_off::Migration),
            Box::new(m20261226_000001_sources::Migration),
            Box::new(m20261227_000001_conversation_background_work::Migration),
            Box::new(m20261229_000001_agent_switch::Migration),
            Box::new(m20261229_000002_turn_failed::Migration),
            Box::new(m20261229_000003_sent_prompt::Migration),
            Box::new(m20261230_000001_conversation_search::Migration),
            Box::new(m20261230_000002_left_route::Migration),
            Box::new(m20261230_000003_custom_agent_client_capabilities::Migration),
            Box::new(m20261231_000001_next_keep_all::Migration),
            Box::new(m20261231_000002_agent_collab::Migration),
            Box::new(m20270102_000001_agent_collab_ids::Migration),
            Box::new(m20270102_000002_collab_message_crossed::Migration),
        ]
    }
}

#[cfg(test)]
mod tests {
    use sea_orm_migration::MigratorTrait;

    use crate::db::migration::Migrator;

    /// A backup records the last migration here as its schema version, and a
    /// build refuses a backup naming a migration it does not know. A new
    /// migration listed ahead of a released one (an easy slip when a rebase
    /// conflicts on this list) leaves the released name last, so that release
    /// accepts the newer backup and then cannot start on the migration the
    /// restore brought in. Names are dated when written, so name order keeps
    /// the newest migration last. A new migration whose name sorts before a
    /// released one needs a later name, not an earlier place in the list.
    #[test]
    fn migrations_are_listed_in_name_order() {
        let names: Vec<String> = Migrator::migrations()
            .iter()
            .map(|m| m.name().to_string())
            .collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
    }

    /// A backup names the last migration it was made at, and old databases
    /// are told apart by the names recorded in `seaql_migrations`: every
    /// released migration keeps its name and place. (The names come from
    /// each file's name, so moving or renaming a file changes them.) A new
    /// migration is added at the end of this list as well.
    #[test]
    fn migrations_are_the_released_ones_in_order() {
        let names: Vec<String> = Migrator::migrations()
            .iter()
            .map(|m| m.name().to_string())
            .collect();
        let released = [
            "m20260211_000001_init",
            "m20260219_000001_folder_command",
            "m20260221_000001_folder_is_open",
            "m20260226_000001_agent_setting",
            "m20260227_000001_folder_parent_branch",
            "m20260330_000001_chat_channel",
            "m20260401_000001_chat_channel_sender_context",
            "m20260404_000001_model_provider",
            "m20260406_000001_agent_setting_model_provider",
            "m20260420_000001_opened_tabs",
            "m20260422_000001_folder_sort_order",
            "m20260423_000001_drop_folder_parent_branch",
            "m20260424_000001_folder_color",
            "m20260424_000002_quick_message",
            "m20260513_000001_remote_workspace_connection",
            "m20260518_000001_model_provider_single_type_and_model",
            "m20260522_000001_delegation_columns",
            "m20260607_000001_folder_parent_id",
            "m20260608_000001_conversation_title_locked",
            "m20260610_000001_conversation_pinned_at",
            "m20260611_000001_folder_is_chat",
            "m20260612_000001_conversation_folder_kind",
            "m20260621_000001_automation",
            "m20260630_000001_conversation_parent_id_index",
            "m20260703_000001_chat_channel_thread_binding",
            "m20260717_000001_folder_alias",
            "m20260726_000001_custom_agent",
            "m20260727_000001_custom_agent_skills",
            "m20260728_000001_custom_agent_skills_dir",
            "m20260728_000002_custom_agent_source",
            "m20260801_000001_work_task",
            "m20260801_000002_work_task_p2",
            "m20260801_000003_work_task_template",
            "m20260803_000001_folder_link",
            "m20260803_000001_token_usage",
            "m20260807_000001_work_task_scheduled_at",
            "m20260808_000001_custom_agent_supports_mcp",
            "m20260817_000001_work_task_conversation_title",
            "m20260818_000001_work_task_source",
            "m20260819_000001_work_task_completion_kind",
            "m20260825_000001_remote_workspace_connection_headers",
            "m20260829_000001_folder_group",
            "m20260830_000001_canvas_node",
            "m20260831_000001_canvas_node_group_grid",
            "m20260907_000001_canvas_node_path",
            "m20260929_000001_canvas_board",
            "m20260930_000001_agent_setting_drop_adapter_channel",
            "m20261006_000001_conversation_tag",
            "m20261015_000001_kiro_builtin_agent",
            "m20261015_000001_work_task_deferred_at",
            "m20261016_000001_assistant",
            "m20261016_000002_conversation_assistant",
            "m20261017_000002_conversation_source",
            "m20261020_000001_folder_command_run_local",
            "m20261022_000001_tool_approval",
            "m20261022_000001_work_task_delivery",
            "m20261106_000001_work_task_source_key",
            "m20261112_000001_work_task_writeback_drafts",
            "m20261116_000001_srn_web",
            "m20261123_000001_conversation_selector_state",
            "m20261125_000001_personal_agent",
            "m20261125_000002_personal_agent_item_closure",
            "m20261125_000003_personal_agent_indexes",
            "m20261128_000001_personal_agent_watch_error_kind",
            "m20261130_000001_model_provider_protocols",
            "m20261201_000001_personal_agent_handoff",
            "m20261206_000001_personal_agent_turn_step",
            "m20261207_000001_extensions",
            "m20261208_000001_extension_timeline",
            "m20261209_000001_work_task_extension_source",
            "m20261216_000001_relay",
            "m20261217_000001_direct_device",
            "m20261218_000001_conversation_read_state",
            "m20261220_000001_device_group",
            "m20261221_000001_native_push",
            "m20261222_000001_agent_instances",
            "m20261222_000002_native_cutover",
            "m20261225_000001_conversation_cut_off",
            "m20261226_000001_sources",
            "m20261227_000001_conversation_background_work",
            "m20261229_000001_agent_switch",
            "m20261229_000002_turn_failed",
            "m20261229_000003_sent_prompt",
            "m20261230_000001_conversation_search",
            "m20261230_000002_left_route",
            "m20261230_000003_custom_agent_client_capabilities",
            "m20261231_000001_next_keep_all",
            "m20261231_000002_agent_collab",
            "m20270102_000001_agent_collab_ids",
            "m20270102_000002_collab_message_crossed",
        ];
        assert_eq!(names, released);
    }
}
