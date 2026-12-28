//! The work a conversation nobody watches belongs to.

use codeg_protocol::agent::StopOwner;
use sea_orm::{ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder};

use crate::db::entities::automation_run::{self, AutomationRunStatus};
use crate::db::entities::conversation::ConversationKind;
use crate::db::entities::work_task::{self, WorkTaskStatus};
use crate::db::entities::{automation, conversation};

/// The run, the board task or the parent that waits for `conversation`; `None`
/// when nothing does.
pub(super) async fn owner_of(
    conn: &DatabaseConnection,
    conversation: &conversation::Model,
) -> Result<Option<StopOwner>, DbErr> {
    let run = automation_run::Entity::find()
        .filter(automation_run::Column::ConversationId.eq(conversation.id))
        .filter(automation_run::Column::Status.eq(AutomationRunStatus::Running))
        .order_by_desc(automation_run::Column::Id)
        .one(conn)
        .await?;
    if let Some(run) = run {
        let automation = automation::Entity::find_by_id(run.automation_id).one(conn).await?;
        return Ok(Some(StopOwner::AutomationRun {
            run_id: run.id,
            next_at: automation
                .filter(|automation| automation.enabled)
                .and_then(|automation| automation.next_run_at),
        }));
    }
    let task = work_task::Entity::find()
        .filter(work_task::Column::ConversationId.eq(conversation.id))
        .filter(work_task::Column::Status.is_in([
            WorkTaskStatus::Running,
            WorkTaskStatus::AwaitingInput,
            WorkTaskStatus::Merging,
        ]))
        .one(conn)
        .await?;
    if let Some(task) = task {
        return Ok(Some(StopOwner::WorkTask { task_id: task.id }));
    }
    Ok(conversation
        .parent_id
        .filter(|_| conversation.kind == ConversationKind::Delegate)
        .map(|parent| StopOwner::Delegation { parent }))
}
