//! Which conversations Codeg started by itself, and for whom: what a search
//! needs to tell the user's words from a task's prompt.

use std::collections::{HashMap, HashSet};

use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};

use crate::db::entities::conversation::ConversationKind;
use crate::db::entities::personal_agent_dispatch as dispatch;
use crate::db::entities::{automation_run, work_task};
use crate::db::AppDatabase;

/// Who made a conversation, as far as the search ranks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Made {
    /// An automation's, the board's, a dispatch's, a delegation's.
    pub by_codeg: bool,
    /// The assistant that handed it out.
    pub bot: Option<i32>,
}

/// Which conversations codeg made, read once a pass.
#[derive(Default)]
pub struct Makers {
    automations: HashSet<i32>,
    tasks: HashMap<i32, Option<i32>>,
    dispatched: HashMap<i32, i32>,
}

impl Makers {
    pub async fn load(db: &AppDatabase) -> Self {
        let conn = &db.conn;
        let automations = automation_run::Entity::find()
            .select_only()
            .column(automation_run::Column::ConversationId)
            .filter(automation_run::Column::ConversationId.is_not_null())
            .into_tuple::<Option<i32>>()
            .all(conn)
            .await
            .unwrap_or_default()
            .into_iter()
            .flatten()
            .collect();
        let dispatches: Vec<(Option<i32>, Option<i32>, i32)> = dispatch::Entity::find()
            .select_only()
            .column(dispatch::Column::ConversationId)
            .column(dispatch::Column::BotId)
            .column(dispatch::Column::Id)
            .into_tuple()
            .all(conn)
            .await
            .unwrap_or_default();
        let mut dispatched = HashMap::new();
        let mut by_dispatch = HashMap::new();
        for (conv, bot, id) in &dispatches {
            if let (Some(c), Some(b)) = (conv, bot) {
                dispatched.insert(*c, *b);
            }
            by_dispatch.insert(*id, *bot);
        }
        let tasks = work_task::Entity::find()
            .select_only()
            .column(work_task::Column::ConversationId)
            .column(work_task::Column::PersonalAgentDispatchId)
            .filter(work_task::Column::ConversationId.is_not_null())
            .into_tuple::<(Option<i32>, Option<i32>)>()
            .all(conn)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(c, d)| Some((c?, d.and_then(|d| by_dispatch.get(&d).copied().flatten()))))
            .collect();
        Self {
            automations,
            tasks,
            dispatched,
        }
    }

    pub fn of(&self, id: i32, kind: &ConversationKind) -> Made {
        let task = self.tasks.get(&id);
        let bot = self
            .dispatched
            .get(&id)
            .copied()
            .or(task.copied().flatten());
        Made {
            by_codeg: matches!(kind, ConversationKind::Delegate | ConversationKind::Loop)
                || self.automations.contains(&id)
                || task.is_some()
                || self.dispatched.contains_key(&id),
            bot,
        }
    }
}
