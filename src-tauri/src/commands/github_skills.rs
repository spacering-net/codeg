//! Scan a GitHub (or Git) repository for `SKILL.md` directories and install
//! selected skills either globally (Codeg's central store `~/.codeg/skills/`
//! with optional immediate agent linking) or into a specific project folder
//! (shared `.agents/skills` or an agent's project skills directory).

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use walkdir::WalkDir;

use crate::app_error::AppCommandError;
use crate::commands::acp::{read_skill_description, validate_skill_id};
use crate::commands::custom_skills::{ensure_custom_id_in, read_frontmatter_name};
use crate::db::AppDatabase;
use crate::forge::auth::resolve_forge_auth;
use crate::forge::ForgeProvider;
use crate::models::agent::{AgentType, BUILTIN_AGENT_TYPES};
use crate::skills::commands::skills_apply_links_core;
use crate::skills::fsio::copy_tree;
use crate::skills::model::{ApplyOutcome, ChangedKind, SkillAction, SkillOp, SkillsApplyRequest};
use crate::skills::packs::place_skill;
use crate::skills::{announce, SkillsCtx};
use crate::web::event_bridge::EventEmitter;

const SCAN_CACHE_TTL: Duration = Duration::from_secs(15 * 60);
const MAX_CACHED_SCANS: usize = 8;
const CLONE_TIMEOUT: Duration = Duration::from_secs(90);

struct CachedScan {
    _temp_dir: TempDir,
    repo_root: PathBuf,
    created_at: Instant,
}

