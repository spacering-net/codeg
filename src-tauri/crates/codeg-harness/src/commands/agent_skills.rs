//! The agent-skill commands — the Skills page's list, read, save and
//! delete of an agent's own skills, and the composer menus' list of the
//! skills an agent's sessions load — with the helpers only they use. They go
//! through the skills engine (who reads which folder, Codeg's store, the
//! skills lock). Split out of `commands::acp` for the crate layering: the
//! skills engine sits above the agent connections, so its callers sit beside
//! it; the agent skill-directory helpers they share stay in `commands::acp`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
#[cfg(feature = "tauri-runtime")]
use tauri::State;

use crate::acp::error::AcpError;
use crate::acp::types::{
    AgentSkillContent, AgentSkillItem, AgentSkillLayout, AgentSkillLocation, AgentSkillScope,
    AgentSkillsListResult,
};
use crate::app_error::AppCommandError;
use crate::commands::acp::{
    build_skill_item, is_read_only_skill_path, list_skills_from_dir,
    locate_existing_skill_across_dirs, project_skill_dirs, read_skill_description,
    remove_skill_entry, scoped_skill_dirs, skill_content_path, skill_storage_spec,
    validate_skill_id, SkillStorageKind,
};
use crate::db::service::agent_setting_service;
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::skills::SkillsCtx;
use crate::web::event_bridge::EventEmitter;

fn scope_rank(scope: AgentSkillScope) -> u8 {
    match scope {
        AgentSkillScope::Global => 0,
        AgentSkillScope::Project => 1,
    }
}

/// Every skill an agent sees in a scope, for the Skills page — each with where
/// its link points and whose it is (`AgentSkillItem.owner`). Takes no lock.
#[cfg(test)]
async fn acp_list_agent_skills(
    agent_type: AgentType,
    workspace_path: Option<String>,
) -> Result<AgentSkillsListResult, AcpError> {
    list_agent_skills_in(&SkillsCtx::user(), agent_type, workspace_path, false).await
}

/// With `include_broken`, list dangling links too so they can be repaired.
#[codeg_macros::boxed_async]
pub async fn acp_list_agent_skills_with(
    db: &AppDatabase,
    agent_type: AgentType,
    workspace_path: Option<String>,
    include_broken: bool,
) -> Result<AgentSkillsListResult, AcpError> {
    let ctx = SkillsCtx::user_for_db(db)
        .await
        .map_err(|error| AcpError::protocol(error.message))?;
    list_agent_skills_in(&ctx, agent_type, workspace_path, include_broken).await
}

async fn list_agent_skills_in(
    ctx: &SkillsCtx,
    agent_type: AgentType,
    workspace_path: Option<String>,
    include_broken: bool,
) -> Result<AgentSkillsListResult, AcpError> {
    let Some(spec) = skill_storage_spec(agent_type) else {
        return Ok(AgentSkillsListResult {
            supported: false,
            message: Some(format!("{agent_type} 暂不支持在设置页管理 Skills")),
            locations: Vec::new(),
            skills: Vec::new(),
        });
    };

    let mut locations = Vec::new();
    let mut skills_by_key: BTreeMap<String, AgentSkillItem> = BTreeMap::new();
    let mut scanned: Vec<(AgentSkillScope, PathBuf)> = Vec::new();

    for dir in global_skill_dirs(ctx, agent_type, &spec.global_dirs) {
        locations.push(AgentSkillLocation {
            scope: AgentSkillScope::Global,
            path: dir.to_string_lossy().to_string(),
            exists: dir.exists(),
        });
        let listed = list_skills_from_dir(AgentSkillScope::Global, dir, spec.kind)?;
        for skill in listed {
            let key = format!("global:{}", skill.id);
            skills_by_key.entry(key).or_insert(skill);
        }
        scanned.push((AgentSkillScope::Global, dir.clone()));
    }

    if let Some(workspace) = workspace_path.as_deref().map(str::trim) {
        if !workspace.is_empty() {
            // The same directories, in the same order, that the WRITE path
            // resolves through `scoped_skill_dirs` — for DeepSeek and Kimi Code
            // under the repo root, not the workspace, and for ZCode under every
            // folder up to it. Listing the workspace's own dirs instead would
            // make a skill saved from a nested workspace vanish from the list
            // that is meant to show it.
            for project_dir in project_skill_dirs(agent_type, &spec, workspace) {
                locations.push(AgentSkillLocation {
                    scope: AgentSkillScope::Project,
                    path: project_dir.to_string_lossy().to_string(),
                    exists: project_dir.exists(),
                });
                let listed =
                    list_skills_from_dir(AgentSkillScope::Project, &project_dir, spec.kind)?;
                for skill in listed {
                    let key = format!("project:{}", skill.id);
                    skills_by_key.entry(key).or_insert(skill);
                }
                scanned.push((AgentSkillScope::Project, project_dir));
            }
        }
    }

    if include_broken {
        for (scope, dir) in &scanned {
            let prefix = match scope {
                AgentSkillScope::Global => "global",
                AgentSkillScope::Project => "project",
            };
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let id = entry.file_name().to_string_lossy().into_owned();
                let path = entry.path();
                let dangling = fs::symlink_metadata(&path)
                    .map(|meta| meta.file_type().is_symlink())
                    .unwrap_or(false)
                    && fs::metadata(&path).is_err();
                if !dangling || validate_skill_id(&id).is_err() {
                    continue;
                }
                skills_by_key
                    .entry(format!("{prefix}:{id}"))
                    .or_insert_with(|| {
                        build_skill_item(id, *scope, AgentSkillLayout::SkillDirectory, path)
                    });
            }
        }
    }

    let mut skills = skills_by_key.into_values().collect::<Vec<_>>();
    for skill in &mut skills {
        if is_read_only_skill_path(agent_type, Path::new(&skill.path)) {
            skill.read_only = true;
        }
    }
    skills.sort_by(|a, b| {
        scope_rank(a.scope)
            .cmp(&scope_rank(b.scope))
            .then_with(|| a.name.cmp(&b.name))
    });
    crate::skills::world::annotate_items(&crate::skills::store_dir(), &mut skills);

    Ok(AgentSkillsListResult {
        supported: true,
        message: None,
        locations,
        skills,
    })
}

