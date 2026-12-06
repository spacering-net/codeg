//! What firing an automation does. The rest of the automation models are the
//! app's `models::automation`.

use serde::{Deserialize, Serialize};

/// What firing the automation does. Lives inside the config blob (not a
/// column) so every pre-existing row deserializes as the legacy default —
/// nothing queries automations by action.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationAction {
    /// Launch a headless agent session (the original behavior).
    #[default]
    LaunchSession,
    /// Enqueue a work task (status todo) on the target folder's board; the
    /// work-task engine owns the actual execution.
    EnqueueTask,
}
