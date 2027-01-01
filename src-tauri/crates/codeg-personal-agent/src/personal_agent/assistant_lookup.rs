//! The owner's assistants as the delegation layer looks them up
//! ([`AssistantLookup`]): read from the live database and the data dir,
//! through the personal agent's own rules for which work an assistant runs
//! on and what its persona says. The ACP layer cannot see the personal agent,
//! so it is here, and startup hands it to what starts agents.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use codeg_protocol::acp::delegation::assistants::ROSTER_DESCRIPTION_CAP;

use crate::acp::delegation::assistants::{AssistantLookup, DelegatableAssistant};
use crate::db::AppDatabase;
use crate::models::personal_agent_bots::BotAvatar;

/// `AssistantLookup` over the live database (and the data dir, where
/// their personas are).
pub struct DbAssistantLookup {
    pub db: Arc<AppDatabase>,
    pub data_dir: PathBuf,
}

impl DbAssistantLookup {
    async fn delegatable(
        &self,
        row: crate::db::entities::personal_agent::Model,
    ) -> Option<DelegatableAssistant> {
        if row.deleted_at.is_some() || row.hidden {
            return None;
        }
        let work = crate::personal_agent::dispatch::usable_work(&self.db, &row).await?;
        let soul = crate::personal_agent::workdir::soul_text(&self.data_dir, &row);
        Some(DelegatableAssistant {
            id: row.id,
            uid: row.uid.clone()?,
            name: crate::personal_agent::messages::display_name(&row),
            persona: crate::personal_agent::team::persona_head(
                &soul,
                ROSTER_DESCRIPTION_CAP,
            ),
            agent_type: work.agent_type,
            agent_instance: work.pick().fixed,
            agent_options: work.agent_options,
            instructions: row.work_instructions.clone().unwrap_or_default(),
            avatar: BotAvatar::parse(&row.avatar),
            legacy_id: row.legacy_assistant_id,
        })
    }

    async fn rows(&self) -> Vec<crate::db::entities::personal_agent::Model> {
        match crate::db::service::personal_agent_service::list_bots(&self.db.conn).await {
            Ok(list) => list,
            Err(e) => {
                tracing::warn!(
                    target: "codeg_lib::acp::delegation::assistants",
                    "[delegation] assistants lookup failed: {e}"
                );
                Vec::new()
            }
        }
    }
}

#[async_trait]
impl AssistantLookup for DbAssistantLookup {
    async fn by_uid(&self, uid: &str) -> Option<DelegatableAssistant> {
        let row = self
            .rows()
            .await
            .into_iter()
            .find(|b| b.uid.as_deref() == Some(uid))?;
        self.delegatable(row).await
    }

    async fn by_legacy_id(&self, legacy_id: i32) -> Option<DelegatableAssistant> {
        let row = self
            .rows()
            .await
            .into_iter()
            .find(|b| b.legacy_assistant_id == Some(legacy_id))?;
        self.delegatable(row).await
    }

    async fn roster(&self) -> Vec<DelegatableAssistant> {
        let mut out = Vec::new();
        for row in self.rows().await {
            if let Some(a) = self.delegatable(row).await {
                out.push(a);
            }
        }
        out
    }

