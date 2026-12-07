//! Where the ACP layer reaches the extension system (extensions plan §2,
//! §11.4.2).
//!
//! `codeg-acp` sits below the root crate that runs extensions, so it talks to
//! them only through the traits `codeg-extension` defines. The root crate
//! builds one [`ExtensionBridge`] with its implementations and [`install`]s it
//! at both startup points (desktop and `codeg-server`), before the first agent
//! can launch. Every seam in `codeg-acp` — launch, permissions, host tools,
//! extension agents, model tools, prompt admission — gets those
//! implementations from [`current`].
//!
//! Until something is installed (and in every process that never installs
//! anything: tests, the CLI), [`current`] answers the bridge of empty
//! implementations: hooks switched off, no tools, no agents, an MCP launch
//! issuer that issues nothing, an empty revocation gate. That is the behavior
//! of "extensions are not there", and every seam takes its original path for
//! it.
//!
//! # Rules for seams
//!
//! - Ask [`is_installed`] first. It is one atomic load and never waits; when
//!   it says no, take exactly the path the code took before extensions
//!   existed: build no input, take no extra lock, add no `.await`, and do not
//!   call [`current`].
//! - Only then ask `current().hooks.enabled()` (or a more specific cheap
//!   check such as `handles(event)`), synchronously, with the same rule when
//!   it says no.
//! - Once a bridge is installed, [`current`] is one atomic load too, takes no
//!   lock and never waits. It may then be called anywhere, under any lock, on
//!   the ACP dispatch loop, and inside a `RevocationGate::commit` effect (it
//!   does not touch the gate). Before an install it builds the empty bridge
//!   on first use (`OnceLock::get_or_init`), where concurrent first callers
//!   can wait for each other: that is why seams ask [`is_installed`] first.
//! - The bridge is fixed for the life of the process. What changes at run time
//!   (which extensions are active, the experimental switch) is answered by the
//!   implementations behind it, not by installing another bridge.
//!
//! # Tests
//!
//! [`install`] can succeed once per process. A test that needs real seams to
//! reach a programmable double installs it once in its own integration test
//! binary (`tests/*.rs` files each run as their own process) and serializes
//! its tests around it; unit tests call the `ext_*` modules' functions with
//! the doubles directly.

use std::sync::{Arc, OnceLock};

use codeg_extension::agents::{
    ExtensionAgentCatalog, NoopAgentCatalog, NoopAgentLaunch, PreparedAgentLaunch,
};
use codeg_extension::gate::RevocationGate;
use codeg_extension::hooks::{ExtensionHooks, NoopHooks};
use codeg_extension::mcp_launch::{McpLaunchIssuer, NoopMcpLaunchIssuer};
use codeg_extension::tools::{ExtensionToolProvider, NoopToolProvider};

/// The extension system as the ACP layer sees it: one implementation of each
/// contract, shared by every seam.
#[derive(Clone)]
pub struct ExtensionBridge {
    /// The hook chain (stream H). [`NoopHooks`] until installed.
    pub hooks: Arc<dyn ExtensionHooks>,
    /// Extension methods as model tools (stream P2).
    pub tools: Arc<dyn ExtensionToolProvider>,
    /// The agents active extensions contribute (root crate, over I0's
    /// records).
    pub agents: Arc<dyn ExtensionAgentCatalog>,
    /// Turns an extension agent's declaration into the command to spawn
    /// (stream P3).
    pub agent_launch: Arc<dyn PreparedAgentLaunch>,
    /// Issues the launch descriptions of extension MCP servers (stream P1).
    /// [`NoopMcpLaunchIssuer`] until installed: nothing can be issued.
    pub mcp_launch: Arc<dyn McpLaunchIssuer>,
    /// The host's one revocation gate: every seam that uses a hook result,
    /// queues a tool call or spawns an extension agent commits through it.
    pub gate: Arc<RevocationGate>,
    /// Explicit permission policies kept above `codeg-acp` (an IM channel's).
    /// `None`: no such policy exists in this process.
    pub explicit_policy: Option<Arc<dyn ExplicitPermissionPolicy>>,
}

/// Whether a connection's permission requests are answered by an explicit
/// policy that lives above `codeg-acp` (plan §7.4, priority 2; plan deltas
/// D11). Under one, extension `permission.request` hooks do not run and
/// extension answers are refused: the policy's owner answers, as it always
/// has.
///
/// Today that is an IM channel: a session an IM channel started answers its
/// permission requests by that channel's `auto_approve`, `/approve` and
/// `/deny`. The root crate keeps the channel bindings in memory and
/// implements this. A `codeg-cli` run (`SessionState::cli_run`, its `Wait`
/// policy included) and a one-shot session (its owner label) are recognized
/// inside `codeg-acp` and need no probe.
pub trait ExplicitPermissionPolicy: Send + Sync {
    /// Whether `connection_id` is under such a policy right now.
    ///
    /// Synchronous and cheap, never blocking: the permission seam asks it on
    /// the ACP dispatch loop and in the critical section that claims a
    /// request's responder. It must take no lock a connection or the manager
    /// could hold.
    fn governs(&self, connection_id: &str) -> bool;
}