static SCAN_CACHE: LazyLock<Mutex<HashMap<String, CachedScan>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn prune_scan_cache(cache: &mut HashMap<String, CachedScan>) {
    let now = Instant::now();
    cache.retain(|_, entry| now.duration_since(entry.created_at) < SCAN_CACHE_TTL);
    while cache.len() >= MAX_CACHED_SCANS {
        if let Some(oldest_key) = cache
            .iter()
            .min_by_key(|(_, entry)| entry.created_at)
            .map(|(k, _)| k.clone())
        {
            cache.remove(&oldest_key);
        } else {
            break;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedRepoSpec {
    clone_url: String,
    display_repo: String,
    github_owner_repo: Option<(String, String)>,
    branch: Option<String>,
    subpath: Option<String>,
    is_ssh: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredGithubSkill {
    pub rel_path: String,
    pub suggested_id: String,
    pub name: String,
    pub description: Option<String>,
    pub file_count: usize,
    pub exists_in_global: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubSkillsScanResponse {
    pub scan_id: String,
    pub display_repo: String,
    pub resolved_branch: String,
    pub subpath: Option<String>,
    pub skills: Vec<DiscoveredGithubSkill>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GithubSkillInstallScope {
    Global,
    Project,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubSkillInstallItem {
    pub rel_path: String,
    pub skill_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubSkillsInstallRequest {
    pub scan_id: String,
    pub items: Vec<GithubSkillInstallItem>,
    pub scope: GithubSkillInstallScope,
    #[serde(default)]
    pub overwrite: bool,
    #[serde(default)]
    pub global_agents: Vec<AgentType>,
    #[serde(default)]
    pub project_path: Option<String>,
    #[serde(default)]
    pub project_target_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubSkillInstalledItem {
    pub skill_id: String,
    pub target_path: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubSkillSkippedItem {
    pub skill_id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubSkillsInstallResponse {
    pub installed: Vec<GithubSkillInstalledItem>,
    pub skipped: Vec<GithubSkillSkippedItem>,
    pub linked_agents: Vec<AgentType>,
}

fn clean_rel_subpath(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let trimmed = s.trim_matches('/');
    if trimmed.is_empty() {
        return Ok(None);
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        return Err(format!("subpath must be relative: '{s}'"));
    }
    let mut parts = Vec::new();
    for comp in p.components() {
        match comp {
            Component::Normal(seg) => {
                let text = seg.to_string_lossy();
                if text == ".git" {
                    return Err("subpath cannot reference .git".to_string());
                }
                parts.push(text.into_owned());
            }
            Component::CurDir => {}
            _ => return Err(format!("invalid subpath: '{s}'")),
        }
    }
    if parts.is_empty() {
        Ok(None)
    } else {
        Ok(Some(parts.join("/")))
    }
}

fn parse_repo_input(
    raw_repo: &str,
    explicit_branch: Option<&str>,
    explicit_subpath: Option<&str>,
) -> Result<ParsedRepoSpec, String> {
    let trimmed = raw_repo.trim();
    if trimmed.is_empty() {
        return Err("Repository URL or owner/repo is required".to_string());
    }

    let user_branch = explicit_branch
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let user_subpath = clean_rel_subpath(explicit_subpath)?;

    // 1. SSH shorthand: git@github.com:owner/repo(.git)
    if let Some(rest) = trimmed.strip_prefix("git@github.com:") {
        let cleaned = rest.trim_end_matches('/').trim_end_matches(".git");
        let mut segs = cleaned.split('/').filter(|s| !s.is_empty());
        let (Some(owner), Some(repo)) = (segs.next(), segs.next()) else {
            return Err(format!("Invalid GitHub SSH repository: '{trimmed}'"));
        };
        return Ok(ParsedRepoSpec {
            clone_url: format!("git@github.com:{owner}/{repo}.git"),
            display_repo: format!("{owner}/{repo}"),
            github_owner_repo: Some((owner.to_string(), repo.to_string())),
            branch: user_branch,
            subpath: user_subpath,
            is_ssh: true,
        });
    }

    // 2. Other SSH URLs (git@host:path or ssh://...)
    if trimmed.starts_with("git@") || trimmed.starts_with("ssh://") {
        return Ok(ParsedRepoSpec {
            clone_url: trimmed.to_string(),
            display_repo: trimmed.to_string(),
            github_owner_repo: None,
            branch: user_branch,
            subpath: user_subpath,
            is_ssh: true,
        });
    }

    // 3. HTTP(S) URLs (including GitHub tree/blob URLs)
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        let parsed = url::Url::parse(trimmed)
            .map_err(|e| format!("Invalid repository URL '{trimmed}': {e}"))?;
        let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
        let segs: Vec<&str> = parsed
            .path_segments()
            .map(|it| it.filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();

        if (host == "github.com" || host == "www.github.com") && segs.len() >= 2 {
            let owner = segs[0].to_string();
            let repo = segs[1].trim_end_matches(".git").to_string();
            let mut url_branch = None;
            let mut url_subpath = None;

            if segs.len() >= 4 && (segs[2] == "tree" || segs[2] == "blob") {
                url_branch = Some(segs[3].to_string());
                if segs.len() > 4 {
                    let mut sub_parts: Vec<&str> = segs[4..].to_vec();
                    if segs[2] == "blob"
                        && sub_parts
                            .last()
                            .is_some_and(|last| last.eq_ignore_ascii_case("SKILL.md"))
                    {
                        sub_parts.pop();
                    }
                    if !sub_parts.is_empty() {
                        url_subpath = clean_rel_subpath(Some(&sub_parts.join("/")))?;
                    }
                }
            }

            return Ok(ParsedRepoSpec {
                clone_url: format!("https://github.com/{owner}/{repo}.git"),
                display_repo: format!("{owner}/{repo}"),
                github_owner_repo: Some((owner, repo)),
                branch: user_branch.or(url_branch),
                subpath: user_subpath.or(url_subpath),
                is_ssh: false,
            });
        }

        return Ok(ParsedRepoSpec {
            clone_url: trimmed.to_string(),
            display_repo: trimmed.to_string(),
            github_owner_repo: None,
            branch: user_branch,
            subpath: user_subpath,
            is_ssh: false,
        });
    }

    // 4. Shorthand: `owner/repo` (optionally with trailing `/subpath` if >2 segments)
    let stripped = trimmed
        .trim_start_matches("github.com/")
        .trim_matches('/');
    let segs: Vec<&str> = stripped.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() >= 2 {
        let owner = segs[0];
        let repo = segs[1].trim_end_matches(".git");
        let valid_part = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        };
        if valid_part(owner) && valid_part(repo) {
            let inferred_subpath = if segs.len() > 2 {
                clean_rel_subpath(Some(&segs[2..].join("/")))?
            } else {
                None
            };
            return Ok(ParsedRepoSpec {
                clone_url: format!("https://github.com/{owner}/{repo}.git"),
                display_repo: format!("{owner}/{repo}"),
                github_owner_repo: Some((owner.to_string(), repo.to_string())),
                branch: user_branch,
                subpath: user_subpath.or(inferred_subpath),
                is_ssh: false,
            });
        }
    }

    Err(format!(
        "Unsupported repository format '{trimmed}'. Use owner/repo, https://github.com/owner/repo, or git@github.com:owner/repo.git"
    ))
}

async fn resolve_github_token(db: &AppDatabase) -> Option<String> {
    resolve_forge_auth(&db.conn, ForgeProvider::GitHub, "github.com", None)
        .await
        .ok()
        .map(|auth| auth.token)
        .filter(|t| !t.trim().is_empty())
}

async fn clone_repo_with_git(
    spec: &ParsedRepoSpec,
    dest: &Path,
    github_token: Option<&str>,
) -> Result<String, String> {
    let mut cmd = crate::process::tokio_command("git");
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("GIT_CONFIG_NOSYSTEM", "1");

    if !spec.is_ssh && spec.github_owner_repo.is_some() {
        if let Some(token) = github_token {
            let basic = base64::engine::general_purpose::STANDARD
                .encode(format!("x-access-token:{token}"));
            cmd.arg("-c")
                .arg(format!("http.extraHeader=Authorization: Basic {basic}"));
        }
    }

    cmd.arg("clone")
        .arg("--depth")
        .arg("1")
        .arg("--single-branch");
    if let Some(branch) = spec.branch.as_deref() {
        cmd.arg("--branch").arg(branch);
    }
    cmd.arg(&spec.clone_url).arg(dest);
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());

    let output = tokio::time::timeout(CLONE_TIMEOUT, cmd.output())
        .await
        .map_err(|_| "git clone timed out".to_string())?
        .map_err(|e| format!("failed to run git clone: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!("git clone failed: {stderr}"));
    }

    // Resolve actual checked-out branch name.
    let mut branch_cmd = crate::process::tokio_command("git");
    branch_cmd
        .current_dir(dest)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let resolved = match branch_cmd.output().await {
        Ok(out) if out.status.success() => {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if s.is_empty() || s == "HEAD" {
                spec.branch.clone().unwrap_or_else(|| "HEAD".to_string())
            } else {
                s
            }
        }
        _ => spec.branch.clone().unwrap_or_else(|| "main".to_string()),
    };

    Ok(resolved)
}

async fn download_github_zipball(
    owner: &str,
    repo: &str,
    branch: Option<&str>,
    dest: &Path,
    github_token: Option<&str>,
) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(90))
        .user_agent("codeg-github-skills")
        .build()
        .map_err(|e| format!("failed to build HTTP client: {e}"))?;

    let url = match branch {
        Some(b) => format!(
            "https://api.github.com/repos/{owner}/{repo}/zipball/{}",
            urlencoding::encode(b)
        ),
        None => format!("https://api.github.com/repos/{owner}/{repo}/zipball"),
    };

    let mut req = client
        .get(&url)
        .header("Accept", "application/vnd.github+json");
    if let Some(token) = github_token {
        req = req.bearer_auth(token);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("failed to fetch GitHub archive: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "GitHub archive request failed with HTTP {}",
            resp.status()
        ));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("failed to read GitHub archive body: {e}"))?;

    let dest_owned = dest.to_path_buf();
    tokio::task::spawn_blocking(move || extract_zip_strip_root(&bytes, &dest_owned))
        .await
        .map_err(|e| format!("zip extraction task failed: {e}"))??;

    Ok(branch.unwrap_or("default").to_string())
}

fn extract_zip_strip_root(bytes: &[u8], dest: &Path) -> Result<(), String> {
    fs::create_dir_all(dest).map_err(|e| format!("failed to create extract dir: {e}"))?;
    let cursor = io::Cursor::new(bytes);
    let mut archive =
        zip::ZipArchive::new(cursor).map_err(|e| format!("invalid zip archive: {e}"))?;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("zip entry error: {e}"))?;
        let Some(enclosed) = entry.enclosed_name() else {
            continue;
        };
        // Strip the GitHub top-level `<owner>-<repo>-<sha>/` wrapper folder.
        let mut comps = enclosed.components();
        let _root = comps.next();
        let rel: PathBuf = comps.collect();
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = dest.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&target).map_err(|e| format!("mkdir failed: {e}"))?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
            }
            let mut out =
                fs::File::create(&target).map_err(|e| format!("create file failed: {e}"))?;
            io::copy(&mut entry, &mut out).map_err(|e| format!("extract file failed: {e}"))?;
        }
    }
    Ok(())
}

fn derive_skill_id(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_dash = false;
    for ch in name.trim().chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() || c == '.' || c == '_' {
            out.push(c);
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let cleaned = out.trim_matches(['-', '.']).to_string();
    if cleaned.is_empty() {
        "skill".to_string()
    } else {
        cleaned
    }
}

fn parse_skill_md_meta(skill_md: &Path) -> (Option<String>, Option<String>) {
    let fallback_name = read_frontmatter_name(skill_md);
    let fallback_desc = read_skill_description(skill_md);

    let Ok(raw) = fs::read_to_string(skill_md) else {
        return (fallback_name, fallback_desc);
    };
    let mut lines = raw.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (fallback_name, fallback_desc);
    }
    let mut yaml_buf = String::new();
    let mut closed = false;
    for line in lines {
        let trimmed = line.trim_end();
        if trimmed == "---" || trimmed == "..." {
            closed = true;
            break;
        }
        yaml_buf.push_str(line);
        yaml_buf.push('\n');
    }
    if !closed {
        return (fallback_name, fallback_desc);
    }

    #[derive(Deserialize)]
    struct Frontmatter {
        name: Option<String>,
        #[serde(rename = "short-description")]
        short_description: Option<String>,
        description: Option<String>,
    }

    match serde_yaml::from_str::<Frontmatter>(&yaml_buf) {
        Ok(fm) => {
            let name = fm
                .name
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or(fallback_name);
            let desc = fm
                .short_description
                .or(fm.description)
                .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|s| !s.is_empty())
                .or(fallback_desc);
            (name, desc)
        }
        Err(_) => (fallback_name, fallback_desc),
    }
}

fn count_skill_files(dir: &Path) -> usize {
    WalkDir::new(dir)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| e.file_name().to_str() != Some(".git"))
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .count()
}

