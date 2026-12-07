//! The contribution snapshot and its delta stream (extensions plan §8.1), and
//! the host → process requests the interface makes (panel actions, commands;
//! plan §8.2, §8.3).
//!
//! Owner after wave 0: U2.
//!
//! # What it keeps
//!
//! - Per active instance: the manifest's declarative contributions (with
//!   `media` turned into data URLs), and the **current** panel specs and
//!   states, status bar items and navigation badges.
//! - One `generation` for the life of the process (a fresh uuid), and one
//!   `seq` counter in it. The snapshot and every delta (`panel-post`,
//!   `status-bar`, `nav-badge`, activation changes) are numbered from it;
//!   the snapshot is taken atomically with its `seq`.
//! - A buffer of recent deltas, for [`ContributionStore::deltas`]
//!   (`extensions_contribution_deltas`).
//!
//! # Rules
//!
//! - **Commit under the gate**: a `ui/panelPost`, `ui/statusBar` or
//!   `ui/navBadge` from a process is validated first (outside any lock), then
//!   applied, numbered and buffered inside one
//!   `RevocationGate::commit(&[activation], InFlightKind::Contribution, …)`;
//!   a revoked activation's late post is dropped there, before it gets a
//!   `seq`. The event to the clients is emitted after the commit.
//! - Activation changes (published, revoked, replaced) come from the
//!   `ActivationSource` subscription ([`ContributionStore::spawn_background`])
//!   and are themselves numbered deltas, so the frontend's activation table
//!   moves in order with the panel deltas.
//! - Never await while holding the store's lock; emitting is synchronous.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codeg_extension::cli_wire::CallOutcome;
use codeg_extension::contrib::{
    ContributionDelta, ContributionDeltas, ContributionSnapshot, NavBadgeUpdate, PanelPost,
    StatusBarItemUpdate,
};
use codeg_extension::gate::RevocationGate;
use codeg_extension::ids::{ActivationRef, InstanceId, PanelKey};
use codeg_extension::protocol::{InitializeResult, PanelContext};
use codeg_extension::runtime::{ActivationSource, ActiveExtension, ExtensionLifecycle};
use codeg_extension::{ExtError, ExtResult};
use serde_json::Value;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::runtime::coordinator::RuntimeObserver;
use super::runtime::process::LogSink;
use crate::web::event_bridge::EventEmitter;

/// How many recent deltas the buffer keeps for
/// [`ContributionStore::deltas`]; older ones make the frontend refetch the
/// snapshot.
pub const DELTA_BUFFER_LEN: usize = 512;

/// How long a panel request (`panel/request`) or a command
/// (`command/invoke`) may take (plan §5 "超时").
pub const REQUEST_TIMEOUT: Duration = codeg_extension::protocol::PANEL_REQUEST_TIMEOUT;

/// What [`ContributionStore`] needs.
pub struct ContributionDeps {
    /// The host's revocation gate: commits are checked against it.
    pub gate: Arc<RevocationGate>,
    /// The current activations (what the snapshot shows).
    pub activations: Arc<dyn ActivationSource>,
    /// Where `extensions://changed` and `extensions://delta` go.
    pub emitter: EventEmitter,
    /// Where dropped or invalid posts are logged for the extension.
    pub logs: Arc<dyn LogSink>,
}

/// The current state of one instance's interface contributions.
#[derive(Debug, Default)]
struct InstanceContributions {
    // Skeleton (U2): the panels' specs and states, the status bar items and
    // badges, keyed by their manifest ids.
}

/// The store's mutable state, under one lock.
// Skeleton (U2): read once the store is implemented.
#[allow(dead_code)]
#[derive(Debug, Default)]
struct StoreState {
    /// The last `seq` given out.
    seq: u64,
    /// Recent deltas, oldest first.
    buffer: VecDeque<ContributionDelta>,
    /// Per active instance.
    instances: BTreeMap<InstanceId, InstanceContributions>,
}

/// The contributions of every active extension, as the clients see them.
/// One per host.
pub struct ContributionStore {
    // Skeleton (U2): read once the store is implemented.
    #[allow(dead_code)]
    deps: ContributionDeps,
    generation: String,
    #[allow(dead_code)]
    state: Mutex<StoreState>,
}

impl ContributionStore {
    /// An empty store with a fresh generation.
    pub fn new(deps: ContributionDeps) -> Arc<Self> {
        Arc::new(Self {
            deps,
            generation: uuid::Uuid::new_v4().to_string(),
            state: Mutex::new(StoreState::default()),
        })
    }

    /// This process's generation.
    pub fn generation(&self) -> &str {
        &self.generation
    }

    /// The snapshot (`extensions_contributions`): every active instance's
    /// contributions and current values, the activation table, `seq` and
    /// `etag`, all taken in one critical section. Synchronous; reads package
    /// media from the store's cache (filled when an activation appears).
    pub fn snapshot(&self) -> ContributionSnapshot {
        // NOT_IMPLEMENTED(U2)
        ContributionSnapshot {
            generation: self.generation.clone(),
            seq: 0,
            etag: String::new(),
            activations: Vec::new(),
            extensions: Vec::new(),
        }
    }