/// The skills an agent's sessions can load, for the composer menus. OpenCode
/// loads skills from more folders than the Skills settings page manages for it
/// (`acp::opencode_skills`), so its menu reads them all, with the environment
/// OpenCode is launched with; every other agent's menu uses the Skills page
/// listing.
pub async fn acp_list_agent_runtime_skills_core(
    agent_type: AgentType,
    workspace_path: Option<String>,
    db: &AppDatabase,
) -> Result<AgentSkillsListResult, AcpError> {
    if agent_type != AgentType::OpenCode {
        return acp_list_agent_skills_with(db, agent_type, workspace_path, false).await;
    }
    let env = agent_setting_service::load_agent_env(&db.conn, agent_type).await;
    let workspace = workspace_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(Path::new);
    let mut listing = crate::acp::opencode_skills::SkillSources::for_env(&env).listing(workspace);
    crate::skills::world::annotate_items(&crate::skills::store_dir(), &mut listing.skills);
    Ok(listing)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_list_agent_runtime_skills(
    agent_type: AgentType,
    workspace_path: Option<String>,
    db: State<'_, AppDatabase>,
) -> Result<AgentSkillsListResult, AcpError> {
    acp_list_agent_runtime_skills_core(agent_type, workspace_path, &db).await
}

pub async fn acp_read_agent_skill_core(
    db: &AppDatabase,
    agent_type: AgentType,
    scope: AgentSkillScope,
    skill_id: String,
    workspace_path: Option<String>,
) -> Result<AgentSkillContent, AcpError> {
    let ctx = SkillsCtx::user_for_db(db)
        .await
        .map_err(|error| AcpError::protocol(error.message))?;
    read_agent_skill_in(&ctx, agent_type, scope, skill_id, workspace_path).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn acp_read_agent_skill(
    db: State<'_, AppDatabase>,
    agent_type: AgentType,
    scope: AgentSkillScope,
    skill_id: String,
    workspace_path: Option<String>,
) -> Result<AgentSkillContent, AcpError> {
    acp_read_agent_skill_core(&db, agent_type, scope, skill_id, workspace_path).await
}

async fn read_agent_skill_in(
    ctx: &SkillsCtx,
    agent_type: AgentType,
    scope: AgentSkillScope,
    skill_id: String,
    workspace_path: Option<String>,
) -> Result<AgentSkillContent, AcpError> {
    let Some(spec) = skill_storage_spec(agent_type) else {
        return Err(AcpError::protocol(format!(
            "{agent_type} skills are not supported in Settings yet"
        )));
    };
    let id = validate_skill_id(&skill_id)?;
    let dirs = page_scope_dirs(
        ctx,
        agent_type,
        scope,
        workspace_path.as_deref(),
        &spec.global_dirs,
    )?;

    let mut skill = locate_existing_skill_across_dirs(&dirs, spec.kind, &id, scope)
        .ok_or_else(|| AcpError::protocol(format!("skill not found: {id}")))?;
    if is_read_only_skill_path(agent_type, Path::new(&skill.path)) {
        skill.read_only = true;
    }
    crate::skills::world::annotate_items(
        &crate::skills::store_dir(),
        std::slice::from_mut(&mut skill),
    );
    let content_path = skill_content_path(skill.layout, Path::new(&skill.path));
    let content = fs::read_to_string(&content_path)
        .map_err(|e| AcpError::protocol(format!("failed to read skill content: {e}")))?;
    Ok(AgentSkillContent { skill, content })
}

/// A Skills page error with its stable code.
fn skill_page_error(
    base: AppCommandError,
    code: &str,
    detail: Option<String>,
) -> AppCommandError {
    crate::skills::coded_error(base, code, detail)
}

fn skill_page_input_error(error: AcpError) -> AppCommandError {
    use crate::skills::model::codes;
    skill_page_error(
        AppCommandError::invalid_input(error.to_string()),
        codes::SKILL_INVALID,
        None,
    )
}

/// Which agents read the directory a Skills page write went into.
fn skill_page_readers(
    ctx: &crate::skills::SkillsCtx,
    path: &Path,
    agent_type: AgentType,
) -> Vec<AgentType> {
    let readers = ctx.readers_of_entry(path);
    if readers.is_empty() {
        vec![agent_type]
    } else {
        readers
    }
}

/// Where a Skills page write goes: the agent's directories of the scope, in
/// its reading order, how it lays skills out, and — for each directory —
/// the other agents that read it too (global directories several agents
/// read, as the skills engine works them out; none for a project's).
pub struct SkillPageDirs {
    pub kind: SkillStorageKind,
    pub dirs: Vec<PathBuf>,
    /// Parallel to `dirs`: the OTHER agents reading each.
    pub shared_with: Vec<Vec<AgentType>>,
    /// Parallel to `dirs`: the agent CLI's own bundled skills (Codex's
    /// `skills/.system`, …) — never where a new skill goes.
    pub read_only: Vec<bool>,
}

/// Works out an agent's [`SkillPageDirs`] — called by the Skills page's save
/// and delete once they hold the skills lock (and by a preflight, which takes
/// none), so who reads each folder is what it is when the write happens, not
/// what it was when the request came in.
pub type SkillPageDirsFn<'a> =
    dyn Fn() -> Result<SkillPageDirs, AppCommandError> + Send + Sync + 'a;

impl SkillPageDirs {
    /// `dirs` of `agent_type`, each with the other agents of `ctx` that
    /// read it.
    pub fn with_readers(
        ctx: &crate::skills::SkillsCtx,
        agent_type: AgentType,
        kind: SkillStorageKind,
        dirs: Vec<PathBuf>,
    ) -> Self {
        let shared_with = dirs
            .iter()
            .map(|dir| {
                ctx.dir_info(dir)
                    .map(|info| {
                        info.readers
                            .iter()
                            .copied()
                            .filter(|a| *a != agent_type)
                            .collect()
                    })
                    .unwrap_or_default()
            })
            .collect();
        let read_only = dirs
            .iter()
            .map(|dir| {
                is_read_only_skill_path(agent_type, dir)
                    || ctx
                        .dir_info(dir)
                        .is_some_and(|info| !info.read_only_for.is_empty())
            })
            .collect();
        Self {
            kind,
            dirs,
            shared_with,
            read_only,
        }
    }

    /// Where a new skill goes: the first folder only this agent reads that
    /// is not the agent CLI's own.
    fn own_dir(&self) -> Option<&PathBuf> {
        self.dirs
            .iter()
            .zip(&self.shared_with)
            .zip(&self.read_only)
            .find(|((_, others), read_only)| others.is_empty() && !**read_only)
            .map(|((dir, _), _)| dir)
    }

    /// The other agents reading the directory `entry` is in.
    fn others_reading(&self, entry: &Path) -> Vec<AgentType> {
        let Some(parent) = entry.parent() else {
            return Vec::new();
        };
        let key = crate::skills::fsio::normalize(parent);
        self.dirs
            .iter()
            .zip(&self.shared_with)
            .find(|(dir, _)| {
                crate::skills::fsio::same_path(&crate::skills::fsio::normalize(dir), &key)
            })
            .map(|(_, others)| others.clone())
            .unwrap_or_default()
    }
}

fn global_skill_dirs<'a>(
    ctx: &'a SkillsCtx,
    agent_type: AgentType,
    inherited: &'a [PathBuf],
) -> &'a [PathBuf] {
    ctx.agent(agent_type).map_or(inherited, |agent| &agent.dirs)
}

fn page_scope_dirs(
    ctx: &SkillsCtx,
    agent_type: AgentType,
    scope: AgentSkillScope,
    workspace_path: Option<&str>,
    inherited: &[PathBuf],
) -> Result<Vec<PathBuf>, AcpError> {
    match scope {
        AgentSkillScope::Global => Ok(global_skill_dirs(ctx, agent_type, inherited).to_vec()),
        AgentSkillScope::Project => scoped_skill_dirs(agent_type, scope, workspace_path),
    }
}

/// The agent's [`SkillPageDirs`] for a scope.
fn skill_page_dirs(
    ctx: &crate::skills::SkillsCtx,
    agent_type: AgentType,
    scope: AgentSkillScope,
    skill_id: &str,
    workspace_path: Option<&str>,
) -> Result<SkillPageDirs, AppCommandError> {
    use crate::skills::model::codes;
    let Some(spec) = skill_storage_spec(agent_type) else {
        return Err(skill_page_error(
            AppCommandError::invalid_input(format!(
                "{agent_type} skills are not supported in Settings yet"
            )),
            codes::AGENT_UNSUPPORTED,
            None,
        ));
    };
    validate_skill_id(skill_id).map_err(skill_page_input_error)?;
    let dirs = page_scope_dirs(ctx, agent_type, scope, workspace_path, &spec.global_dirs)
        .map_err(skill_page_input_error)?;
    Ok(match scope {
        AgentSkillScope::Global => SkillPageDirs::with_readers(ctx, agent_type, spec.kind, dirs),
        AgentSkillScope::Project => SkillPageDirs {
            kind: spec.kind,
            shared_with: vec![Vec::new(); dirs.len()],
            read_only: dirs
                .iter()
                .map(|dir| is_read_only_skill_path(agent_type, dir))
                .collect(),
            dirs,
        },
    })
}

fn agent_list(agents: &[AgentType]) -> String {
    agents
        .iter()
        .map(|a| a.as_wire().into_owned())
        .collect::<Vec<_>>()
        .join(",")
}

