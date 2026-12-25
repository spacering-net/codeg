//! Sign-in backend (DESIGN §8A "Sign in without leaving the page", §5,
//! §16.2–§16.5; task B8): the one service behind `startAgentSignIn` /
//! `submitAgentSignInCode` / `cancelAgentSignIn` and the
//! `agent-sign-in-flow` event (`commands::agent_auth`).
//!
//! # Flows
//!
//! [`SignInService`] keeps one flow per instance, `Starting → Waiting →
//! Verifying → Succeeded | Failed | Cancelled` (the contract's
//! `SignInFlow`), and publishes every change as `agent-sign-in-flow` through
//! the `EventEmitter` (Tauri event and web broadcast). Starting an instance
//! that has a flow running returns that flow; there is never a second login.
//!
//! Each start resolves the instance with B2's
//! `commands::acp::resolve_launch_for_instance` (its executable and only its
//! own arguments) and decides `remote` from the request's [`ClientOrigin`].
//! Then:
//!
//! - **In-app**, when the kind registered an `AccountLogin`
//!   ([`SignInService::register`]; D3 Codex, D9 Claude, D5 Pi):
//!   `begin(&launch, remote)` gives the interaction to show and the attempt;
//!   a pasted code goes to `LoginAttempt::submit_code`, the end comes from
//!   `LoginAttempt::wait`. A driver offering `Browser` to a remote client is
//!   refused.
//! - **Terminal**, when nothing is registered, the login says `Unsupported`,
//!   or the user asked for `Terminal`: the catalog's login program and
//!   arguments (`remote_args` for a remote client: Pi `--no-browser`, Codex
//!   `--device-auth`), plus only the instance arguments the login needs (the
//!   catalog's allowed `-c` overrides: a Codex shadow home's credential
//!   store; nothing for Pi), under the launch's env, in Codeg's terminal
//!   `agent-sign-in-<instance>` ([`terminal`]). When it exits, readiness
//!   re-probes; exit 0 and not signed out is `Succeeded`, anything else
//!   `Failed` with the exit code.
//!
//! # Serialization
//!
//! Credential changes are serialized per `credential_binding`: a sign-in on
//! a credential another flow is signing in (two presets on one directory)
//! **waits** in `Starting` until that one ended, then runs. A kind marked
//! [`SignInService::exclusive`] runs one sign-in at a time across all its
//! accounts: Codex, whose browser login listens on the fixed port 1455
//! (§16.3), is marked by [`SignInService::new`]. Cancelling a waiting flow
//! ends it without a login.
//!
//! # Hooks ([`hooks`])
//!
//! - After every flow ends, readiness re-probes the instance
//!   ([`ReadinessRefresh`], installed by B7; nothing without it).
//! - After a sign-in succeeds, every live process on that
//!   `credential_binding` restarts when idle ([`CredentialsChanged`],
//!   installed by the connection manager; nothing until then).
//! - The instance's executable comes from [`ExecutableLocator`] (readiness /
//!   the runtime store); without one, the catalog's command name on PATH.
//!
//! Codes, account names and emails are never logged; flow logs carry the
//! instance and the phase only.

pub mod hooks;
pub mod origin;
pub mod service;
pub mod terminal;

#[cfg(test)]
mod tests;

pub use hooks::{
    install_credentials_changed, install_executable_locator, install_readiness_refresh,
    CredentialsChanged, ExecutableLocator, ReadinessRefresh,
};
pub use origin::ClientOrigin;
pub use service::{
    FlowListener, LaunchResolver, SignInError, SignInParts, SignInService, SIGN_IN_FLOW_EVENT,
};