    /// The buffered deltas after `after` (`extensions_contribution_deltas`).
    /// `complete: false` when `generation` is not this process's, or the
    /// buffer no longer reaches back to `after + 1`.
    pub fn deltas(&self, generation: &str, after: u64) -> ContributionDeltas {
        // NOT_IMPLEMENTED(U2)
        let _ = after;
        let _ = generation;
        ContributionDeltas {
            generation: self.generation.clone(),
            deltas: Vec::new(),
            complete: false,
        }
    }

    /// Commits a `ui/panelPost` from `activation` (called by the gateway's
    /// notification path, M3): validates the panel (declared, declarative),
    /// the spec size and the patch's paths, then applies it under the gate
    /// and emits the numbered delta. A revoked activation's post is dropped.
    ///
    /// Errors (logged by the caller, never answered): `invalid_params` for a
    /// bad post, `unavailable` when revoked.
    pub fn commit_panel_post(&self, activation: &ActivationRef, post: PanelPost) -> ExtResult<()> {
        // NOT_IMPLEMENTED(U2)
        let _ = (activation, post);
        Err(ExtError::not_implemented("U2"))
    }

    /// Commits a `ui/statusBar` from `activation`: the item must be declared;
    /// text and tooltip are cut to their limits. As
    /// [`ContributionStore::commit_panel_post`] otherwise.
    pub fn commit_status_bar(
        &self,
        activation: &ActivationRef,
        update: StatusBarItemUpdate,
    ) -> ExtResult<()> {
        // NOT_IMPLEMENTED(U2)
        let _ = (activation, update);
        Err(ExtError::not_implemented("U2"))
    }

    /// Commits a `ui/navBadge` from `activation`: only for the panel that
    /// declares `nav: {badge: true}`. As
    /// [`ContributionStore::commit_panel_post`] otherwise.
    pub fn commit_nav_badge(
        &self,
        activation: &ActivationRef,
        update: NavBadgeUpdate,
    ) -> ExtResult<()> {
        // NOT_IMPLEMENTED(U2)
        let _ = (activation, update);
        Err(ExtError::not_implemented("U2"))
    }

    /// The active extension contributing `key`'s panel, when the panel is
    /// declared by the current activation.
    pub fn panel_owner(&self, key: &PanelKey) -> Option<Arc<ActiveExtension>> {
        // NOT_IMPLEMENTED(U2)
        let _ = key;
        None
    }

    /// A declarative panel's action (`extensions_panel_request`): finds the
    /// panel's activation, `ensure_running`s it, sends `panel/request`
    /// ([`REQUEST_TIMEOUT`]) and returns what the extension answered as a
    /// [`CallOutcome`].
    ///
    /// Errors (nothing was sent): `not_found` for an unknown or inactive
    /// panel; the extension's own failure is an `Ok(CallOutcome::Error)`.
    pub async fn panel_request(
        &self,
        lifecycle: &dyn ExtensionLifecycle,
        key: &PanelKey,
        name: String,
        input: Option<Value>,
        context: Option<PanelContext>,
    ) -> ExtResult<CallOutcome> {
        // NOT_IMPLEMENTED(U2)
        let _ = (lifecycle, key, name, input, context);
        Err(ExtError::not_implemented("U2"))
    }

    /// Runs one of `instance`'s commands (`extensions_command_invoke`: the
    /// command palette, a keybinding, a status bar click): the command must
    /// be declared by the current activation; `ensure_running`, then
    /// `command/invoke` ([`REQUEST_TIMEOUT`]).
    ///
    /// Errors as [`ContributionStore::panel_request`].
    pub async fn command_invoke(
        &self,
        lifecycle: &dyn ExtensionLifecycle,
        instance: &InstanceId,
        command: String,
        args: Option<Value>,
    ) -> ExtResult<CallOutcome> {
        // NOT_IMPLEMENTED(U2)
        let _ = (lifecycle, instance, command, args);
        Err(ExtError::not_implemented("U2"))
    }

    /// Starts the task that follows the activation source: each new,
    /// replaced or withdrawn activation becomes a numbered activation delta
    /// (and loads or drops that instance's contributions, media included).
    /// Ends when `shutdown` is cancelled.
    pub fn spawn_background(self: &Arc<Self>, shutdown: CancellationToken) -> Vec<JoinHandle<()>> {
        // NOT_IMPLEMENTED(U2)
        let _ = shutdown;
        Vec::new()
    }
}

impl RuntimeObserver for ContributionStore {
    fn attached(&self, active: &ActiveExtension, result: &InitializeResult) {
        // NOT_IMPLEMENTED(U2)
        let _ = (active, result);
    }