fn scan_repo_skills(
    repo_root: &Path,
    subpath: Option<&str>,
    fallback_repo_name: &str,
    global_store: &Path,
) -> Result<Vec<DiscoveredGithubSkill>, String> {
    let scan_root = match subpath {
        Some(sub) => repo_root.join(sub),
        None => repo_root.to_path_buf(),
    };
    if !scan_root.is_dir() {
        return Err(format!(
            "Subpath '{}' does not exist in repository",
            subpath.unwrap_or("")
        ));
    }

    let mut discovered = Vec::new();
    let mut iter = WalkDir::new(&scan_root).follow_links(false).into_iter();
    while let Some(entry_res) = iter.next() {
        let Ok(entry) = entry_res else {
            continue;
        };
        if !entry.file_type().is_dir() {
            continue;
        }
        let dir = entry.path();
        if dir != scan_root {
            if let Some(name) = dir.file_name().and_then(|n| n.to_str()) {
                if matches!(name, ".git" | "node_modules" | "target" | ".next" | ".venv") {
                    iter.skip_current_dir();
                    continue;
                }
            }
        }

        let skill_md = dir.join("SKILL.md");
        if skill_md.is_file() {
            let rel_path = dir
                .strip_prefix(repo_root)
                .unwrap_or(dir)
                .to_string_lossy()
                .replace('\\', "/");
            let folder_name = dir
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|_| dir != repo_root)
                .unwrap_or(fallback_repo_name);

            let (fm_name, description) = parse_skill_md_meta(&skill_md);
            let display_name = fm_name.clone().unwrap_or_else(|| folder_name.to_string());
            let candidate_id = derive_skill_id(fm_name.as_deref().unwrap_or(folder_name));
            let suggested_id = validate_skill_id(&candidate_id)
                .unwrap_or_else(|_| derive_skill_id(folder_name));
            let file_count = count_skill_files(dir);
            let exists_in_global = global_store.join(&suggested_id).join("SKILL.md").is_file();

            discovered.push(DiscoveredGithubSkill {
                rel_path,
                suggested_id,
                name: display_name,
                description,
                file_count,
                exists_in_global,
            });

            // Once a nested skill directory is found, do not descend into its
            // examples/templates subdirectories. Keep descending only when the
            // scan root itself has a SKILL.md (monorepos with root + sub-skills).
            if dir != scan_root {
                iter.skip_current_dir();
            }
        }
    }

    discovered.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(discovered)
}

