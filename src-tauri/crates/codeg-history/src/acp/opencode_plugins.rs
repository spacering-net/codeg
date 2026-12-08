//! Where an OpenCode launched with a given environment resolves its XDG
//! config and cache homes — shared by `codeg_lib`'s `acp::opencode_plugins`
//! (which re-exports these at their old path) and the OpenCode history
//! parser.

use std::path::PathBuf;

use crate::parsers::AgentEnv;

/// `$XDG_CONFIG_HOME` as an OpenCode launched with `env` resolves it, else
/// `~/.config` — on macOS too, never `~/Library/Application Support`.
pub fn xdg_config_home_for_env(env: &AgentEnv) -> Option<PathBuf> {
    // An empty XDG_CONFIG_HOME must fall back to ~/.config, not resolve to a
    // relative "opencode/..." path (matches the XDG_DATA_HOME handling).
    env.var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".config")))
}

/// `$XDG_CACHE_HOME` as an OpenCode launched with `env` resolves it, else
/// `~/.cache`.
pub fn xdg_cache_home_for_env(env: &AgentEnv) -> Option<PathBuf> {
    env.var_os("XDG_CACHE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".cache")))
}