    fn detached(&self, activation: &ActivationRef) {
        // NOT_IMPLEMENTED(U2)
        let _ = activation;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "U2: pending"]
    fn contributions_snapshot_is_empty_with_nothing_active() {
        // A store over an empty FakeActivationSource: snapshot has this
        // generation, seq 0, no activations, no extensions.
    }

    #[tokio::test]
    #[ignore = "U2: pending"]
    async fn contributions_snapshot_lists_active_extensions_in_chain_order() {
        // Two active instances (acme.b, then acme.a and dev:acme.a): the
        // snapshot lists acme.a, dev:acme.a, acme.b, each with its activation
        // and revision; the activation table has the same three rows.
    }

    #[tokio::test]
    #[ignore = "U2: pending"]
    async fn contributions_media_becomes_data_urls() {
        // A manifest whose icon and panel icon are package PNGs: media maps
        // both paths to `data:image/png;base64,…`; a Lucide icon name is not in
        // media.
    }

    #[tokio::test]
    #[ignore = "U2: pending"]
    async fn contributions_snapshot_and_seq_are_atomic() {
        // A post committed concurrently with snapshot(): either the snapshot
        // includes it and its seq >= the delta's, or the delta's seq is
        // greater than the snapshot's.
    }

    #[tokio::test]
    #[ignore = "U2: pending"]
    async fn contributions_panel_post_commits_spec_and_state_with_next_seq() {
        // commit_panel_post with a spec then a state patch: two deltas with
        // consecutive seqs; the snapshot's panel has the new spec and the
        // patched state; each delta was emitted on extensions://delta.
    }

    #[tokio::test]
    #[ignore = "U2: pending"]
    async fn contributions_revoked_activation_post_is_dropped_before_seq() {
        // Revoke the activation in the gate, then commit a post from it:
        // unavailable, no delta, seq unchanged, nothing emitted.
    }

    #[tokio::test]
    #[ignore = "U2: pending"]
    async fn contributions_panel_post_rejects_proto_paths_and_oversized_specs() {
        // A patch through `/__proto__/x`, a value with a `__proto__` key, and
        // a spec over 256 KB: each invalid_params, nothing committed.
    }

    #[tokio::test]
    #[ignore = "U2: pending"]
    async fn contributions_panel_post_to_undeclared_or_frame_panel_is_rejected() {
        // A post naming a panel the manifest does not declare, or an iframe
        // panel: invalid_params.
    }

    #[tokio::test]
    #[ignore = "U2: pending"]
    async fn contributions_status_bar_requires_declared_item_and_cuts_text() {
        // An undeclared item id: invalid_params; a 100-char text is cut to 64
        // and a 600-char tooltip to 512.
    }

    #[tokio::test]
    #[ignore = "U2: pending"]
    async fn contributions_nav_badge_only_for_nav_badge_panel() {
        // navBadge for a panel without nav.badge: invalid_params; for the nav
        // panel with badge: committed, count 0 hides it.
    }

    #[tokio::test]
    #[ignore = "U2: pending"]
    async fn contributions_activation_changes_are_numbered_deltas() {
        // Publishing, replacing and withdrawing an activation on the source
        // produce Activation deltas Enabled, Reloaded, Invalidated with
        // consecutive seqs; the snapshot's activation table follows.
    }

    #[tokio::test]
    #[ignore = "U2: pending"]
    async fn contributions_deltas_after_seq_and_gap_detection() {
        // deltas(generation, after = 3) returns seq 4.. in order with complete
        // true; after a buffer overflow (more than DELTA_BUFFER_LEN) an old
        // `after` returns complete false; another generation returns empty
        // and complete false.
    }

    #[tokio::test]
    #[ignore = "U2: pending"]
    async fn contributions_handshake_seeds_status_bar_and_badges() {
        // attached() with an InitializeResult carrying status bar values and
        // a badge: the snapshot shows them; detached() keeps the declared
        // items but hides the process-set values.
    }

    #[tokio::test]
    #[ignore = "U2: pending"]
    async fn contributions_panel_request_ensures_running_and_returns_outcome() {
        // A FakeLifecycle whose runtime answers panel/request with {"ok":1}:
        // panel_request returns CallOutcome::Ok; an extension error returns
        // CallOutcome::Error; an unknown panel is not_found and nothing is
        // sent.
    }

    #[tokio::test(start_paused = true)]
    #[ignore = "U2: pending"]
    async fn contributions_panel_request_times_out_after_thirty_seconds() {
        // A runtime that never answers: CallOutcome::Error with timeout after
        // 30 s of paused time.
    }

    #[tokio::test]
    #[ignore = "U2: pending"]
    async fn contributions_command_invoke_requires_declared_command() {
        // An undeclared command id: not_found, nothing sent; a declared one
        // sends command/invoke {id, args}.
    }

    #[tokio::test]
    #[ignore = "U2: pending"]
    async fn contributions_changed_event_is_only_a_refetch_signal() {
        // An instance's contributions replaced wholesale (reload with another
        // manifest): extensions://changed is emitted with the generation and
        // seq.
    }
}