    async fn record_delegation(
        &self,
        uid: &str,
        child_conversation_id: i32,
        completed: Option<&str>,
    ) {
        use crate::db::service::conversation_service;
        use crate::db::service::personal_agent_service as pa;
        use crate::personal_agent::workdir;
        let Some(row) = self
            .rows()
            .await
            .into_iter()
            .find(|b| b.uid.as_deref() == Some(uid))
        else {
            return;
        };
        // Its directory made first; one that cannot be gets no line now.
        if let Err(e) =
            crate::personal_agent::ready::ensure_worker_ready(&self.db, &self.data_dir, row.id).await
        {
            tracing::warn!(
                target: "codeg_lib::acp::delegation::assistants",
                "[delegation] {uid}: no log line, its directory is not made: {e}"
            );
            return;
        }
        let child = conversation_service::get_by_id(&self.db.conn, child_conversation_id)
            .await
            .ok();
        let parent = match child.as_ref().and_then(|c| c.parent_id) {
            Some(p) => conversation_service::get_by_id(&self.db.conn, p).await.ok(),
            None => None,
        };
        let one_line = |t: &str| -> String {
            let line: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
            let mut out: String = line.chars().take(200).collect();
            if line.chars().count() > 200 {
                out.push('…');
            }
            out
        };
        let outcome = match completed.map(one_line) {
            Some(said) if said.is_empty() => "done".to_string(),
            Some(said) => format!("done: {said}"),
            None => "ended without a result".to_string(),
        };
        let from = match &parent {
            Some(p) => format!(
                "conversation #{} \"{}\"",
                p.id,
                one_line(p.title.as_deref().unwrap_or(""))
            ),
            None => "a conversation".to_string(),
        };
        let what = child
            .as_ref()
            .and_then(|c| c.title.as_deref())
            .map(one_line)
            .unwrap_or_default();
        // On the owner's clock, in the day the hours count it to — the log
        // a tidy-up reads for that day (`presence::hours_day`).
        let tz = crate::personal_agent::clock::zone_of(
            &crate::personal_agent::history::prefs_of(&self.db).await.time_zone,
        );
        let now = chrono::Utc::now();
        let day = crate::personal_agent::tidy::day_word(
            crate::personal_agent::presence::hours_day(now, tz),
        );
        let line = format!(
            "- {} @-mentioned in {from}: {what} — {outcome} (its session #{child_conversation_id})",
            now.with_timezone(&tz).format("%H:%M"),
        );
        // The row read again and the line written in one hold of the claim:
        // a delete removes the directory under it, so one deleted (or moved)
        // meanwhile is not written to, nor made again.
        let _claim = workdir::WORKDIR_CLAIM.lock().await;
        let Ok(Some(row)) = pa::get_bot(&self.db.conn, row.id).await else {
            return;
        };
        let dir = workdir::workdir_of_bot(&self.data_dir, &row);
        if !workdir::is_workdir(&dir) {
            tracing::warn!(
                target: "codeg_lib::acp::delegation::assistants",
                "[delegation] {uid}: no log line, {} is not its directory",
                dir.display()
            );
            return;
        }
        if let Err(e) = workdir::append_log_line(&dir, &day, &line).await {
            tracing::warn!(
                target: "codeg_lib::acp::delegation::assistants",
                "[delegation] {uid}: log line not written: {e}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::service::personal_agent_service::{self as pa, AgentColumns, NewWorker};

    fn codex(agent_instance: Option<&str>) -> AgentColumns {
        AgentColumns {
            agent_type: "codex".into(),
            agent_instance: agent_instance.map(str::to_string),
            agent_options_json: "{}".into(),
            label_snapshot_json: r#"{"agent":"Codex CLI","mode":null,"options":[]}"#.into(),
        }
    }

    /// An assistant is delegated to on the source fixed for its work, the
    /// agent's own settings too, and one by the rules carries none.
    #[tokio::test]
    async fn an_assistant_is_delegated_to_on_the_source_fixed_for_its_work() {
        let db = Arc::new(crate::db::test_helpers::fresh_in_memory_db().await);
        let on_x = pa::create_worker(
            &db.conn,
            NewWorker::made(
                "Dev".into(),
                "{}".into(),
                codex(None),
                codex(Some("codex@x")),
                "{}".into(),
            ),
        )
        .await
        .unwrap();
        let own = pa::create_worker(
            &db.conn,
            NewWorker::made(
                "Docs".into(),
                "{}".into(),
                codex(None),
                codex(Some("codex")),
                "{}".into(),
            ),
        )
        .await
        .unwrap();
        let plain = pa::create_worker(
            &db.conn,
            NewWorker::made("Ops".into(), "{}".into(), codex(None), codex(None), "{}".into()),
        )
        .await
        .unwrap();
        let data = tempfile::tempdir().unwrap();
        let lookup = DbAssistantLookup {
            db: db.clone(),
            data_dir: data.path().to_path_buf(),
        };

        for (row, source) in [(&on_x, "codex@x"), (&own, "codex")] {
            let found = lookup
                .by_uid(row.uid.as_deref().unwrap())
                .await
                .expect("delegatable");
            assert_eq!(found.agent_type, crate::models::AgentType::Codex);
            assert_eq!(found.agent_instance, Some(source.parse().unwrap()));
        }
        let ops = lookup
            .by_uid(plain.uid.as_deref().unwrap())
            .await
            .expect("delegatable");
        assert_eq!(ops.agent_instance, None);
    }

    /// What an assistant was asked for elsewhere is a line in its own log: what
    /// it said in the end, or that it came to nothing.
    #[tokio::test]
    async fn what_an_assistant_was_started_for_is_in_its_log() {
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};

        let db = Arc::new(fresh_in_memory_db().await);
        // Its directory is made on the first line in it.
        let new = NewWorker {
            workdir_ready: false,
            ..NewWorker::made("Dev".into(), "{}".into(), codex(None), codex(None), "{}".into())
        };
        let bot = pa::create_worker(&db.conn, new).await.unwrap();
        let folder = seed_folder(&db, "/tmp/lookup-log").await;
        let child = seed_conversation(&db, folder, crate::models::AgentType::Codex).await;
        let data = tempfile::tempdir().unwrap();
        let lookup = DbAssistantLookup {
            db: db.clone(),
            data_dir: data.path().to_path_buf(),
        };
        let uid = bot.uid.as_deref().unwrap();
        lookup.record_delegation(uid, child, Some("All\n green")).await;
        lookup.record_delegation(uid, child, None).await;

        let row = pa::get_bot(&db.conn, bot.id).await.unwrap().unwrap();
        let dir = crate::personal_agent::workdir::workdir_of_bot(data.path(), &row);
        let written: String = std::fs::read_dir(dir.join(crate::personal_agent::workdir::LOG_DIR))
            .unwrap()
            .map(|day| std::fs::read_to_string(day.unwrap().path()).unwrap())
            .collect();
        assert!(written.contains("done: All green"), "{written}");
        assert!(written.contains("ended without a result"), "{written}");
    }
}