/// Create or save one of an agent's own skills (the Skills page).
///
/// Under the skills lock. Refused: a skill of the agent CLI itself
/// (`read_only_skill`); a write that would land, through a link, in Codeg's
/// store (`store_link_read_only` — a pack's, Harness's or Custom skill is
/// changed in Codeg, or copied into a Custom skill, never through an agent's
/// link); and, with `create`, an id that anything in the scope's directories
/// or in Codeg's store already uses (`id_taken`). Without `create` (an older
/// client that cannot say which it means) an existing skill is updated, as
/// before. `SKILL.md` is replaced in one step.
#[allow(clippy::too_many_arguments)]
#[codeg_macros::boxed_async]
pub async fn acp_save_agent_skill_core(
    ctx: SkillsCtx,
    emitter: &EventEmitter,
    agent_type: AgentType,
    scope: AgentSkillScope,
    skill_id: String,
    content: String,
    workspace_path: Option<String>,
    layout: Option<AgentSkillLayout>,
    create: bool,
) -> Result<AgentSkillItem, AppCommandError> {
    // Checked now (an unsupported agent, a bad id), and worked out again
    // under the lock.
    skill_page_dirs(&ctx, agent_type, scope, &skill_id, workspace_path.as_deref())?;
    let id = skill_id.clone();
    let target = || {
        skill_page_dirs(
            &ctx.refresh_user_dirs(),
            agent_type,
            scope,
            &id,
            workspace_path.as_deref(),
        )
    };
    acp_save_agent_skill_in(
        &ctx, emitter, agent_type, scope, skill_id, content, &target, layout, create,
    )
    .await
}

/// [`acp_save_agent_skill_core`] into the directories `target` names, with
/// the store, lock and agents of `ctx`.
#[allow(clippy::too_many_arguments)]
pub async fn acp_save_agent_skill_in(
    ctx: &crate::skills::SkillsCtx,
    emitter: &EventEmitter,
    agent_type: AgentType,
    scope: AgentSkillScope,
    skill_id: String,
    content: String,
    target: &SkillPageDirsFn<'_>,
    layout: Option<AgentSkillLayout>,
    create: bool,
) -> Result<AgentSkillItem, AppCommandError> {
    use crate::skills::model::codes;
    let id = validate_skill_id(&skill_id).map_err(skill_page_input_error)?;
    let store = ctx.store.clone();

    let _guard = ctx.lock().await.map_err(AppCommandError::from)?;

    // Who reads which folder, as it is now that no other writer can change
    // anything.
    let target = target()?;
    if target.dirs.is_empty() {
        return Err(skill_page_input_error(AcpError::protocol(
            "no skill directory resolved for this agent",
        )));
    }
    // A new skill goes into the first directory only this agent reads (Cline:
    // `~/.cline/skills`, not the `~/.agents/skills` it reads first), never a
    // folder of the agent CLI's own: never where it would show up for other
    // agents unasked, nor where the agent's CLI keeps its bundled skills.
    let own_dir = target.own_dir().cloned();
    let SkillPageDirs {
        kind,
        dirs,
        shared_with,
        read_only,
    } = target;

    if create {
        let flat = matches!(kind, SkillStorageKind::SkillDirectoryOrMarkdownFile);
        let taken = dirs
            .iter()
            .flat_map(|dir| {
                let mut candidates = vec![dir.join(&id)];
                if flat {
                    candidates.push(dir.join(format!("{id}.md")));
                }
                candidates
            })
            .chain(std::iter::once(store.join(&id)))
            .find(|path| fs::symlink_metadata(path).is_ok());
        if let Some(path) = taken {
            return Err(skill_page_error(
                AppCommandError::already_exists(format!(
                    "a skill named '{id}' already exists at {}",
                    path.display()
                )),
                codes::ID_TAKEN,
                Some(path.to_string_lossy().into_owned()),
            ));
        }
    }

    let existing = locate_existing_skill_across_dirs(&dirs, kind, &id, scope);
    if let Some(ref item) = existing {
        let in_read_only_dir = Path::new(&item.path).parent().is_some_and(|parent| {
            dirs.iter()
                .zip(&read_only)
                .any(|(dir, read_only)| *read_only && dir.as_path() == parent)
        });
        if in_read_only_dir || is_read_only_skill_path(agent_type, Path::new(&item.path)) {
            return Err(skill_page_error(
                AppCommandError::permission_denied(format!(
                    "skill '{id}' is a built-in system skill and cannot be modified"
                )),
                codes::READ_ONLY_SKILL,
                None,
            ));
        }
    }
    let mut skill = if let Some(item) = existing {
        item
    } else {
        let Some(preferred_dir) = own_dir else {
            // Every folder is read by other agents too, or is the CLI's own.
            let mut others: Vec<AgentType> = shared_with.into_iter().flatten().collect();
            others.sort();
            others.dedup();
            return Err(skill_page_error(
                AppCommandError::invalid_input(format!(
                    "{agent_type} has no skill folder of its own to put a new skill in (other agents read {}: {})",
                    dirs[0].display(),
                    agent_list(&others)
                )),
                codes::NO_OWN_DIRECTORY,
                Some(agent_list(&others)),
            ));
        };
        let new_layout = match kind {
            SkillStorageKind::SkillDirectoryOnly => AgentSkillLayout::SkillDirectory,
            SkillStorageKind::SkillDirectoryOrMarkdownFile => {
                layout.unwrap_or(AgentSkillLayout::MarkdownFile)
            }
        };
        let skill_path = match new_layout {
            AgentSkillLayout::SkillDirectory => preferred_dir.join(&id),
            AgentSkillLayout::MarkdownFile => preferred_dir.join(format!("{id}.md")),
        };
        build_skill_item(id.clone(), scope, new_layout, skill_path)
    };

    let skill_path = PathBuf::from(&skill.path);
    let content_path = skill_content_path(skill.layout, &skill_path);
    // Through a link into Codeg's store, the write would change Codeg's copy
    // for every agent linked to it.
    if crate::skills::fsio::resolves_into(&content_path, &store) {
        return Err(skill_page_error(
            AppCommandError::permission_denied(format!(
                "'{id}' is Codeg's skill, linked here from its skill store; change it in Codeg, or copy it into a Custom skill"
            )),
            codes::STORE_LINK_READ_ONLY,
            Some(content_path.to_string_lossy().into_owned()),
        ));
    }

    let io_failure = |what: &str, err: std::io::Error| {
        skill_page_error(
            AppCommandError::io_error(format!("{what}: {err}")),
            codes::IO_ERROR,
            Some(err.to_string()),
        )
    };
    if skill.layout == AgentSkillLayout::SkillDirectory {
        fs::create_dir_all(&skill_path)
            .map_err(|e| io_failure("failed to create skill directory", e))?;
    } else if let Some(parent) = content_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| io_failure("failed to create skill parent directory", e))?;
    }

    crate::skills::fsio::write_content_atomic(&content_path, content.as_bytes())
        .map_err(|e| io_failure("failed to write skill content", e))?;

    skill.description = read_skill_description(&content_path);
    crate::skills::world::annotate_items(&store, std::slice::from_mut(&mut skill));
    crate::skills::announce(
        emitter,
        [crate::skills::model::ChangedKind::AgentSkills],
        skill_page_readers(ctx, &skill_path, agent_type),
    );
    Ok(skill)
}

/// [`acp_save_agent_skill_core`] with the older arguments (an update when the
/// skill exists), announcing nothing — what this module's tests call.
#[cfg(test)]
pub async fn acp_save_agent_skill(
    agent_type: AgentType,
    scope: AgentSkillScope,
    skill_id: String,
    content: String,
    workspace_path: Option<String>,
    layout: Option<AgentSkillLayout>,
) -> Result<AgentSkillItem, AcpError> {
    acp_save_agent_skill_core(
        SkillsCtx::user(),
        &EventEmitter::Noop,
        agent_type,
        scope,
        skill_id,
        content,
        workspace_path,
        layout,
        false,
    )
    .await
    .map_err(|e| AcpError::protocol(e.message))
}

/// What deleting one of an agent's skills does — or, with `preflight`,
/// would do (snake_case on the wire).
#[derive(Debug, Clone, Serialize)]
pub struct SkillPageDeleteResult {
    /// The entry was deleted (`false` for a preflight).
    pub deleted: bool,
    /// The entry: a folder, a flat `.md`, a link or a broken link.
    pub path: String,
    /// `folder` | `file` | `link` | `broken_link`.
    pub kind: &'static str,
    /// The OTHER agents that read the directory it is in, and lose it too.
    pub shared_with: Vec<AgentType>,
    /// Present iff `shared_with` is not empty: the acknowledgement of exactly
    /// these effects, to send back with the real delete.
    pub ack: Option<String>,
}

