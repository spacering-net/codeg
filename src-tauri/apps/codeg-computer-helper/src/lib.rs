//! `codeg-computer-helper`: the executor behind codeg's `computer_*` tools,
//! and the parts of computer use that codeg shares with it.
//!
//! The modules at the top are linked into codeg too (it re-exports them at
//! `codeg_lib::computer::*`): which application a process is, process start
//! times, the pinned cua-driver release, and on macOS the code-signature,
//! launch-requirement, `posix_spawn` and TCC preflight wrappers. The executor
//! itself (`helper`) is behind the `exec` feature, on by default and off in
//! codeg, so that nothing linked into codeg touches Accessibility, event
//! posting or screen capture. See `codeg_lib::computer` for the design.

pub mod appident;
pub mod driver;
pub mod procinfo;

#[cfg(target_os = "macos")]
pub mod codesign;
#[cfg(target_os = "macos")]
pub mod launch_req;
#[cfg(target_os = "macos")]
pub mod spawn;
#[cfg(target_os = "macos")]
pub mod tcc;

#[cfg(feature = "exec")]
pub mod helper;
