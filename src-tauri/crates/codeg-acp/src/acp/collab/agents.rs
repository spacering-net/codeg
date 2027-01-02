//! Which agent a call of `start_agent` names, what it runs on and where it
//! works.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use codeg_extension::hooks::{ConversationCreateKind, Origin};
use codeg_protocol::acp::delegation::types::{
    delegation_target_from_args, DelegationTarget, DelegationTargetError, BOT_TARGET,
};
use codeg_protocol::agent::PickReason;
use serde_json::Value;

use super::tools::{copy_name, Caller, Launch, Starts};
use super::{log, options, worktree, CollabConfig};
use crate::acp::connection::{session_host, AgentAvailabilityLookup};
use crate::acp::custom_registry;
use crate::acp::delegation::assistants::AssistantLookup;
use crate::acp::delegation::instances::{folder_at, naming_refusal, source_of_child};
use crate::acp::delegation::link::AssistantLink;
use crate::acp::delegation::types::DelegationAssistant;
use crate::commands::conversation_ops::emit_conversation_created;
use codeg_core::commands::ext_workspace::{
    conversation_title, CommittedTitle, ConversationCandidate,
};
use crate::db::service::{conversation_source_service, folder_service};
use crate::db::AppDatabase;
use crate::models::agent::BUILTIN_AGENT_TYPES;
use crate::models::AgentPick;

pub struct LiveStarts {
    pub db: AppDatabase,
    pub data_dir: PathBuf,
    pub assistants: Arc<dyn AssistantLookup>,
    pub availability: Arc<dyn AgentAvailabilityLookup>,
}

impl LiveStarts {
    /// The agent the arguments name, and the assistant it is.
    async fn named(
        &self,
        args: &Value,
    ) -> Result<(AgentPick, Option<DelegationAssistant>), String> {
        let target = match delegation_target_from_args(args) {
            Ok(target) => target,
            Err(DelegationTargetError::InvalidBot(raw))
            | Err(DelegationTargetError::InvalidAssistantId(raw)) => {
                return Err(self.no_assistant(&raw).await);
            }
            Err(DelegationTargetError::InvalidAgentType(raw)) => {
                return Err(format!("There is no agent `{raw}`. {}", self.offered().await));
            }
            Err(DelegationTargetError::Missing) => {
                return Err(format!("`agent_type` is missing. {}", self.offered().await));
            }
        };
        let (asked, found) = match target {
            DelegationTarget::Agent(id) => {
                let fixed = Some(id.clone()).filter(|id| !id.is_default());
                return Ok((AgentPick::new(id.kind(), fixed), None));
            }
            DelegationTarget::Bot(uid) => {
                let found = self.assistants.by_uid(&uid).await;
                (uid, found)
            }
            DelegationTarget::Assistant(id) => {
                (id.to_string(), self.assistants.by_legacy_id(id).await)
            }
        };
        match found {
            Some(found) => Ok((found.pick(), Some(found.into()))),
            None => Err(self.no_assistant(&asked).await),
        }
    }

    async fn no_assistant(&self, asked: &str) -> String {
        format!("There is no assistant `{asked}`. {}", self.offered().await)
    }

    /// Who can be started now, as a call names them: the tool's own list is from
    /// the session's start, and has no assistants.
    async fn offered(&self) -> String {
        let disabled = self.availability.disabled_agent_wire_slugs().await;
        let customs = custom_registry::all();
        let kinds: Vec<String> = BUILTIN_AGENT_TYPES
            .iter()
            .chain(&customs)
            .map(|kind| kind.as_wire().into_owned())
            .filter(|kind| !disabled.contains(kind))
            .collect();
        let mut said = format!("There are: {}.", kinds.join(", "));
        let assistants = self.assistants.roster().await;
        if !assistants.is_empty() {
            let names = assistants.iter().map(|a| format!("{BOT_TARGET}{} ({})", a.uid, a.name));
            let names: Vec<String> = names.collect();
            said.push_str(&format!(" The user's assistants: {}.", names.join(", ")));
        }
        said
    }

    /// The folder it works in, by the directory asked for, else the caller's.
    async fn folder(&self, caller: &Caller, args: &Value) -> Result<(i32, String), String> {
        let asked = args
            .get("working_dir")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|dir| !dir.is_empty());
        let dir = match asked {
            Some(dir) if !Path::new(dir).is_absolute() => {
                return Err(format!("`working_dir` must be an absolute path, not `{dir}`."));
            }
            Some(dir) => PathBuf::from(dir),
            None => caller.working_dir.clone(),
        };
        if !dir.is_dir() {
            return Err(format!("There is no directory {}.", dir.display()));
        }
        let path = dir.to_string_lossy().into_owned();
        let conn = &self.db.conn;
        // The folder it is, however the agent wrote it.
        let known = folder_at(conn, &path).await.map_err(|error| error.to_string())?;
        let path = known.map_or(path, |folder| folder.path);
        let folder = folder_service::ensure_folder_for_path(conn, &path)
            .await
            .map_err(|error| error.to_string())?;
        Ok((folder.id, path))
    }
}

