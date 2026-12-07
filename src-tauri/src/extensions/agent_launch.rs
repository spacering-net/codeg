//! Preparing extension agents for launch (extensions plan §3.3; deltas D16,
//! D70): the root crate's `PreparedAgentLaunch`, injected into `codeg-acp`
//! through `ext_bridge` (`codeg-acp/acp/ext_agent.rs` calls it and spawns
//! the command inside the gate).
//!
//! Owner after wave 0: P3 (with `codeg-acp/acp/{ext_agent,agent_process,
//! binary_cache}.rs`). It lives in the root crate next to the other trait
//! implementations; it needs only the gate and the extensions layout.
//!
//! - `npx`: the exact version installed (no install scripts, D16) into
//!   `agents/<ext_id>/<agent_id>/<key>/` (key from `layout::npx_prefix_key`),
//!   staged then renamed; on reuse `package.json`'s name and version are
//!   checked; runs the package's `bin` entry — a JavaScript entry through the
//!   absolute node path with the shebang's options (only `env node`,
//!   `env -S VAR=… node`, `<path>/node`; quotes, `\`, `$`, `#` refused).
//! - `uvx`: the exact version in its own directory, no warm-up run.
//! - `binary`: downloaded, checked against the declared sha256 (also on a
//!   cache hit), unpacked under `agents/<ext_id>/<agent_id>/<sha256>/` with a
//!   record of the archive and tree hashes, under a per-key lock (D70).
//! - `bundled`: the artifact inside the revision.
//!
//! npm and uv processes started while preparing are committed through the
//! gate against the entry's activation (`InFlightKind::AgentProcess`).

use std::sync::Arc;

use async_trait::async_trait;
use codeg_extension::agents::{
    AgentLaunchCommand, AgentLaunchError, ExtensionAgentEntry, PreparedAgentLaunch,
};
use codeg_extension::gate::RevocationGate;
use codeg_extension::layout::ExtensionsLayout;
use codeg_extension::ExtError;
use tokio_util::sync::CancellationToken;

/// The extension agent launcher. One per host.
pub struct AgentLauncher {
    // Skeleton (P3): read once the launcher is implemented.
    #[allow(dead_code)]
    gate: Arc<RevocationGate>,
    #[allow(dead_code)]
    layout: ExtensionsLayout,
}

impl AgentLauncher {
    /// A launcher preparing under `layout`'s `agents/` directory.
    pub fn new(gate: Arc<RevocationGate>, layout: ExtensionsLayout) -> Arc<Self> {
        Arc::new(Self { gate, layout })
    }
}

#[async_trait]
impl PreparedAgentLaunch for AgentLauncher {
    async fn prepare(
        &self,
        entry: &ExtensionAgentEntry,
        cancel: CancellationToken,
    ) -> Result<AgentLaunchCommand, AgentLaunchError> {
        // NOT_IMPLEMENTED(P3)
        let _ = (entry, cancel);
        Err(AgentLaunchError::Ext(ExtError::not_implemented("P3")))
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "P3: pending"]
    async fn agent_launch_bundled_runs_the_package_artifact() {
        // A bundled distribution for the current platform: program is the
        // absolute path inside the revision; another platform only:
        // UnsupportedPlatform.
    }

    #[tokio::test]
    #[ignore = "P3: pending"]
    async fn agent_launch_npx_prefix_is_keyed_and_reverified() {
        // A local fake registry: first prepare installs into the keyed prefix
        // without running install scripts; a tampered package.json version
        // makes the next prepare reinstall.
    }

    #[test]
    #[ignore = "P3: pending"]
    fn agent_launch_shebang_rules() {
        // `#!/usr/bin/env node --max-old-space-size=4096` → node args;
        // `#!/usr/bin/env -S NODE_OPTIONS=x node` → env; quotes, `$`, `#`, a
        // non-node interpreter → UnsupportedEntry.
    }

    #[tokio::test]
    #[ignore = "P3: pending"]
    async fn agent_launch_binary_checks_sha256_also_on_cache_hit() {
        // A cached directory whose record does not match the declared sha256
        // is prepared again; a download with the wrong digest: Integrity.
    }

    #[tokio::test]
    #[ignore = "P3: pending"]
    async fn agent_launch_revocation_or_cancel_ends_preparation() {
        // Revoke the entry's activation while npm runs: Revoked and the npm
        // process ended; cancelling: Cancelled.
    }
}
