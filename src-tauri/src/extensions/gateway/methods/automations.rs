//! Automations (plan §6.2 `automations:*`).
//!
//! Owner after wave 0: M2. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.

use codeg_extension::api::automations::{
    Automation, AutomationList, CreateAutomationParams, ListAutomationsParams, RunAutomationParams,
    RunAutomationResult,
};
use codeg_extension::{ExtError, ExtResult};

use crate::extensions::gateway::MethodContext;

/// `automations/list`. Lists automations (`automation_*_core`, read-only).
pub async fn list(
    cx: &MethodContext<'_>,
    params: ListAutomationsParams,
) -> ExtResult<AutomationList> {
    // NOT_IMPLEMENTED(M2)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M2"))
}

/// `automations/create`. Creates an automation (`automation_create_core`).
pub async fn create(
    cx: &MethodContext<'_>,
    params: CreateAutomationParams,
) -> ExtResult<Automation> {
    // NOT_IMPLEMENTED(M2)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M2"))
}

/// `automations/runNow`. Runs an automation now (`automation_run_now_core`, through the global engine; `unavailable` when no engine runs).
pub async fn run_now(
    cx: &MethodContext<'_>,
    params: RunAutomationParams,
) -> ExtResult<RunAutomationResult> {
    // NOT_IMPLEMENTED(M2)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M2"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "M2: pending"]
    async fn methods_automations_list_and_create() {
        // create returns the automation; list includes it.
    }

    #[tokio::test]
    #[ignore = "M2: pending"]
    async fn methods_automations_run_now_without_engine_is_unavailable() {
        // No engine (tests): runNow is unavailable.
    }
}