#[async_trait]
impl Starts for LiveStarts {
    async fn prepare(
        &self,
        caller: &Caller,
        args: &Value,
        config: &CollabConfig,
    ) -> Result<Launch, String> {
        let (mut pick, assistant) = self.named(args).await?;
        if let Some(raw) = args.get("options").and_then(Value::as_str) {
            let named = options::parse(raw)?;
            if assistant.is_some() && !named.is_empty() {
                return Err(
                    "An assistant has settings of its own: leave `options` out.".to_owned()
                );
            }
            let picked = session_host::of(&caller.connection_id).map(|host| {
                let shell = host.shell();
                shell.read_transcript(|said| options::picked(said.items(), pick.agent))
            });
            if let Some(why) = options::refusal(&named, &picked.unwrap_or_default()) {
                return Err(why);
            }
        }
        if assistant.is_none() {
            let fixed = config
                .agent_defaults
                .get(&pick.agent)
                .and_then(|defaults| defaults.agent_instance.clone());
            if let Some(named) = pick.fixed.as_ref().filter(|named| fixed.as_ref() != Some(*named))
            {
                if let Some(why) = naming_refusal(&self.db, &self.data_dir, named).await {
                    return Err(why);
                }
            }
            pick.fixed = pick.fixed.or(fixed);
        }
        let (folder_id, dir) = self.folder(caller, args).await?;
        if copy_name(args)?.is_some() {
            if let Some(why) = worktree::refusal(Path::new(&dir)).await {
                return Err(why);
            }
        }
        let picked = source_of_child(
            &self.db,
            &self.data_dir,
            &pick,
            caller.conversation_id,
            Some(&dir),
        )
        .await?;
        Ok(Launch {
            agent_type: pick.agent,
            instance: picked.instance,
            reason: picked.reason,
            assistant: assistant.map(|a| AssistantLink {
                id: a.bot_uid.is_none().then_some(a.id),
                bot_uid: a.bot_uid.clone(),
                snapshot: a.run_snapshot(),
            }),
            folder_id,
        })
    }

    async fn title(
        &self,
        caller: &Caller,
        launch: &Launch,
        title: String,
    ) -> Option<CommittedTitle> {
        conversation_title(ConversationCandidate {
            agent: launch.agent_type,
            folder_id: Some(launch.folder_id),
            kind: ConversationCreateKind::Delegation,
            parent_conversation_id: Some(caller.conversation_id),
            title: Some(title),
            origin: Some(Origin::Delegation),
        })
        .await
    }

    async fn made(&self, conversation_id: i32, launch: &Launch) {
        emit_conversation_created(conversation_id, Some(Origin::Delegation));
        let reason: &PickReason = &launch.reason;
        let kept =
            conversation_source_service::set_reason(&self.db.conn, conversation_id, Some(reason))
                .await;
        if let Err(error) = kept {
            log("why the agent is on its source was not kept", conversation_id, &error);
        }
    }

    async fn ended(&self, conversation_id: i32, completed: Option<&str>) {
        use sea_orm::EntityTrait;
        let row = crate::db::entities::conversation::Entity::find_by_id(conversation_id)
            .one(&self.db.conn)
            .await;
        let Some(uid) = row.ok().flatten().and_then(|row| row.bot_uid) else {
            return;
        };
        self.assistants
            .record_delegation(&uid, conversation_id, completed)
            .await;
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::acp::delegation::assistants::DelegatableAssistant;
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::models::agent::AgentType;
    use crate::models::personal_agent_bots::BotAvatar;

    struct One;

    #[async_trait]
    impl AssistantLookup for One {
        async fn by_uid(&self, uid: &str) -> Option<DelegatableAssistant> {
            self.roster().await.into_iter().find(|a| a.uid == uid)
        }

        async fn by_legacy_id(&self, _: i32) -> Option<DelegatableAssistant> {
            None
        }

        async fn roster(&self) -> Vec<DelegatableAssistant> {
            vec![DelegatableAssistant {
                id: 1,
                uid: "9f2c".to_owned(),
                name: "Reviewer".to_owned(),
                agent_type: AgentType::Codex,
                agent_instance: None,
                agent_options: Default::default(),
                instructions: String::new(),
                avatar: BotAvatar::default_for("9f2c"),
                legacy_id: None,
            }]
        }
    }

    #[async_trait]
    impl AgentAvailabilityLookup for One {
        async fn disabled_agent_wire_slugs(&self) -> Vec<String> {
            vec!["codex".to_owned()]
        }
    }

    /// Nothing said so ahead of time: the refusal is where an agent learns whom
    /// it can name.
    #[tokio::test]
    async fn one_that_names_nobody_there_is_hears_who_there_is() {
        let starts = LiveStarts {
            db: fresh_in_memory_db().await,
            data_dir: PathBuf::new(),
            assistants: Arc::new(One),
            availability: Arc::new(One),
        };
        let named = |args: Value| {
            let starts = &starts;
            async move { starts.named(&args).await }
        };
        let (pick, assistant) = named(json!({ "agent_type": "bot:9f2c" })).await.unwrap();
        assert_eq!(pick.agent, AgentType::Codex);
        assert_eq!(assistant.unwrap().name, "Reviewer");
        for (args, why) in [
            (json!({ "agent_type": "Reviewer" }), "There is no agent `Reviewer`."),
            (json!({ "agent_type": "bot:gone" }), "There is no assistant `gone`."),
            (json!({}), "`agent_type` is missing."),
        ] {
            let Err(refused) = named(args).await else {
                panic!("{why}");
            };
            let there_are = format!("{why} There are: claude_code, open_code, ");
            assert!(refused.starts_with(&there_are), "{refused}");
            assert!(refused.ends_with(" The user's assistants: bot:9f2c (Reviewer)."), "{refused}");
        }
    }
}