impl ExtensionBridge {
    /// The bridge of empty implementations: what [`current`] answers until
    /// one is installed.
    pub fn noop() -> Self {
        Self {
            hooks: Arc::new(NoopHooks),
            tools: Arc::new(NoopToolProvider),
            agents: Arc::new(NoopAgentCatalog),
            agent_launch: Arc::new(NoopAgentLaunch),
            mcp_launch: Arc::new(NoopMcpLaunchIssuer),
            gate: Arc::new(RevocationGate::new()),
            explicit_policy: None,
        }
    }

    /// Whether `connection_id` is under an explicit permission policy kept
    /// above `codeg-acp` ([`ExplicitPermissionPolicy`]); `false` when none is
    /// installed.
    pub fn explicit_policy_governs(&self, connection_id: &str) -> bool {
        self.explicit_policy
            .as_ref()
            .is_some_and(|policy| policy.governs(connection_id))
    }
}

impl std::fmt::Debug for ExtensionBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionBridge")
            .field("hooks_enabled", &self.hooks.enabled())
            .field("gate", &self.gate)
            .field("explicit_policy", &self.explicit_policy.is_some())
            .finish_non_exhaustive()
    }
}

static INSTALLED: OnceLock<ExtensionBridge> = OnceLock::new();
static NOOP: OnceLock<ExtensionBridge> = OnceLock::new();

/// Installs the process's bridge. Called by the root crate at both startup
/// points, before any agent launches. The first call wins: a later one is
/// refused and hands its bridge back (`Err`), leaving the installed one in
/// place.
///
/// A seam that ran before the install saw the empty bridge; nothing it did
/// needs undoing, because the empty bridge changes nothing.
pub fn install(bridge: ExtensionBridge) -> Result<(), ExtensionBridge> {
    INSTALLED.set(bridge)?;
    // From now on `ext~` agent ids resolve through the agent catalog
    // (plan deltas D2).
    crate::acp::registry::set_extension_agent_meta_resolver(
        crate::acp::ext_agent::extension_agent_meta,
    );
    Ok(())
}

/// Whether a bridge has been installed in this process: the first thing
/// every seam asks (see the module documentation).
///
/// One atomic load (`OnceLock::get`): never blocks, never waits for a
/// concurrent [`install`] or for [`current`]'s first use, takes no lock. It
/// may be called anywhere, under any lock, on the ACP dispatch loop.
pub fn is_installed() -> bool {
    INSTALLED.get().is_some()
}

/// The process's bridge, or the empty one while none is installed.
///
/// Lock-free and non-blocking once [`is_installed`] is `true`. Before that it
/// builds the empty bridge on first use, which concurrent first callers may
/// wait on: seams ask [`is_installed`] first and skip this call when it is
/// `false` (module documentation). The reference is `'static`: clone an
/// `Arc` field out of it to move one implementation into a task.
pub fn current() -> &'static ExtensionBridge {
    match INSTALLED.get() {
        Some(bridge) => bridge,
        None => NOOP.get_or_init(ExtensionBridge::noop),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_extension::capability::HookEvent;

    #[test]
    fn ext_bridge_noop_changes_nothing() {
        let bridge = ExtensionBridge::noop();
        assert!(!bridge.hooks.enabled());
        for event in HookEvent::ALL.iter().copied() {
            assert!(!bridge.hooks.handles(event));
        }
        assert!(bridge.agents.snapshot().is_empty());
        assert!(!bridge.explicit_policy_governs("any-connection"));
    }

    #[test]
    fn ext_bridge_explicit_policy_is_asked_per_connection() {
        struct OnlyIm;
        impl ExplicitPermissionPolicy for OnlyIm {
            fn governs(&self, connection_id: &str) -> bool {
                connection_id == "im-conn"
            }
        }
        let bridge = ExtensionBridge {
            explicit_policy: Some(Arc::new(OnlyIm)),
            ..ExtensionBridge::noop()
        };
        assert!(bridge.explicit_policy_governs("im-conn"));
        assert!(!bridge.explicit_policy_governs("ui-conn"));
    }

    #[test]
    fn ext_bridge_current_without_install_is_the_noop_bridge() {
        // This unit test binary never installs a bridge (see the module docs),
        // so `current` must answer the empty one, the same one every time.
        assert!(!is_installed());
        let first = current();
        let second = current();
        assert!(std::ptr::eq(first, second));
        assert!(!first.hooks.enabled());
    }
}
