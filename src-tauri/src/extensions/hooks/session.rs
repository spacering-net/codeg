//! `session.open.before` (extensions plan §7.2; deltas D7, D72): the merge
//! rule and field whitelist.
//!
//! Owner after wave 0: H.
//!
//! - `env`: merged in chain order, later wins (`codeg_extension::hooks::merge_env`);
//!   keys starting with `CODEG_` are Codeg's and are dropped, logged and
//!   traced (deltas D72). Not applied to a fork (the seam's concern).
//! - `mcp`: each directive may only enable, disable or parameterize (env
//!   only) **the extension's own** declared MCP servers; anything else is
//!   dropped. The result's `mcp` lists every server to inject: the declared
//!   ones of active extensions as directed (servers are injected by default
//!   unless a directive disables them; a server declared with `agents` not
//!   matching the launch's agent is not injected).
//! - `instructions`: each at most 8 KB, all extensions together at most
//!   32 KB; over-long entries are dropped and traced.
//! - `deny`: stops the chain.

use codeg_extension::hooks::{
    HookAction, SessionOpenHookResult, SessionOpenInput, SessionOpenOutput,
};
use codeg_extension::runtime::ActivationSet;

use super::chain::Participant;
use super::HookChain;

/// Runs `session.open.before` over the current participants and merges the
/// result (what `HookChain::session_open_before` returns), including the MCP
/// servers of active extensions that declare some but do not handle the
/// hook.
pub async fn run(chain: &HookChain, input: SessionOpenInput) -> SessionOpenHookResult {
    // NOT_IMPLEMENTED(H)
    let _ = (chain, input);
    SessionOpenHookResult::default()
}

/// Folds one participant's answer into `result`: env (dropping `CODEG_*`),
/// its own MCP directives, instructions within the limits, deny. Returns the
/// trace actions it produced (changed launch, dropped fields, denied).
pub fn merge_step(
    result: &mut SessionOpenHookResult,
    participant: &Participant,
    output: SessionOpenOutput,
) -> Vec<HookAction> {
    // NOT_IMPLEMENTED(H)
    let _ = (result, participant, output);
    Vec::new()
}

/// The declared MCP servers of every active extension that apply to this
/// launch before any directive (agent filter applied), in chain order.
pub fn declared_servers(set: &ActivationSet, input: &SessionOpenInput) -> SessionOpenHookResult {
    // NOT_IMPLEMENTED(H)
    let _ = (set, input);
    SessionOpenHookResult::default()
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "H: pending"]
    fn hooks_session_env_later_wins_and_codeg_keys_are_dropped() {
        // acme.a sets FOO=1 and CODEG_ACP_HOST_TOOLS=x, acme.b sets FOO=2:
        // env {FOO: 2}; trace has Dropped ["env.CODEG_ACP_HOST_TOOLS"] for
        // acme.a (deltas D72).
    }

    #[test]
    #[ignore = "H: pending"]
    fn hooks_session_mcp_directives_only_touch_own_servers() {
        // acme.a directs server "linear" of acme.b: dropped; its own
        // "sentry": enabled with env override in the result's mcp.
    }

    #[test]
    #[ignore = "H: pending"]
    fn hooks_session_declared_servers_injected_unless_disabled() {
        // An extension declaring two MCP servers and no hook: both injected;
        // a directive disabling one leaves the other; agents filter honored.
    }

    #[test]
    #[ignore = "H: pending"]
    fn hooks_session_instruction_limits() {
        // A 9 KB instruction is dropped; instructions totalling over 32 KB
        // across extensions: the overflowing ones dropped in chain order.
    }

    #[tokio::test]
    #[ignore = "H: pending"]
    async fn hooks_session_deny_stops_and_wins() {
        // A deny from acme.a: result.deny set, no env or mcp applied.
    }

    #[tokio::test]
    #[ignore = "H: pending"]
    async fn hooks_session_deps_include_mcp_owners() {
        // An extension that only contributes an MCP server (no hook): its
        // activation is in deps.
    }
}
