//! Work-task execution engine (distinct from `commands::work_task`, the CRUD
//! surface). One engine per process, elected by an exclusive data-dir file
//! lock; built at boot in both desktop and server mode.

pub mod compact;
pub mod engine;
pub mod git;
pub mod pr_text;

pub use engine::{
    build_task_engine, engine, run_task_engine, wait_boot_reconciled, CleanupBlocked,
    EngineWorkTaskTools, GuideDelivery, GuideFrom, PrText, TaskEngine,
};
pub(crate) use engine::{guide_refused_as_moved, guide_refused_before_sending};
pub(crate) use engine::worktree_kept;
