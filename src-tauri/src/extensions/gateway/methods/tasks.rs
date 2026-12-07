//! Board tasks (plan §6.2 `tasks:*`).
//!
//! Owner after wave 0: M2. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.

use codeg_extension::api::tasks::{
    AddTaskNoteParams, CancelTaskParams, CreateTaskParams, GetTaskParams, ListTasksParams,
    StartTaskParams, Task, TaskList,
};
use codeg_extension::api::EmptyResult;
use codeg_extension::{ExtError, ExtResult};

use crate::extensions::gateway::MethodContext;

/// `tasks/list`. Lists board tasks (`codeg-work` commands, read-only).
pub async fn list(cx: &MethodContext<'_>, params: ListTasksParams) -> ExtResult<TaskList> {
    // NOT_IMPLEMENTED(M2)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M2"))
}

/// `tasks/get`. Reads one task; an unknown id is `not_found`.
pub async fn get(cx: &MethodContext<'_>, params: GetTaskParams) -> ExtResult<Task> {
    // NOT_IMPLEMENTED(M2)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M2"))
}

/// `tasks/create`. Creates a task, origin `extension:<instance>`.
pub async fn create(cx: &MethodContext<'_>, params: CreateTaskParams) -> ExtResult<Task> {
    // NOT_IMPLEMENTED(M2)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M2"))
}

/// `tasks/start`. Starts a task.
pub async fn start(cx: &MethodContext<'_>, params: StartTaskParams) -> ExtResult<EmptyResult> {
    // NOT_IMPLEMENTED(M2)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M2"))
}

/// `tasks/cancel`. Cancels a task.
pub async fn cancel(cx: &MethodContext<'_>, params: CancelTaskParams) -> ExtResult<EmptyResult> {
    // NOT_IMPLEMENTED(M2)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M2"))
}

/// `tasks/addNote`. Adds a note to a task.
pub async fn add_note(cx: &MethodContext<'_>, params: AddTaskNoteParams) -> ExtResult<EmptyResult> {
    // NOT_IMPLEMENTED(M2)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M2"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "M2: pending"]
    async fn methods_tasks_list_get_and_create() {
        // create returns the task; list includes it; get returns it; an unknown id is not_found.
    }

    #[tokio::test]
    #[ignore = "M2: pending"]
    async fn methods_tasks_start_cancel_and_note() {
        // start, cancel and addNote call the codeg-work commands; an unknown task is not_found.
    }
}