/// How a Skills page delete is confirmed: the same discipline as
/// `skills_apply_links` — a delete in a directory other agents read needs the
/// `ack` its preflight returned.
#[derive(Debug, Clone, Default)]
pub struct SkillPageDeleteConfirm {
    pub preflight: bool,
    pub ack: Option<String>,
}

/// Delete one of an agent's skills (the Skills page), under the skills lock.
/// An entry that is a link — Codeg's or not — loses only the link; a broken
/// link under the name can be deleted too. A skill of the agent CLI itself is
/// refused (`read_only_skill`). In a directory other agents read, every one
/// of them loses it: the real delete then needs the `ack` of a preflight
/// (`acknowledgement_required`, or `effects_changed` when the effects are no
/// longer those acknowledged; `i18n_params.detail` = those agents).
#[codeg_macros::boxed_async]
pub async fn acp_delete_agent_skill_core(
    ctx: SkillsCtx,
    emitter: &EventEmitter,
    agent_type: AgentType,
    scope: AgentSkillScope,
    skill_id: String,
    workspace_path: Option<String>,
    confirm: SkillPageDeleteConfirm,
) -> Result<SkillPageDeleteResult, AppCommandError> {
    // Checked now, and worked out again under the lock.
    skill_page_dirs(&ctx, agent_type, scope, &skill_id, workspace_path.as_deref())?;
    let id = skill_id.clone();
    let target = || {
        skill_page_dirs(
            &ctx.refresh_user_dirs(),
            agent_type,
            scope,
            &id,
            workspace_path.as_deref(),
        )
    };
    acp_delete_agent_skill_in(&ctx, emitter, agent_type, scope, skill_id, &target, confirm).await
}

/// [`acp_delete_agent_skill_core`] in the directories `target` names, with
/// the store, lock and agents of `ctx`.
pub async fn acp_delete_agent_skill_in(
    ctx: &crate::skills::SkillsCtx,
    emitter: &EventEmitter,
    agent_type: AgentType,
    scope: AgentSkillScope,
    skill_id: String,
    target: &SkillPageDirsFn<'_>,
    confirm: SkillPageDeleteConfirm,
) -> Result<SkillPageDeleteResult, AppCommandError> {
    use crate::skills::model::codes;
    let id = validate_skill_id(&skill_id).map_err(skill_page_input_error)?;

    // A preflight reads; the real delete holds the lock from here on.
    let _guard = if confirm.preflight {
        None
    } else {
        Some(ctx.lock().await.map_err(AppCommandError::from)?)
    };
    // Who reads the folder, as it is now: the `ack` is checked against the
    // agents that lose the skill at the moment it goes, not those of when
    // the request came in (another agent may have started reading the
    // folder while this one waited for the lock).
    let target = target()?;

    let skill_path = match locate_existing_skill_across_dirs(&target.dirs, target.kind, &id, scope)
    {
        Some(skill) => PathBuf::from(skill.path),
        None => target
            .dirs
            .iter()
            .map(|dir| dir.join(&id))
            .find(|path| {
                fs::symlink_metadata(path)
                    .map(|meta| meta.file_type().is_symlink())
                    .unwrap_or(false)
            })
            .ok_or_else(|| {
                skill_page_error(
                    AppCommandError::not_found(format!("skill not found: {id}")),
                    codes::NOT_FOUND,
                    None,
                )
            })?,
    };
    if is_read_only_skill_path(agent_type, &skill_path) {
        return Err(skill_page_error(
            AppCommandError::permission_denied(format!(
                "skill '{id}' is a built-in system skill and cannot be deleted"
            )),
            codes::READ_ONLY_SKILL,
            None,
        ));
    }
    // A Harness plugin's member skill changes only with the plugin.
    if let Some(plugin) = crate::skills::owned::plugin_of_entry(ctx, &skill_path) {
        return Err(skill_page_error(
            AppCommandError::permission_denied(format!(
                "'{id}' is the Harness plugin {plugin}'s skill; it changes only with the plugin"
            )),
            codes::PLUGIN_OWNED,
            Some(plugin),
        ));
    }
    let kind = match crate::skills::link::inspect(&skill_path) {
        crate::skills::link::RawEntry::Link { resolved: None, .. } => "broken_link",
        crate::skills::link::RawEntry::Link { .. } => "link",
        crate::skills::link::RawEntry::Dir => "folder",
        _ => "file",
    };
    let mut others = target.others_reading(&skill_path);
    others.sort();
    others.dedup();
    let token = (!others.is_empty()).then(|| {
        crate::commands::mcp_engine::fsio::sha256_hex(
            format!(
                "skills-page-delete/1\n{}\n{}\n{kind}\n{}",
                agent_type.as_wire(),
                skill_path.to_string_lossy(),
                agent_list(&others)
            )
            .as_bytes(),
        )
    });
    let mut result = SkillPageDeleteResult {
        deleted: false,
        path: skill_path.to_string_lossy().into_owned(),
        kind,
        shared_with: others.clone(),
        ack: token.clone(),
    };
    if confirm.preflight {
        return Ok(result);
    }
    if let Some(token) = &token {
        if confirm.ack.as_deref() != Some(token.as_str()) {
            let code = if confirm.ack.is_some() {
                codes::EFFECTS_CHANGED
            } else {
                codes::ACKNOWLEDGEMENT_REQUIRED
            };
            return Err(skill_page_error(
                AppCommandError::invalid_input(format!(
                    "{} is in a folder {} also read: deleting it deletes it for them too. Preflight the delete and send back its ack",
                    skill_path.display(),
                    agent_list(&others)
                )),
                code,
                Some(agent_list(&others)),
            ));
        }
    }
    let readers = skill_page_readers(ctx, &skill_path, agent_type);
    remove_skill_entry(&skill_path).map_err(|e| {
        skill_page_error(
            AppCommandError::io_error(format!("failed to delete skill entry: {e}")),
            codes::REMOVE_FAILED,
            Some(e.to_string()),
        )
    })?;
    // Codeg's link or copy: off the record too.
    let mut record = crate::skills::record::LinkRecord::load(&ctx.store);
    let codeg = record.remove(&skill_path).is_some();
    if codeg {
        if let Err(err) = record.save(&ctx.store) {
            tracing::warn!(
                target: "codeg_lib::commands::acp",
                "[Skills] could not update the link record: {err}"
            );
        }
    }
    let mut kinds = vec![crate::skills::model::ChangedKind::AgentSkills];
    if codeg {
        kinds.push(crate::skills::model::ChangedKind::Links);
    }
    crate::skills::announce(emitter, kinds, readers);
    result.deleted = true;
    Ok(result)
}

/// [`acp_delete_agent_skill_core`] announcing nothing — what this module's
/// tests call.
#[cfg(test)]
pub async fn acp_delete_agent_skill(
    agent_type: AgentType,
    scope: AgentSkillScope,
    skill_id: String,
    workspace_path: Option<String>,
) -> Result<(), AcpError> {
    acp_delete_agent_skill_core(
        SkillsCtx::user(),
        &EventEmitter::Noop,
        agent_type,
        scope,
        skill_id,
        workspace_path,
        SkillPageDeleteConfirm::default(),
    )
    .await
    .map(|_| ())
    .map_err(|e| AcpError::protocol(e.message))
}

/// The Skills page's three commands as the desktop registers them. The
/// shared functions above take no app handle; these add what the page can
/// pass beside the older arguments (`include_broken`, `create`) and announce
/// `skills://changed`.
#[cfg(feature = "tauri-runtime")]
pub mod skill_page {
    use super::*;