fn resolve_checked_skill_dir(repo_root: &Path, rel_path: &str) -> Result<PathBuf, String> {
    let clean = clean_rel_subpath(Some(rel_path))?;
    let target = match clean {
        Some(sub) => repo_root.join(sub),
        None => repo_root.to_path_buf(),
    };
    let canonical_root = fs::canonicalize(repo_root)
        .map_err(|e| format!("failed to canonicalize repo root: {e}"))?;
    let canonical_target = fs::canonicalize(&target)
        .map_err(|e| format!("skill path '{}' not found: {e}", rel_path))?;
    if !canonical_target.starts_with(&canonical_root) {
        return Err(format!("refusing skill path outside repo: '{rel_path}'"));
    }
    if !canonical_target.join("SKILL.md").is_file() {
        return Err(format!("SKILL.md missing in '{rel_path}'"));
    }
    Ok(canonical_target)
}

fn copy_skill_dir_without_git(src: &Path, dst: &Path) -> io::Result<()> {
    // Copy recursively while skipping `.git` if installing from repo root.
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == ".git" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        let meta = fs::symlink_metadata(&from)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            copy_tree(&from, &to)?;
        } else if meta.is_file() {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

fn install_dir_atomic(src: &Path, dest_parent: &Path, skill_id: &str, overwrite: bool) -> Result<PathBuf, String> {
    fs::create_dir_all(dest_parent)
        .map_err(|e| format!("failed to create directory {}: {e}", dest_parent.display()))?;
    let final_dir = dest_parent.join(skill_id);
    if fs::symlink_metadata(&final_dir).is_ok() && !overwrite {
        return Err("already_exists".to_string());
    }
    let stage = dest_parent.join(format!(".{skill_id}.codeg-stage-{}", uuid::Uuid::new_v4()));
    if let Err(err) = copy_skill_dir_without_git(src, &stage) {
        let _ = fs::remove_dir_all(&stage);
        return Err(format!("failed to stage skill '{skill_id}': {err}"));
    }
    if fs::symlink_metadata(&final_dir).is_ok() {
        let old_meta = fs::symlink_metadata(&final_dir).ok();
        let remove_res = if old_meta.is_some_and(|m| m.is_dir() && !m.file_type().is_symlink()) {
            fs::remove_dir_all(&final_dir)
        } else {
            fs::remove_file(&final_dir)
        };
        if let Err(err) = remove_res {
            let _ = fs::remove_dir_all(&stage);
            return Err(format!(
                "failed to replace existing skill at {}: {err}",
                final_dir.display()
            ));
        }
    }
    if let Err(err) = fs::rename(&stage, &final_dir) {
        let _ = fs::remove_dir_all(&stage);
        return Err(format!(
            "failed to move skill into {}: {err}",
            final_dir.display()
        ));
    }
    Ok(final_dir)
}

pub async fn github_skills_scan_core(
    db: &AppDatabase,
    repo: String,
    subpath: Option<String>,
    branch: Option<String>,
) -> Result<GithubSkillsScanResponse, AppCommandError> {
    let spec = parse_repo_input(&repo, branch.as_deref(), subpath.as_deref())
        .map_err(AppCommandError::invalid_input)?;
    let token = resolve_github_token(db).await;

    let temp_dir = TempDir::new()
        .map_err(|e| AppCommandError::task_execution_failed(format!("tempdir error: {e}")))?;
    let repo_root = temp_dir.path().join("repo");

    let resolved_branch = match clone_repo_with_git(&spec, &repo_root, token.as_deref()).await {
        Ok(b) => b,
        Err(git_err) => {
            // Fallback to GitHub zipball for HTTPS GitHub repos when git is
            // missing or blocked.
            if !spec.is_ssh {
                if let Some((ref owner, ref repo_name)) = spec.github_owner_repo {
                    let _ = fs::remove_dir_all(&repo_root);
                    download_github_zipball(
                        owner,
                        repo_name,
                        spec.branch.as_deref(),
                        &repo_root,
                        token.as_deref(),
                    )
                    .await
                    .map_err(|zip_err| {
                        AppCommandError::task_execution_failed(format!(
                            "{git_err}; zipball fallback also failed: {zip_err}"
                        ))
                    })?
                } else {
                    return Err(AppCommandError::task_execution_failed(git_err));
                }
            } else {
                return Err(AppCommandError::task_execution_failed(git_err));
            }
        }
    };

    let fallback_name = spec
        .github_owner_repo
        .as_ref()
        .map(|(_, r)| r.clone())
        .unwrap_or_else(|| "skill".to_string());
    let global_store = crate::skills::store_dir();
    let scan_root_clone = repo_root.clone();
    let subpath_clone = spec.subpath.clone();

    let skills = tokio::task::spawn_blocking(move || {
        scan_repo_skills(
            &scan_root_clone,
            subpath_clone.as_deref(),
            &fallback_name,
            &global_store,
        )
    })
    .await
    .map_err(|e| AppCommandError::task_execution_failed(format!("scan task failed: {e}")))?
    .map_err(AppCommandError::task_execution_failed)?;

    let scan_id = uuid::Uuid::new_v4().to_string();
    {
        let mut cache = SCAN_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        prune_scan_cache(&mut cache);
        cache.insert(
            scan_id.clone(),
            CachedScan {
                _temp_dir: temp_dir,
                repo_root,
                created_at: Instant::now(),
            },
        );
    }

    Ok(GithubSkillsScanResponse {
        scan_id,
        display_repo: spec.display_repo,
        resolved_branch,
        subpath: spec.subpath,
        skills,
    })
}

pub async fn github_skills_install_core(
    emitter: &EventEmitter,
    req: GithubSkillsInstallRequest,
) -> Result<GithubSkillsInstallResponse, AppCommandError> {
    if req.items.is_empty() {
        return Err(AppCommandError::invalid_input(
            "Select at least one skill to install",
        ));
    }

    let repo_root = {
        let mut cache = SCAN_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        prune_scan_cache(&mut cache);
        cache
            .get(&req.scan_id)
            .map(|entry| entry.repo_root.clone())
            .ok_or_else(|| {
                AppCommandError::invalid_input(
                    "Scan session expired or not found. Please scan the repository again.",
                )
            })?
    };

    // Validate all requested items up front.
    let mut resolved_items: Vec<(String, PathBuf)> = Vec::with_capacity(req.items.len());
    for item in &req.items {
        let id = validate_skill_id(&item.skill_id)
            .map_err(|e| AppCommandError::invalid_input(e.to_string()))?;
        let src_dir = resolve_checked_skill_dir(&repo_root, &item.rel_path)
            .map_err(AppCommandError::invalid_input)?;
        resolved_items.push((id, src_dir));
    }

    let (installed, skipped, linked_agents) = match req.scope {
        GithubSkillInstallScope::Global => {
            let ctx = SkillsCtx::user();
            let guard = ctx.lock().await.map_err(|e| {
                AppCommandError::task_execution_failed(format!("skills lock busy: {e}"))
            })?;
            let task_ctx = ctx.clone();
            let overwrite = req.overwrite;
            let (installed, skipped) = tokio::task::spawn_blocking(move || {
                let _guard = guard;
                let mut ins = Vec::new();
                let mut skip = Vec::new();
                for (skill_id, src_dir) in resolved_items {
                    if let Err(err) = ensure_custom_id_in(&task_ctx.store, &skill_id) {
                        skip.push(GithubSkillSkippedItem {
                            skill_id,
                            reason: err.to_string(),
                        });
                        continue;
                    }
                    let dest = task_ctx.skill_path(&skill_id);
                    if fs::symlink_metadata(&dest).is_ok() && !overwrite {
                        skip.push(GithubSkillSkippedItem {
                            skill_id,
                            reason: "already_exists".to_string(),
                        });
                        continue;
                    }
                    match place_skill(&task_ctx, &skill_id, true, |stage_dir| {
                        copy_skill_dir_without_git(&src_dir, stage_dir)
                    }) {
                        Ok(_) => ins.push(GithubSkillInstalledItem {
                            target_path: dest.to_string_lossy().to_string(),
                            skill_id,
                        }),
                        Err(err) => skip.push(GithubSkillSkippedItem {
                            skill_id,
                            reason: err.to_string(),
                        }),
                    }
                }
                (ins, skip)
            })
            .await
            .map_err(|e| {
                AppCommandError::task_execution_failed(format!("global install task failed: {e}"))
            })?;

            let mut linked_agents = Vec::new();
            if !installed.is_empty() {
                announce(emitter, [ChangedKind::Store], []);

                if !req.global_agents.is_empty() {
                    let mut ops = Vec::new();
                    for item in &installed {
                        for &agent in &req.global_agents {
                            ops.push(SkillOp {
                                skill: item.skill_id.clone(),
                                agent,
                                action: SkillAction::Enable,
                                ack: None,
                                replace_modified: false,
                            });
                        }
                    }
                    if let Ok(first_res) = skills_apply_links_core(
                        emitter,
                        SkillsApplyRequest {
                            ops: ops.clone(),
                            preflight: false,
                        },
                    )
                    .await
                    {
                        if first_res.outcome == ApplyOutcome::AcknowledgementRequired {
                            let acked_ops: Vec<SkillOp> = ops
                                .into_iter()
                                .enumerate()
                                .map(|(idx, mut op)| {
                                    if let Some(res_op) = first_res.ops.get(idx) {
                                        op.ack = res_op.ack.clone();
                                    }
                                    op
                                })
                                .collect();
                            if let Ok(second_res) = skills_apply_links_core(
                                emitter,
                                SkillsApplyRequest {
                                    ops: acked_ops,
                                    preflight: false,
                                },
                            )
                            .await
                            {
                                if second_res.outcome == ApplyOutcome::Applied {
                                    linked_agents = req.global_agents.clone();
                                }
                            }
                        } else if first_res.outcome == ApplyOutcome::Applied {
                            linked_agents = req.global_agents.clone();
                        }
                    }
                }
            }
            (installed, skipped, linked_agents)
        }
        GithubSkillInstallScope::Project => {
            let project_raw = req
                .project_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AppCommandError::invalid_input("Project path is required for project install")
                })?;
            let project_root = PathBuf::from(project_raw);
            if !project_root.is_dir() {
                return Err(AppCommandError::invalid_input(format!(
                    "Project directory does not exist: '{project_raw}'"
                )));
            }
            let target_rel = clean_rel_subpath(req.project_target_dir.as_deref())
                .map_err(AppCommandError::invalid_input)?
                .unwrap_or_else(|| ".agents/skills".to_string());
            let dest_parent = project_root.join(&target_rel);
            let overwrite = req.overwrite;

            let (installed, skipped) = tokio::task::spawn_blocking(move || {
                let mut ins = Vec::new();
                let mut skip = Vec::new();
                for (skill_id, src_dir) in resolved_items {
                    match install_dir_atomic(&src_dir, &dest_parent, &skill_id, overwrite) {
                        Ok(path) => ins.push(GithubSkillInstalledItem {
                            skill_id,
                            target_path: path.to_string_lossy().to_string(),
                        }),
                        Err(reason) => skip.push(GithubSkillSkippedItem { skill_id, reason }),
                    }
                }
                (ins, skip)
            })
            .await
            .map_err(|e| {
                AppCommandError::task_execution_failed(format!("project install task failed: {e}"))
            })?;

            if !installed.is_empty() {
                announce(
                    emitter,
                    [ChangedKind::AgentSkills],
                    BUILTIN_AGENT_TYPES.iter().copied(),
                );
            }
            (installed, skipped, Vec::new())
        }
    };

    Ok(GithubSkillsInstallResponse {
        installed,
        skipped,
        linked_agents,
    })
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn github_skills_scan(
    repo: String,
    subpath: Option<String>,
    branch: Option<String>,
    db: tauri::State<'_, AppDatabase>,
) -> Result<GithubSkillsScanResponse, AppCommandError> {
    github_skills_scan_core(&db, repo, subpath, branch).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn github_skills_install(
    scan_id: String,
    items: Vec<GithubSkillInstallItem>,
    scope: GithubSkillInstallScope,
    overwrite: Option<bool>,
    global_agents: Option<Vec<AgentType>>,
    project_path: Option<String>,
    project_target_dir: Option<String>,
    app: tauri::AppHandle,
) -> Result<GithubSkillsInstallResponse, AppCommandError> {
    let emitter = EventEmitter::from_app(&app);
    github_skills_install_core(
        &emitter,
        GithubSkillsInstallRequest {
            scan_id,
            items,
            scope,
            overwrite: overwrite.unwrap_or(false),
            global_agents: global_agents.unwrap_or_default(),
            project_path,
            project_target_dir,
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_repo_input_supports_shorthand_https_tree_and_ssh() {
        let a = parse_repo_input("anthropics/skills", None, None).unwrap();
        assert_eq!(a.clone_url, "https://github.com/anthropics/skills.git");
        assert_eq!(a.display_repo, "anthropics/skills");
        assert_eq!(a.branch, None);
        assert_eq!(a.subpath, None);

        let b = parse_repo_input(
            "https://github.com/hwygn-com/hyperframes/tree/main/skills",
            None,
            None,
        )
        .unwrap();
        assert_eq!(b.clone_url, "https://github.com/hwygn-com/hyperframes.git");
        assert_eq!(b.branch.as_deref(), Some("main"));
        assert_eq!(b.subpath.as_deref(), Some("skills"));

        let c = parse_repo_input("git@github.com:mattpocock/skills.git", None, Some("skills"))
            .unwrap();
        assert_eq!(c.clone_url, "git@github.com:mattpocock/skills.git");
        assert!(c.is_ssh);
        assert_eq!(c.subpath.as_deref(), Some("skills"));
    }

    #[test]
    fn scan_repo_skills_discovers_nested_skills() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");
        fs::create_dir_all(repo.join("skills/alpha")).unwrap();
        fs::create_dir_all(repo.join("skills/beta/scripts")).unwrap();
        fs::write(
            repo.join("skills/alpha/SKILL.md"),
            "---\nname: alpha-skill\ndescription: First skill\n---\n# Alpha\n",
        )
        .unwrap();
        fs::write(
            repo.join("skills/beta/SKILL.md"),
            "---\nname: Beta Helper\ndescription: >\n  Multi-line description\n---\n# Beta\n",
        )
        .unwrap();
        fs::write(repo.join("skills/beta/scripts/run.sh"), "#!/bin/sh\n").unwrap();

        let found = scan_repo_skills(&repo, Some("skills"), "repo", &store).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].suggested_id, "alpha-skill");
        assert_eq!(found[0].description.as_deref(), Some("First skill"));
        assert_eq!(found[0].file_count, 1);
        assert_eq!(found[1].suggested_id, "beta-helper");
        assert_eq!(found[1].file_count, 2);
    }
}
