//! The integration tests that can share one test binary: each file here was a
//! test target of its own, and every one of them linked all of `codeg_lib` —
//! a separate link (and, on Windows, a separate copy of the debug info) per
//! file. Together they are one link. Test names gain the module as a prefix
//! (`backup_api::…`).
//!
//! What stays a target of its own in `tests/` needs a process to itself:
//! process-wide environment (`api_integration`), global browser-bridge
//! configuration (`browser_bridge*`), a global tracing subscriber
//! (`log_file_budget`), a replaced `PATH` (`office_watch_quit`), the built
//! `codeg-server` (`credential_helper_subprocess`); `desktop_bundle_bins`,
//! `macos_icon_geometry` and `delegation_columns` stay as they were. Only add
//! a module here if it touches no process-wide state.

mod backup_api;
#[cfg(feature = "tauri-runtime")]
mod browser_egress;
mod cli_run_api;
#[cfg(unix)]
mod delegation_e2e_uds;
#[cfg(windows)]
mod delegation_e2e_windows;
mod office_watch_proxy;
mod sanity;
mod ws_attach;