    #[tauri::command]
    pub async fn acp_list_agent_skills(
        agent_type: AgentType,
        workspace_path: Option<String>,
        include_broken: Option<bool>,
        db: State<'_, AppDatabase>,
    ) -> Result<AgentSkillsListResult, AcpError> {
        super::acp_list_agent_skills_with(
            &db,
            agent_type,
            workspace_path,
            include_broken.unwrap_or(false),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    #[tauri::command]
    pub async fn acp_save_agent_skill(
        agent_type: AgentType,
        scope: AgentSkillScope,
        skill_id: String,
        content: String,
        workspace_path: Option<String>,
        layout: Option<AgentSkillLayout>,
        create: Option<bool>,
        app: tauri::AppHandle,
        db: State<'_, AppDatabase>,
    ) -> Result<AgentSkillItem, AppCommandError> {
        super::acp_save_agent_skill_core(
            SkillsCtx::user_for_db(&db).await?,
            &EventEmitter::from_app(&app),
            agent_type,
            scope,
            skill_id,
            content,
            workspace_path,
            layout,
            create.unwrap_or(false),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    #[tauri::command]
    pub async fn acp_delete_agent_skill(
        agent_type: AgentType,
        scope: AgentSkillScope,
        skill_id: String,
        workspace_path: Option<String>,
        preflight: Option<bool>,
        ack: Option<String>,
        app: tauri::AppHandle,
        db: State<'_, AppDatabase>,
    ) -> Result<SkillPageDeleteResult, AppCommandError> {
        super::acp_delete_agent_skill_core(
            SkillsCtx::user_for_db(&db).await?,
            &EventEmitter::from_app(&app),
            agent_type,
            scope,
            skill_id,
            workspace_path,
            SkillPageDeleteConfirm {
                preflight: preflight.unwrap_or(false),
                ack,
            },
        )
        .await
    }
}

#[cfg(test)]
mod opencode_skills_tests {
    use super::*;

    fn write_skill(root: &Path, id: &str, body: &str) {
        fs::create_dir_all(root.join(id)).unwrap();
        fs::write(root.join(id).join("SKILL.md"), body).unwrap();
    }

    /// Project skills: bundles and flat `<id>.md` files from every directory
    /// OpenCode reads, and new skills as bundles in `.opencode/skills`.
    #[tokio::test]
    async fn opencode_project_skills_take_bundles_and_flat_files_from_each_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("repo");
        let config = tmp.path().join("config");
        // A home of the test's own too: a save consults Codeg's skill store.
        let home = tmp.path().join("home");
        temp_env::async_with_vars(
            [
                ("OPENCODE_CONFIG_DIR", Some(config.as_path())),
                ("HOME", Some(home.as_path())),
                ("USERPROFILE", Some(home.as_path())),
            ],
            async {
            write_skill(&workspace.join(".opencode/skills"), "bundle", "a bundle");
            fs::create_dir_all(workspace.join(".opencode/skill")).unwrap();
            fs::write(workspace.join(".opencode/skill/flat.md"), "a flat file").unwrap();
            write_skill(&workspace.join(".agents/skills"), "shared", "shared");
            let ws = workspace.to_string_lossy().into_owned();

            let dirs = scoped_skill_dirs(AgentType::OpenCode, AgentSkillScope::Project, Some(&ws))
                .unwrap();
            assert_eq!(
                dirs,
                vec![
                    workspace.join(".opencode/skills"),
                    workspace.join(".opencode/skill"),
                    workspace.join(".agents/skills"),
                ]
            );
            let kind = SkillStorageKind::SkillDirectoryOrMarkdownFile;
            let mut found: Vec<(String, AgentSkillLayout)> = dirs
                .iter()
                .flat_map(|dir| list_skills_from_dir(AgentSkillScope::Project, dir, kind).unwrap())
                .map(|skill| (skill.id, skill.layout))
                .collect();
            found.sort_by(|a, b| a.0.cmp(&b.0));
            assert_eq!(
                found,
                vec![
                    ("bundle".to_string(), AgentSkillLayout::SkillDirectory),
                    ("flat".to_string(), AgentSkillLayout::MarkdownFile),
                    ("shared".to_string(), AgentSkillLayout::SkillDirectory),
                ]
            );

            let saved = acp_save_agent_skill(
                AgentType::OpenCode,
                AgentSkillScope::Project,
                "new-skill".into(),
                "---\nname: new-skill\ndescription: Test\n---\nbody".into(),
                Some(ws.clone()),
                Some(AgentSkillLayout::SkillDirectory),
            )
            .await
            .unwrap();
            assert_eq!(
                Path::new(&saved.path),
                workspace.join(".opencode/skills/new-skill")
            );
            assert!(workspace
                .join(".opencode/skills/new-skill/SKILL.md")
                .is_file());

            // A flat skill is found where it lives and edited in place.
            let edited = acp_save_agent_skill(
                AgentType::OpenCode,
                AgentSkillScope::Project,
                "flat".into(),
                "edited".into(),
                Some(ws),
                None,
            )
            .await
            .unwrap();
            assert_eq!(edited.layout, AgentSkillLayout::MarkdownFile);
            assert_eq!(
                fs::read_to_string(workspace.join(".opencode/skill/flat.md")).unwrap(),
                "edited"
            );
            assert!(
                !config.exists(),
                "project skills never touch the config dir"
            );
        })
        .await;
    }
}

#[cfg(test)]
mod zcode_skills_tests {
    use super::*;

    use crate::commands::acp::CHILD_HOME_KEY;

    fn write_skill(root: &Path, id: &str, body: &str) {
        fs::create_dir_all(root.join(id)).unwrap();
        fs::write(root.join(id).join("SKILL.md"), body).unwrap();
    }

    #[tokio::test]
    async fn zcode_skills_page_follows_saved_home_for_reads_and_writes() {
        use crate::commands::custom_skills::{custom_create_skill_in, custom_delete_skills_core};
        use crate::skills::commands::skills_apply_links_in;
        use crate::skills::model::{SkillAction, SkillOp, SkillsApplyRequest};

        let tmp = tempfile::tempdir().unwrap();
        let inherited = tmp.path().join("Codeg Home");
        let selected = tmp.path().join("ZCode Home Override");
        let other = tmp.path().join("Ignored home");
        let native = selected.join(".zcode").join("skills");
        let shared = selected.join(".agents").join("skills");
        write_skill(
            &inherited.join(".zcode/skills"),
            "inherited-only",
            "outside",
        );
        write_skill(&native, "duplicate", "native");
        write_skill(&shared, "duplicate", "shared");
        write_skill(&shared, "shared-only", "shared only");

        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        agent_setting_service::ensure_defaults(
            &db.conn,
            &[agent_setting_service::AgentDefaultInput {
                agent_type: AgentType::ZCode,
                registry_id: "codeg-zcode-acp".into(),
                default_sort_order: 0,
            }],
        )
        .await
        .unwrap();
        let other_home_key = if cfg!(windows) { "HOME" } else { "USERPROFILE" };
        let env = serde_json::json!({
            (CHILD_HOME_KEY): selected,
            (other_home_key): other,
            "ZCODE_HOME": other,
        });
        agent_setting_service::update_preferences(
            &db.conn,
            AgentType::ZCode,
            true,
            Some(env.to_string()),
        )
        .await
        .unwrap();

        temp_env::async_with_vars([(CHILD_HOME_KEY, Some(inherited.as_path()))], async {
            let listed = acp_list_agent_skills_with(&db, AgentType::ZCode, None, true)
                .await
                .unwrap();
            assert_eq!(
                listed
                    .locations
                    .iter()
                    .map(|entry| PathBuf::from(&entry.path))
                    .collect::<Vec<_>>(),
                vec![native.clone(), shared.clone()],
            );
            assert_eq!(
                listed
                    .skills
                    .iter()
                    .map(|skill| skill.id.as_str())
                    .collect::<Vec<_>>(),
                ["duplicate", "shared-only"],
            );
            let content = acp_read_agent_skill_core(
                &db,
                AgentType::ZCode,
                AgentSkillScope::Global,
                "duplicate".into(),
                None,
            )
            .await
            .unwrap();
            assert_eq!(content.content, "native");

            let ctx = SkillsCtx::user_for_db(&db).await.unwrap();
            assert_eq!(
                ctx.agent(AgentType::ZCode).unwrap().dirs,
                vec![native.clone(), shared.clone()]
            );
            let ctx = SkillsCtx::new(
                tmp.path().join("store"),
                tmp.path().join("skills.lock"),
                ctx.agents,
                ctx.linker,
            );
            let saved = acp_save_agent_skill_core(
                ctx.clone(),
                &EventEmitter::Noop,
                AgentType::ZCode,
                AgentSkillScope::Global,
                "new-skill".into(),
                "new body".into(),
                None,
                None,
                true,
            )
            .await
            .unwrap();
            assert_eq!(Path::new(&saved.path), native.join("new-skill"));
            assert!(!inherited.join(".zcode/skills/new-skill").exists());
            let runtime = acp_list_agent_runtime_skills_core(AgentType::ZCode, None, &db)
                .await
                .unwrap();
            assert!(runtime.skills.iter().any(|skill| skill.id == "new-skill"));

            let deleted = acp_delete_agent_skill_core(
                ctx.clone(),
                &EventEmitter::Noop,
                AgentType::ZCode,
                AgentSkillScope::Global,
                "new-skill".into(),
                None,
                SkillPageDeleteConfirm::default(),
            )
            .await
            .unwrap();
            assert!(deleted.deleted);
            assert!(!native.join("new-skill").exists());
            assert_eq!(
                fs::read_to_string(inherited.join(".zcode/skills/inherited-only/SKILL.md"))
                    .unwrap(),
                "outside"
            );

            let linked_id = "linked-skill";
            custom_create_skill_in(
                ctx.clone(),
                &EventEmitter::Noop,
                linked_id.into(),
                "---\nname: Linked\n---\nbody\n".into(),
            )
            .await
            .unwrap();
            let enabled = skills_apply_links_in(
                ctx.clone(),
                &EventEmitter::Noop,
                SkillsApplyRequest {
                    ops: vec![SkillOp {
                        skill: linked_id.into(),
                        agent: AgentType::ZCode,
                        action: SkillAction::Enable,
                        ack: None,
                        replace_modified: false,
                    }],
                    preflight: false,
                },
            )
            .await
            .unwrap();
            assert!(enabled.ok, "{enabled:?}");
            let linked = native.join(linked_id);
            assert!(linked.join("SKILL.md").is_file());
            let deleted = custom_delete_skills_core(ctx, &EventEmitter::Noop, vec![linked_id.into()])
                .await
                .unwrap();
            assert!(deleted[0].ok, "{deleted:?}");
            assert!(fs::symlink_metadata(linked).is_err());

            agent_setting_service::update_preferences(&db.conn, AgentType::ZCode, true, None)
                .await
                .unwrap();
            let inherited_ctx = SkillsCtx::user_for_db(&db).await.unwrap();
            assert_eq!(
                inherited_ctx.agent(AgentType::ZCode).unwrap().dirs[0],
                inherited.join(".zcode/skills")
            );
        })
        .await;
    }

    #[tokio::test]
    async fn zcode_skills_manage_directory_bundles_in_native_then_shared_order() {
        let tmp = tempfile::tempdir().unwrap();
        let native = tmp.path().join(".zcode");
        let relocated = tmp.path().join("relocated");
        temp_env::async_with_vars(
            [
                (CHILD_HOME_KEY, Some(tmp.path())),
                ("ZCODE_HOME", Some(relocated.as_path())),
            ],
            async {
                let shared = tmp.path().join(".agents/skills");
                let native_skills = native.join("skills");
                write_skill(&native_skills, "duplicate", "native");
                write_skill(&shared, "duplicate", "shared");
                write_skill(&shared, "shared-only", "shared only");
                write_skill(&relocated.join("skills"), "relocated-only", "menu only");
                fs::write(native_skills.join("flat.md"), "not a directory bundle").unwrap();
                fs::create_dir_all(native.join("cli")).unwrap();
                let config = r#"{"skills":{"disabled":{"enable":false}},"other":"preserve"}"#;
                fs::write(native.join("cli/config.json"), config).unwrap();
                let plugin = native.join("cli/plugins/cache/market/plugin/1.0.0/skills");
                write_skill(&plugin, "plugin-owned", "plugin bytes");

                let listed = acp_list_agent_skills(AgentType::ZCode, None).await.unwrap();
                assert!(listed.supported);
                assert_eq!(listed.locations[0].path, native_skills.to_string_lossy());
                let mut ids: Vec<_> = listed.skills.iter().map(|s| s.id.as_str()).collect();
                ids.sort_unstable();
                assert_eq!(
                    ids,
                    vec!["duplicate", "shared-only"],
                    "flat files, plugin caches and $ZCODE_HOME/skills stay out"
                );
                let duplicate = listed.skills.iter().find(|s| s.id == "duplicate").unwrap();
                assert_eq!(Path::new(&duplicate.path), native_skills.join("duplicate"));

                let saved = acp_save_agent_skill(
                    AgentType::ZCode,
                    AgentSkillScope::Global,
                    "new-skill".into(),
                    "---\nname: new-skill\ndescription: Test\n---\nbody".into(),
                    None,
                    Some(AgentSkillLayout::MarkdownFile),
                )
                .await
                .unwrap();
                assert_eq!(saved.layout, AgentSkillLayout::SkillDirectory);
                assert_eq!(Path::new(&saved.path), native_skills.join("new-skill"));
                assert!(native_skills.join("new-skill/SKILL.md").is_file());
                assert!(
                    !shared.join("new-skill").exists(),
                    "installs use the native store"
                );
                assert!(
                    !relocated.join("skills/new-skill").exists(),
                    "installs never follow ZCODE_HOME"
                );
                let read = read_agent_skill_in(
                    &SkillsCtx::user(),
                    AgentType::ZCode,
                    AgentSkillScope::Global,
                    "new-skill".into(),
                    None,
                )
                .await
                .unwrap();
                assert!(read.content.ends_with("body"));
                acp_save_agent_skill(
                    AgentType::ZCode,
                    AgentSkillScope::Global,
                    "new-skill".into(),
                    "edited".into(),
                    None,
                    None,
                )
                .await
                .unwrap();
                assert_eq!(
                    fs::read_to_string(native_skills.join("new-skill/SKILL.md")).unwrap(),
                    "edited"
                );
                acp_delete_agent_skill(
                    AgentType::ZCode,
                    AgentSkillScope::Global,
                    "new-skill".into(),
                    None,
                )
                .await
                .unwrap();
                assert!(!native_skills.join("new-skill").exists());
                assert_eq!(
                    fs::read_to_string(shared.join("duplicate/SKILL.md")).unwrap(),
                    "shared"
                );
                assert_eq!(
                    fs::read_to_string(native.join("cli/config.json")).unwrap(),
                    config
                );
                assert_eq!(
                    fs::read_to_string(plugin.join("plugin-owned/SKILL.md")).unwrap(),
                    "plugin bytes"
                );
            },
        )
        .await;
    }

    #[tokio::test]
    async fn zcode_native_skill_crud_does_not_rewrite_cli_policy() {
        let tmp = tempfile::tempdir().unwrap();
        let native = tmp.path().join(".zcode");
        fs::create_dir_all(native.join("cli")).unwrap();
        let config = r#"{"skills":{"keep-disabled":{"enable":false}}}"#;
        fs::write(native.join("cli/config.json"), config).unwrap();
        temp_env::async_with_vars([(CHILD_HOME_KEY, Some(tmp.path()))], async {
            let id = "codeg-zcode-crud-fixture";
            // An existing bundle is saved in place, whatever layout is asked for.
            write_skill(&native.join("skills"), id, "before");
            let skill = acp_save_agent_skill(
                AgentType::ZCode,
                AgentSkillScope::Global,
                id.into(),
                "body".into(),
                None,
                Some(AgentSkillLayout::MarkdownFile),
            )
            .await
            .unwrap();
            assert_eq!(skill.layout, AgentSkillLayout::SkillDirectory);
            assert_eq!(Path::new(&skill.path), native.join("skills").join(id));
            let listed = acp_list_agent_skills(AgentType::ZCode, None).await.unwrap();
            assert!(listed.skills.iter().any(|s| s.id == id));
            let content = read_agent_skill_in(
                &SkillsCtx::user(),
                AgentType::ZCode,
                AgentSkillScope::Global,
                id.into(),
                None,
            )
            .await
            .unwrap();
            assert_eq!(content.content, "body");
            acp_save_agent_skill(
                AgentType::ZCode,
                AgentSkillScope::Global,
                id.into(),
                "edited".into(),
                None,
                None,
            )
            .await
            .unwrap();
            assert_eq!(
                fs::read_to_string(native.join("skills").join(id).join("SKILL.md")).unwrap(),
                "edited"
            );
            acp_delete_agent_skill(AgentType::ZCode, AgentSkillScope::Global, id.into(), None)
                .await
                .unwrap();
            assert!(!native.join("skills").join(id).exists());
            assert_eq!(
                fs::read_to_string(native.join("cli/config.json")).unwrap(),
                config
            );
        })
        .await;
    }

    /// Project skills are created in the session cwd's `.zcode/skills`, never
    /// at the Git root. A skill only in `.agents/skills` is edited where it is,
    /// and with a copy in each folder the `.zcode` one, which the runtime
    /// loads, is the one listed and edited.
    #[tokio::test]
    async fn zcode_project_skills_live_in_the_session_cwd_with_the_runtimes_precedence() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("repo/nested");
        let native = workspace.join(".zcode/skills");
        let shared = workspace.join(".agents/skills");
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir_all(tmp.path().join("repo/.git")).unwrap();
        write_skill(&shared, "shared-only", "shared");
        write_skill(&native, "both", "native copy");
        write_skill(&shared, "both", "shared copy");
        temp_env::async_with_vars([(CHILD_HOME_KEY, Some(tmp.path().join("home")))], async {
            let workspace_arg = Some(workspace.to_string_lossy().into_owned());
            let save = |id: &'static str, body: &'static str| {
                acp_save_agent_skill(
                    AgentType::ZCode,
                    AgentSkillScope::Project,
                    id.into(),
                    body.into(),
                    workspace_arg.clone(),
                    None,
                )
            };
            let saved = save("project-test", "project").await.unwrap();
            assert_eq!(Path::new(&saved.path), native.join("project-test"));
            assert!(!tmp.path().join("repo/.zcode/skills/project-test").exists());
            assert!(!shared.join("project-test").exists());

            let listed = acp_list_agent_skills(AgentType::ZCode, workspace_arg.clone())
                .await
                .unwrap();
            let project_path = |id: &str| {
                listed
                    .skills
                    .iter()
                    .find(|s| s.scope == AgentSkillScope::Project && s.id == id)
                    .map(|s| PathBuf::from(&s.path))
            };
            assert_eq!(
                project_path("project-test"),
                Some(native.join("project-test"))
            );
            assert_eq!(
                project_path("shared-only"),
                Some(shared.join("shared-only"))
            );
            assert_eq!(project_path("both"), Some(native.join("both")));

            save("shared-only", "edited shared").await.unwrap();
            assert_eq!(
                fs::read_to_string(shared.join("shared-only/SKILL.md")).unwrap(),
                "edited shared"
            );
            assert!(!native.join("shared-only").exists());
            save("both", "edited native").await.unwrap();
            assert_eq!(
                fs::read_to_string(native.join("both/SKILL.md")).unwrap(),
                "edited native"
            );
            assert_eq!(
                fs::read_to_string(shared.join("both/SKILL.md")).unwrap(),
                "shared copy"
            );

            assert!(acp_save_agent_skill(
                AgentType::ZCode,
                AgentSkillScope::Project,
                "bad".into(),
                "body".into(),
                None,
                None,
            )
            .await
            .is_err());
            assert!(acp_save_agent_skill(
                AgentType::ZCode,
                AgentSkillScope::Global,
                "../escape".into(),
                "body".into(),
                None,
                None,
            )
            .await
            .is_err());
            acp_delete_agent_skill(
                AgentType::ZCode,
                AgentSkillScope::Project,
                "project-test".into(),
                workspace_arg,
            )
            .await
            .unwrap();
            assert!(!native.join("project-test").exists());
        })
        .await;
    }

    /// The runtime scans `.zcode/skills` then `.agents/skills` in every folder
    /// from the cwd up to the nearest `.git`, nearest first, and in the cwd
    /// alone without one. A parent folder's skill is listed and edited where
    /// it is, an id lists its nearest copy, and new skills still go to the cwd.
    #[tokio::test]
    async fn zcode_project_skills_reach_every_folder_up_to_the_git_root() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let pkg = repo.join("pkg");
        let workspace = pkg.join("app");
        fs::create_dir_all(&workspace).unwrap();
        // A linked worktree's `.git` is a file, which the runtime's `stat`
        // accepts too.
        fs::write(repo.join(".git"), "gitdir: /elsewhere\n").unwrap();
        write_skill(&tmp.path().join(".zcode/skills"), "above-root", "outside");
        write_skill(&repo.join(".agents/skills"), "root-shared", "root");
        write_skill(&repo.join(".zcode/skills"), "near", "root copy");
        write_skill(&pkg.join(".zcode/skills"), "level", "pkg native");
        write_skill(&pkg.join(".agents/skills"), "level", "pkg shared");
        write_skill(&pkg.join(".agents/skills"), "near", "pkg copy");
        write_skill(&workspace.join(".agents/skills"), "near", "cwd copy");
        temp_env::async_with_vars([(CHILD_HOME_KEY, Some(tmp.path().join("home")))], async {
            let workspace_arg = Some(workspace.to_string_lossy().into_owned());
            let expected: Vec<PathBuf> = [&workspace, &pkg, &repo]
                .iter()
                .flat_map(|base| [base.join(".zcode/skills"), base.join(".agents/skills")])
                .collect();
            let dirs = scoped_skill_dirs(
                AgentType::ZCode,
                AgentSkillScope::Project,
                workspace_arg.as_deref(),
            )
            .unwrap();
            assert_eq!(dirs, expected);

            let listed = acp_list_agent_skills(AgentType::ZCode, workspace_arg.clone())
                .await
                .unwrap();
            let locations: Vec<PathBuf> = listed
                .locations
                .iter()
                .filter(|l| l.scope == AgentSkillScope::Project)
                .map(|l| PathBuf::from(&l.path))
                .collect();
            assert_eq!(locations, expected);
            let project: BTreeMap<&str, PathBuf> = listed
                .skills
                .iter()
                .filter(|s| s.scope == AgentSkillScope::Project)
                .map(|s| (s.id.as_str(), PathBuf::from(&s.path)))
                .collect();
            assert_eq!(
                project,
                BTreeMap::from([
                    ("level", pkg.join(".zcode/skills/level")),
                    ("near", workspace.join(".agents/skills/near")),
                    ("root-shared", repo.join(".agents/skills/root-shared")),
                ]),
                "nearest folder first, `.zcode` before `.agents`, nothing above the repo"
            );

            let save = |id: &'static str, body: &'static str| {
                acp_save_agent_skill(
                    AgentType::ZCode,
                    AgentSkillScope::Project,
                    id.into(),
                    body.into(),
                    workspace_arg.clone(),
                    None,
                )
            };
            save("root-shared", "edited").await.unwrap();
            assert_eq!(
                fs::read_to_string(repo.join(".agents/skills/root-shared/SKILL.md")).unwrap(),
                "edited"
            );
            assert!(!workspace.join(".zcode/skills/root-shared").exists());
            let created = save("fresh", "new").await.unwrap();
            assert_eq!(
                Path::new(&created.path),
                workspace.join(".zcode/skills/fresh")
            );

            // Deleting the copy in use uncovers the next one, as in the runtime.
            acp_delete_agent_skill(
                AgentType::ZCode,
                AgentSkillScope::Project,
                "level".into(),
                workspace_arg.clone(),
            )
            .await
            .unwrap();
            assert!(!pkg.join(".zcode/skills/level").exists());
            let read = read_agent_skill_in(
                &SkillsCtx::user(),
                AgentType::ZCode,
                AgentSkillScope::Project,
                "level".into(),
                workspace_arg.clone(),
            )
            .await
            .unwrap();
            assert_eq!(
                Path::new(&read.skill.path),
                pkg.join(".agents/skills/level")
            );
            assert_eq!(read.content, "pkg shared");

            let bare = tmp.path().join("bare/ws");
            fs::create_dir_all(&bare).unwrap();
            write_skill(&tmp.path().join("bare/.zcode/skills"), "parent", "no repo");
            let dirs = scoped_skill_dirs(AgentType::ZCode, AgentSkillScope::Project, bare.to_str())
                .unwrap();
            assert_eq!(
                dirs,
                vec![bare.join(".zcode/skills"), bare.join(".agents/skills")],
                "without a `.git` above, only the cwd counts"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn zcode_has_authoritative_rows_in_every_bundled_skill_matrix() {
        let tmp = tempfile::tempdir().unwrap();
        temp_env::async_with_vars([(CHILD_HOME_KEY, Some(tmp.path()))], async {
            let rows = crate::commands::experts::experts_list_all_install_statuses()
                .await
                .unwrap();
            assert!(rows.iter().any(|r| r.agent_type == AgentType::ZCode));
            let rows = crate::commands::science::science_list_all_install_statuses()
                .await
                .unwrap();
            assert!(rows.iter().any(|r| r.agent_type == AgentType::ZCode));
            let rows = crate::commands::office_tools::officecli_skill_list_all_install_statuses()
                .await
                .unwrap();
            assert!(rows.iter().any(|r| r.agent_type == AgentType::ZCode));
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deepseek_project_skills_hang_off_the_git_root() {
        // `dsh-skill-filesystem` resolves project roots by walking up to the
        // nearest `.git`, so opening a package subdirectory must still target
        // the repo root — otherwise codeg writes a skill the agent never scans.
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let nested = repo.join("packages").join("app");
        std::fs::create_dir_all(&nested).expect("create nested");
        // A linked worktree records `.git` as a FILE, which upstream's
        // `pathExists` accepts — so must this.
        std::fs::write(repo.join(".git"), "gitdir: /elsewhere\n").expect("write .git file");

        let dirs = scoped_skill_dirs(
            AgentType::DeepSeek,
            AgentSkillScope::Project,
            Some(nested.to_str().expect("utf-8 path")),
        )
        .expect("project dirs");
        assert_eq!(
            dirs,
            vec![repo.join(".dsh/skills"), repo.join(".agents/skills")]
        );

        // No `.git` anywhere above ⇒ fall back to the workspace itself.
        let bare = tmp.path().join("bare");
        std::fs::create_dir_all(&bare).expect("create bare");
        let fallback = scoped_skill_dirs(
            AgentType::DeepSeek,
            AgentSkillScope::Project,
            Some(bare.to_str().expect("utf-8 path")),
        )
        .expect("fallback dirs");
        assert_eq!(fallback[0], bare.join(".dsh/skills"));

        // Every other agent keeps the plain workspace-relative layout.
        let codex = scoped_skill_dirs(
            AgentType::Codex,
            AgentSkillScope::Project,
            Some(nested.to_str().expect("utf-8 path")),
        )
        .expect("codex dirs");
        assert_eq!(codex[0], nested.join(".codex/skills"));

        // ...and the LIST path must resolve the same base as the WRITE path:
        // a skill saved from the nested workspace lands at the repo root, so
        // listing the workspace directly would show it as missing.
        let saved = repo.join(".dsh/skills").join("demo");
        std::fs::create_dir_all(&saved).expect("create skill dir");
        std::fs::write(saved.join("SKILL.md"), "---\nname: demo\n---\nbody\n")
            .expect("write SKILL.md");
        // Under a home of the test's own: the listing also reads Codeg's skill
        // store (who owns each skill), which must not be the real one.
        let home = tmp.path().join("home");
        let listed = temp_env::with_vars(
            [
                ("HOME", Some(home.as_os_str())),
                ("USERPROFILE", Some(home.as_os_str())),
                ("DSH_HOME", None),
                ("DSH_AGENTS_HOME", None),
            ],
            || {
                tokio::runtime::Runtime::new()
                    .expect("runtime")
                    .block_on(acp_list_agent_skills(
                        AgentType::DeepSeek,
                        Some(nested.to_string_lossy().to_string()),
                    ))
            },
        )
        .expect("list skills");
        assert!(
            listed.skills.iter().any(|s| s.id == "demo"),
            "skill saved at the git root must be listed from a nested workspace: {:?}",
            listed.skills
        );
        assert!(
            listed
                .locations
                .iter()
                .any(|l| l.path == repo.join(".dsh/skills").to_string_lossy()),
            "the listed project location must be the git root: {:?}",
            listed.locations
        );
    }

    #[test]
    fn kimi_code_project_skills_hang_off_the_git_root() {
        // Kimi's `skillRoots.projectRoots` walks up to the nearest `.git`
        // exactly like DeepSeek's, so opening a package subdirectory must still
        // target the repo root. Confirmed live: `kimi acp` with `cwd` at
        // `<repo>/sub` advertised `<repo>/.kimi-code/skills` and
        // `<repo>/.agents/skills` and ignored both `<repo>/sub` copies.
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let nested = repo.join("packages").join("app");
        std::fs::create_dir_all(&nested).expect("create nested");
        // A linked worktree records `.git` as a FILE, and upstream probes it
        // with a bare `stat`, which accepts that — so must this.
        std::fs::write(repo.join(".git"), "gitdir: /elsewhere\n").expect("write .git file");

        let dirs = scoped_skill_dirs(
            AgentType::KimiCode,
            AgentSkillScope::Project,
            Some(nested.to_str().expect("utf-8 path")),
        )
        .expect("project dirs");
        assert_eq!(
            dirs,
            vec![repo.join(".kimi-code/skills"), repo.join(".agents/skills")]
        );

        // No `.git` anywhere above ⇒ fall back to the workspace itself, which
        // is also what `findUpwardRoot` does when it reaches the filesystem
        // root.
        let bare = tmp.path().join("bare");
        std::fs::create_dir_all(&bare).expect("create bare");
        let fallback = scoped_skill_dirs(
            AgentType::KimiCode,
            AgentSkillScope::Project,
            Some(bare.to_str().expect("utf-8 path")),
        )
        .expect("fallback dirs");
        assert_eq!(fallback[0], bare.join(".kimi-code/skills"));

        // The LIST path must resolve the same base as the WRITE path.
        let saved = repo.join(".kimi-code/skills").join("demo");
        std::fs::create_dir_all(&saved).expect("create skill dir");
        std::fs::write(saved.join("SKILL.md"), "---\nname: demo\n---\nbody\n")
            .expect("write SKILL.md");
        // Under a home of the test's own: the listing also reads Codeg's skill
        // store (who owns each skill), which must not be the real one.
        let home = tmp.path().join("home");
        let listed = temp_env::with_vars(
            [
                ("HOME", Some(home.as_os_str())),
                ("USERPROFILE", Some(home.as_os_str())),
                ("KIMI_CODE_HOME", None),
            ],
            || {
                tokio::runtime::Runtime::new()
                    .expect("runtime")
                    .block_on(acp_list_agent_skills(
                        AgentType::KimiCode,
                        Some(nested.to_string_lossy().to_string()),
                    ))
            },
        )
        .expect("list skills");
        assert!(
            listed.skills.iter().any(|s| s.id == "demo"),
            "skill saved at the git root must be listed from a nested workspace: {:?}",
            listed.skills
        );
        assert!(
            listed
                .locations
                .iter()
                .any(|l| l.path == repo.join(".kimi-code/skills").to_string_lossy()),
            "the listed project location must be the git root: {:?}",
            listed.locations
        );
    }
}
