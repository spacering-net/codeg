//! Tests of the `commands::acp` areas, one file per area (and the former
//! inline test modules); helpers shared by several files live here.

use super::*;

mod config_paths;
mod config_paths_cline;
mod config_paths_codex;
mod config_paths_grok;
mod config_paths_hermes;
mod config_paths_kimi;
mod config_paths_pi;
mod connect;
mod connect_selection_tests;
mod connection_report;
mod diagnostics_tests;
mod env;
mod install;
mod install_detect;
mod install_native;
mod install_npm;
mod native_config_home_tests;
mod opencode_skills_tests;
mod settings;
mod settings_auth;
mod skills;
mod unreadable_files;
mod zcode_skills_tests;

/// Set a field: `Some(Some(v))`. Clear it: `Some(None)`. Leave it exactly as
/// the base has it: `None` (the struct default).
fn set<T>(value: T) -> Option<Option<T>> {
    Some(Some(value))
}

fn unique_test_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("codeg-acp-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create test directory");
    dir
}

fn cline_launch_env(config: serde_json::Value) -> BTreeMap<String, String> {
    build_runtime_env_from_setting(AgentType::Cline, None, Some(&config.to_string()))
}
