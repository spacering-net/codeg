//! What the board tells the personal agent running in this process: a task's
//! connection it dispatched was opened, and an acceptance round changed under
//! its card. The personal agent sits above the board, so it implements
//! [`WorkTaskPaHooks`] and installs it at startup
//! (`personal_agent::bridge::install_hooks`); split out for the crate
//! layering.
//!
//! [`hooks`] is `Some` exactly where `personal_agent::host::host()` is: a hook
//! is installed and this process runs the assistants. The board's database
//! reads and writes never wait on it; only telling the assistants does.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;

use crate::db::entities::personal_agent_verification as round_entity;

/// The personal agent of this process, as the board reaches it.
#[async_trait]
pub trait WorkTaskPaHooks: Send + Sync {
    /// Whether this process runs the assistants now (its personal-agent host
    /// is built). [`hooks`] gives the hooks only then.
    fn running(&self) -> bool;

    /// A task's connection was opened: when an assistant dispatched the
    /// task, it answers the task's questions and plan approvals for the
    /// owner (personal agent 7.3.1).
    async fn task_connection_opened(&self, connection_id: &str);

    /// Round `round` changed (gone stale, or its version delivered): its
    /// assistant's acceptance card shows it now.
    async fn refresh_acceptance_card(&self, round: &round_entity::Model);

    /// Round `round` was just moved from `Accepted` to `Changed`: its
    /// assistant opens the reminder to have it checked again.
    async fn round_changed(&self, round: &round_entity::Model);
}

static HOOKS: OnceLock<Arc<dyn WorkTaskPaHooks>> = OnceLock::new();

/// Install the personal agent's side, once per process (both entry points,
/// at startup). A second install is ignored.
pub fn install(hooks: Arc<dyn WorkTaskPaHooks>) {
    let _ = HOOKS.set(hooks);
}

/// The personal agent's hooks, when it runs in this process. `None` where
/// none is installed or no assistant runs here: the board then tells
/// nobody, as it does in a process that runs no assistants.
pub fn hooks() -> Option<Arc<dyn WorkTaskPaHooks>> {
    if_running(HOOKS.get())
}

fn if_running(hooks: Option<&Arc<dyn WorkTaskPaHooks>>) -> Option<Arc<dyn WorkTaskPaHooks>> {
    hooks.filter(|h| h.running()).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Hooks(bool);

    #[async_trait]
    impl WorkTaskPaHooks for Hooks {
        fn running(&self) -> bool {
            self.0
        }

        async fn task_connection_opened(&self, _connection_id: &str) {}

        async fn refresh_acceptance_card(&self, _round: &round_entity::Model) {}

        async fn round_changed(&self, _round: &round_entity::Model) {}
    }

    /// The board tells the personal agent only where one is installed and
    /// runs: with none installed, or one whose host is not built, it tells
    /// nobody — as when `personal_agent::host::host()` is `None`.
    #[test]
    fn hooks_are_there_only_where_the_personal_agent_runs() {
        assert!(hooks().is_none(), "no test installs the process's hooks");
        assert!(if_running(None).is_none());
        let idle: Arc<dyn WorkTaskPaHooks> = Arc::new(Hooks(false));
        assert!(if_running(Some(&idle)).is_none());
        let live: Arc<dyn WorkTaskPaHooks> = Arc::new(Hooks(true));
        assert!(if_running(Some(&live)).is_some());
    }
}
