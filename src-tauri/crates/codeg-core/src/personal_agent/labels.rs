//! How an assistant is named where it is named in text (a handoff bundle's
//! authors, a roster line). Split out of `personal_agent::messages` for the
//! crate layering (the board's replay of a dispatch's bundle names its
//! authors below the personal agent); `messages` re-exports it.

use crate::db::entities::personal_agent as agent_entity;

pub fn display_name(b: &agent_entity::Model) -> String {
    let name = b.name.trim();
    if !name.is_empty() {
        return name.to_string();
    }
    match b.kind {
        crate::db::entities::personal_agent::BotKind::Primary => "the primary assistant".into(),
        crate::db::entities::personal_agent::BotKind::Worker => format!("assistant #{}", b.id),
    }
}
