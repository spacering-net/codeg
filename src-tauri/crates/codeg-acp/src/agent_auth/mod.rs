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
//! the `EventEmitter` (Tauri event and web broadcast); [`SignInService::flow`]
//! says how it stands to a client that missed some. Starting an instance
//! that has a flow running returns that flow, unless the user asks for
//! another method ("Use a terminal instead", "Use a code instead"): the
//! running one ends and the new one takes its place. There is never a second
//! login at once.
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
//!   refused. `begin` is told `remote` too when the user asked for a code.
//! - **Terminal**, when nothing is registered, the login says `Unsupported`,
//!   or the user asked for `Terminal`: the catalog's login program and
//!   arguments (`remote_args` for a remote client: Pi `--no-browser`), plus
//!   only the instance arguments the login needs (the catalog's allowed `-c`
//!   overrides; nothing for Pi), under the launch's env, in Codeg's terminal
//!   `agent-sign-in-<instance>` (`:` for its `@`) ([`terminal`]). The page and
//!   the code it shows go into the flow (`output.rs`). It succeeded when the
//!   command, one that only signs in, exits with 0 and nothing says that the
//!   agent is signed out; or, also while it runs on, when a login is there
//!   ([`LoginCheck`]) that wasn't before. A session that refreshes its token
//!   writes to the same files, so the same account says nothing: where Codeg
//!   can't tell, the user does ([`SignInService::confirm`]). Never for Codex:
//!   `codex login` signs the account out before it starts. Asked for its
//!   terminal, it gives the code.
//!
//! A page that goes away ends nothing: the sign-in goes on here until it is
//! done, cancelled ([`SignInService::cancel`]) or has taken a quarter of an
//! hour. Whoever comes back asks for the flow, and names it by its id in what
//! it does to it.
//!
//! # Serialization
//!
//! Credential changes are serialized per `credential_binding`: a sign-in on
//! a credential another flow is signing in (two sources in one folder)
//! **waits** in `Starting` until that one ended, then runs. A kind marked
//! [`SignInService::exclusive`] runs one sign-in with this computer's browser
//! at a time across all its accounts: Codex, whose browser login listens on
//! the fixed port 1455 (§16.3), is marked by [`SignInService::new`]. Another
//! one **ends** the one before, which nobody may be watching any more; those
//! with a code need no port and run side by side. Cancelling a waiting flow
//! ends it without a login.
//!
//! # Hooks ([`hooks`])
//!
//! - A sign-in that succeeded settles its source before `Succeeded` goes out
//!   ([`SignedIn`]: a login being added is listed only from then on).
//! - A login being added whose sign-in was cancelled or not finished in time
//!   goes ([`SignedIn::given_up`]); one that failed stays as long to be tried
//!   again.
//! - After every flow ends, readiness re-probes the instance
//!   ([`ReadinessRefresh`], installed by B7; nothing without it).
//! - After a sign-in succeeds, every live process on that
//!   `credential_binding` restarts when idle ([`CredentialsChanged`],
//!   installed by the connection manager; nothing until then).
//! - The instance's executable comes from [`ExecutableLocator`] (readiness /
//!   the runtime store); without one, the sign-in fails as `NotInstalled`.
//!
//! # Signing out
//!
//! [`SignInService::sign_out`] runs the kind's own command under the
//! account's launch and removes the login files it leaves (`sign_out.rs`),
//! never while a sign-in on that credential runs.
//!
//! Codes, account names and emails are never logged; flow logs carry the
//! instance and the phase only.

pub mod hooks;
pub mod origin;
mod output;
pub mod service;
pub(crate) mod sign_out;
pub mod terminal;

#[cfg(test)]
mod tests;

pub use hooks::{
    install_credentials_changed, install_executable_locator, install_readiness_refresh,
    CredentialsChanged, ExecutableLocator, LoginCheck, ReadinessRefresh, SignedIn,
};
pub use origin::ClientOrigin;
pub use service::{
    FlowListener, LaunchResolver, SignInError, SignInParts, SignInService, SIGN_IN_FLOW_EVENT,
};
