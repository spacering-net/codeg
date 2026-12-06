//! Which connections and rows are the personal agent's: the owner labels of
//! its connections and the `source_batch_id` of work no turn runs. Split out
//! of `personal_agent` and `personal_agent::dispatch` for the crate layering
//! (the database services and the ACP layer read them, below the personal
//! agent).

/// Owner label of the personal agent's own connection.
pub const OWNER_LABEL: &str = "personal_agent";
/// Owner label of the conversations it dispatches.
pub const DISPATCH_OWNER_LABEL: &str = "personal_agent_dispatch";

/// Whether a connection with this owner label is driven by the personal
/// agent's engine (its own, or one it dispatched).
pub fn is_personal_agent_owner(owner_window_label: &str) -> bool {
    owner_window_label == OWNER_LABEL || owner_window_label == DISPATCH_OWNER_LABEL
}

/// The `source_batch_id` of work no turn runs (a card's or a row's
/// follow-up): no batch has it, so no turn's stop reaches it — and it is
/// not "none recorded", which falls back to the turn that made it.
pub(crate) const NO_TURN: i32 = 0;
