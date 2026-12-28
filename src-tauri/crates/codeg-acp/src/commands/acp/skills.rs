//! Agent skills: storage layout, listing, lookup and removal.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillStorageKind {
    SkillDirectoryOnly,
    SkillDirectoryOrMarkdownFile,
}

#[derive(Debug, Clone)]
pub struct SkillStorageSpec {
    pub kind: SkillStorageKind,
    pub global_dirs: Vec<PathBuf>,
    pub project_rel_dirs: Vec<&'static str>,
}

pub fn skill_storage_spec(agent_type: AgentType) -> Option<SkillStorageSpec> {
    match agent_type {
        AgentType::ClaudeCode => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![home_dir_or_default().join(".claude").join("skills")],
            project_rel_dirs: vec![".claude/skills"],
        }),
        AgentType::Codex => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOrMarkdownFile,
            global_dirs: vec![
                codex_home_dir().join("skills"),
                // `.system` is where Codex CLI stores its own bundled
                // skills (imagegen, skill-creator, etc.). The directory
                // name is a Codex convention, not a stable contract —
                // if Codex renames it we'll silently stop listing them.
                // `is_read_only_skill_path` mirrors this path to prevent
                // edit/delete from clobbering CLI assets.
                codex_home_dir().join("skills").join(".system"),
                home_dir_or_default().join(".agents").join("skills"),
            ],
            project_rel_dirs: vec![".codex/skills", ".agents/skills"],
        }),
        // OpenCode 2 reads skills from `skills/` and `skill/` under its config
        // directory — `$OPENCODE_CONFIG_DIR`, else `$XDG_CONFIG_HOME/opencode`,
        // else `~/.config/opencode` (`acp::opencode_config`) — from the shared
        // `~/.agents/skills`, and in a project from `.opencode/skills`,
        // `.opencode/skill` and `.agents/skills` (`core/src/config/plugin/
        // skill.ts`, `compatibility.ts`). A skill is an `<id>/SKILL.md` bundle
        // or, at the top of one of those directories, a flat `<id>.md`
        // (`skill-scan.ts`, `skill-file.ts`). New skills go to the first of
        // each list, the layout OpenCode documents. It also reads
        // `.claude/skills`, which codeg lists under Claude Code, and the same
        // folders in every directory above the project; the composer's `/`
        // menu reads all of them (`acp::opencode_skills`).
        //
        // `~/.agents/skills` matters beyond OpenCode: OpenCode is a
        // "universal" agent for the `skills` CLI, whose global `skills add`
        // writes the real skill there and links nothing into OpenCode's own
        // directory, so without it CLI-installed skills would be invisible.
        AgentType::OpenCode => {
            let config_dir = crate::acp::opencode_config::config_dir()
                .unwrap_or_else(|| home_dir_or_default().join(".config").join("opencode"));
            Some(SkillStorageSpec {
                kind: SkillStorageKind::SkillDirectoryOrMarkdownFile,
                global_dirs: vec![
                    config_dir.join("skills"),
                    config_dir.join("skill"),
                    home_dir_or_default().join(".agents").join("skills"),
                ],
                project_rel_dirs: vec![".opencode/skills", ".opencode/skill", ".agents/skills"],
            })
        }
        AgentType::Gemini => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![
                home_dir_or_default().join(".gemini").join("skills"),
                home_dir_or_default().join(".agents").join("skills"),
            ],
            project_rel_dirs: vec![".gemini/skills", ".agents/skills"],
        }),
        AgentType::OpenClaw => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![home_dir_or_default().join(".openclaw").join("skills")],
            project_rel_dirs: vec!["skills"],
        }),
        AgentType::Cline => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![
                home_dir_or_default().join(".agents").join("skills"),
                home_dir_or_default().join(".cline").join("skills"),
            ],
            project_rel_dirs: vec![
                ".agents/skills",
                ".cline/skills",
                ".clinerules/skills",
                ".claude/skills",
            ],
        }),
        AgentType::Hermes => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![hermes_home_dir().join("skills")],
            project_rel_dirs: vec![],
        }),
        // CodeBuddy is a Claude Code derivative: same `skills` directory
        // layout, under `~/.codebuddy` instead of `~/.claude`.
        AgentType::CodeBuddy => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![home_dir_or_default().join(".codebuddy").join("skills")],
            project_rel_dirs: vec![".codebuddy/skills"],
        }),
        // Kimi Code scans four roots, not two (`features/skill/catalog/
        // skillRoots.ts`): a user pair of `<KIMI_CODE_HOME>/skills` +
        // `<osHome>/.agents/skills`, and a project pair of `.kimi-code/skills`
        // + `.agents/skills`. Note the two bases differ — the brand dir hangs
        // off the DATA home (so `KIMI_CODE_HOME` moves it) while the shared
        // store hangs off the OS home (so it does not), which is why only the
        // first goes through `resolve_kimi_code_home_dir`. The kimi-native dir
        // stays first so codeg links into Kimi's own store by default and
        // toggling Kimi does not move a skill out from under pi/cline/codex,
        // which share `~/.agents/skills` too.
        //
        // Verified live rather than read off the source: with `KIMI_CODE_HOME`
        // pointed at an empty temp dir, `kimi acp` still advertised this
        // machine's `~/.agents/skills` entries as `skill:<name>` in
        // `available_commands_update`.
        AgentType::KimiCode => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![
                crate::parsers::kimi_code::resolve_kimi_code_home_dir().join("skills"),
                home_dir_or_default().join(".agents").join("skills"),
            ],
            project_rel_dirs: vec![".kimi-code/skills", ".agents/skills"],
        }),
        // pi auto-loads skills from `~/.pi/agent/skills` and the shared
        // `~/.agents/skills` store (both global), plus project-local
        // `.pi/skills` / `.agents/skills` once the workspace is trusted (codeg
        // seeds that trust on connect). `~/.pi/agent/skills` additionally
        // accepts standalone `.md` files, so this mirrors Codex's spec shape.
        // The pi-native dir comes first so toggling pi links into its own dir
        // without cross-agent side effects on the shared store.
        AgentType::Pi => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOrMarkdownFile,
            global_dirs: vec![
                pi_agent_dir().join("skills"),
                home_dir_or_default().join(".agents").join("skills"),
            ],
            project_rel_dirs: vec![".pi/skills", ".agents/skills"],
        }),
        // Grok reads skills from `<GROK_HOME>/skills/` (default
        // `~/.grok/skills/`, one `SKILL.md`-bearing directory per skill) and
        // project-local `<root>/.grok/skills/`.
        AgentType::Grok => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![crate::parsers::grok::resolve_grok_home_dir().join("skills")],
            project_rel_dirs: vec![".grok/skills"],
        }),
        // Cursor discovers skills in `~/.cursor/skills` + the shared
        // `~/.agents/skills` store (user scope) and `.cursor/skills` /
        // `.agents/skills` in the workspace (verified against the CLI's own
        // discovery table). `~/.cursor/skills-cursor` holds Cursor's bundled
        // builtin skills — listed for visibility but write-protected via
        // `is_read_only_skill_path`.
        AgentType::Cursor => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![
                home_dir_or_default().join(".cursor").join("skills"),
                home_dir_or_default().join(".agents").join("skills"),
                home_dir_or_default().join(".cursor").join("skills-cursor"),
            ],
            project_rel_dirs: vec![".cursor/skills", ".agents/skills"],
        }),
        // deepseek-acp mounts the upstream skills chain
        // (`dsh-skill-filesystem`), which discovers BOTH directory bundles
        // (`<id>/SKILL.md`) and flat `<id>.md` files — hence Codex's spec
        // shape. Its roots, highest rank first: `<project>/.dsh/skills`,
        // `<project>/.agents/skills`, `$DSH_HOME/skills` (default `~/.dsh`),
        // `$DSH_AGENTS_HOME/skills` (default `~/.agents`). The DeepSeek-native
        // directory comes first so linking targets it without cross-agent side
        // effects on the shared `.agents` store — the same ordering rationale
        // as pi and Cursor.
        AgentType::DeepSeek => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOrMarkdownFile,
            global_dirs: vec![
                crate::parsers::deepseek::resolve_dsh_home_dir().join("skills"),
                crate::parsers::deepseek::resolve_dsh_agents_home_dir().join("skills"),
            ],
            project_rel_dirs: vec![".dsh/skills", ".agents/skills"],
        }),
        // Qoder discovers directory bundles only — `<id>/SKILL.md`, never flat
        // `<id>.md` files — hence Claude's spec shape rather than Codex's.
        //
        // Roots read verbatim off `SkillCommandHandler.enumerate` in the
        // qodercli 1.1.23 bundle, which resolves them through
        // `{projectDir: <workDir>/<projectConfigDirName>, userDir: <globalDir>}`
        // (both config dir names default to `.qoder`):
        //
        //   home       `<globalDir>/skills`            ← relocated by QODER_CONFIG_DIR
        //   home       `~/.agents/skills`              ← only if loadFromAgentsDirectory
        //   workspace  `<cwd>/.qoder/skills`
        //   workspace  `<cwd>/.agents/skills`          ← only if loadFromAgentsDirectory
        //
        // Qoder's OWN dirs lead in both scopes because they are the ones it
        // always scans: the `.agents` pair is gated behind
        // `loadSkillsFromAgentsDirectory`, which defaults to FALSE. Writing
        // installs to `.agents` alone (and to a bare `<cwd>/skills`, which
        // nothing scans) is why this used to install skills the agent never
        // loaded — while leaving whatever the user already had in
        // `~/.qoder/skills` invisible to codeg. Both `.agents` roots stay in
        // the list so a user who did turn the setting on still sees them.
        AgentType::Qoder => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![
                crate::parsers::qoder::resolve_qoder_config_dir().join("skills"),
                // `getGlobalAgentsDir()` joins `.agents` onto Qoder's CLI HOME,
                // not the OS home — the shared store moves with
                // `QODER_CLI_HOME` even though it lives outside the config dir.
                crate::parsers::qoder::resolve_qoder_home()
                    .join(".agents")
                    .join("skills"),
            ],
            project_rel_dirs: vec![
                crate::parsers::qoder::qoder_project_skills_rel_dir(),
                ".agents/skills",
            ],
        }),
        // Antigravity's roots, as `agy acp` (1.5.18) loads them with the
        // default `--app-data-dir antigravity-cli`, CLI's own root first:
        //   home       `<GEMINI_HOME>/antigravity-cli/skills`
        //   home       `<GEMINI_HOME>/config/skills`        ← cross-surface global
        //   home       `~/.agents/skills`                   ← shared store
        //   workspace  `<cwd>/.agents/skills`
        //   workspace  `<cwd>/.agent/skills`
        //
        // Verified by planting one skill in each candidate: those five reach
        // the command list `agy acp` advertises, while `<cwd>/.gemini/skills`
        // — the standalone `agy_acp_server`'s workspace root, where codeg used
        // to install — is NOT read by the CLI, so installing there would write
        // skills the agent never loads.
        //
        // The two Gemini-home roots follow the resolved `GEMINI_HOME`, the
        // same tree `--gemini-dir` hands the CLI.
        //
        // `SkillDirectoryOnly`: the CLI's loader is opaque here, and the
        // directory bundle (`<id>/SKILL.md`) is the shape every agent
        // supports, so codeg installs that rather than guessing at a flat
        // `<id>.md` the agent may never load.
        AgentType::Antigravity => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![
                crate::parsers::antigravity::resolve_antigravity_cli_dir().join("skills"),
                crate::parsers::antigravity::resolve_antigravity_shared_config_dir()
                    .join("skills"),
                home_dir_or_default().join(".agents").join("skills"),
            ],
            project_rel_dirs: vec![".agents/skills", ".agent/skills"],
        }),
        // Kiro's default agent resources are
        // `skill://.kiro/skills/*/SKILL.md` (workspace) and
        // `skill://<KIRO_HOME>/skills/*/SKILL.md` (global, `~/.kiro` by
        // default) — bundles only, and no shared `.agents/skills` store.
        AgentType::Kiro => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![crate::parsers::kiro::resolve_kiro_home_dir().join("skills")],
            project_rel_dirs: vec![".kiro/skills"],
        }),
        // TRAE CLI loads `<id>/SKILL.md` bundles — never a flat `<id>.md` —
        // from `<TRAE_HOME>/skills` and the shared `~/.agents/skills` store,
        // plus `.trae/skills` and `.agents/skills` in a trusted workspace.
        // Verified against 0.209.1 by planting one skill in each candidate
        // directory: exactly those four appeared in the catalog it sends the
        // model, while `.codex/skills`, `.claude/skills` and the flat file
        // were ignored. The TRAE-native directory leads so linking targets it
        // without touching the shared store (the pi / Cursor ordering). Note
        // that `~/.trae/skills` is also where the TRAE IDE keeps its skills,
        // so the CLI — and this list — sees those too. Its bundled skills in
        // `<TRAE_HOME>/skills/.system` are left out: the CLI owns them.
        AgentType::Trae => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![
                crate::acp::trae::resolve_trae_home_dir().join("skills"),
                home_dir_or_default().join(".agents").join("skills"),
            ],
            project_rel_dirs: vec![".trae/skills", ".agents/skills"],
        }),
        // Command Code loads `<id>/SKILL.md` bundles — found recursively, never
        // a flat `<id>.md` — from `~/.commandcode/skills` and the shared
        // `~/.agents/skills` store, plus `.commandcode/skills` and
        // `.agents/skills` in the project. Verified against 1.84.0, 1.86.3,
        // 1.88.0, 1.88.1, 1.88.2 and 1.88.4 by planting one skill in each candidate
        // directory: exactly those four reached the session's commands, while
        // `.claude/skills` (project and user) and the flat file were ignored.
        // The Command Code directory leads so linking targets it without
        // touching the shared store (the TRAE CLI ordering); on a name clash
        // Command Code prefers it too.
        AgentType::CommandCode => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![
                crate::acp::command_code::command_code_home_dir().join("skills"),
                home_dir_or_default().join(".agents").join("skills"),
            ],
            project_rel_dirs: vec![".commandcode/skills", ".agents/skills"],
        }),
        // The skills a ZCode session can use are the ones the official ZCode
        // runtime (`zcode app-server`, which the bridge spawns) loads — not the
        // bridge's own `$name` command list. The runtime's roots are
        // `resolveDefaultSkillRoots` in apps/zcode-cli/packages/adapters/src/
        // skills/roots.ts (read at the 0.16.9 and 0.17.0 sources): user
        // `<os home>/.zcode/skills` then `<os home>/.agents/skills`, and for
        // every directory from the cwd up to the Git worktree root,
        // `<dir>/.zcode/skills` then `<dir>/.agents/skills`, plus enabled
        // plugin caches, which stay ZCode's. Bundles only (`<id>/SKILL.md`).
        // [`project_skill_bases`] walks the same project folders.
        //
        // The OS home is what Node's `os.homedir()` answers, which on Windows
        // is `USERPROFILE`, not the profile folder `dirs::home_dir()` asks the
        // OS for ([`inherited_node_home_dir`]). It is never `ZCODE_HOME`: no
        // runtime caller passes a home directory to that function, and the
        // bridge hands `ZCODE_HOME` to the runtime only as its data root
        // (`ZCODE_DATA_BASE_DIR`, and only when the path ends in `.zcode`),
        // which the skill roots do not use. The bridge's command list reads
        // `$ZCODE_HOME/skills` instead, so with `ZCODE_HOME` pointing anywhere
        // but `~/.zcode`, a skill installed there would be offered as a
        // command that none of the runtime's default roots contains.
        //
        // `.zcode/skills` leads both pairs. It is where ZCode's own settings
        // create skills, global and project alike; the runtime prefers it over
        // `.agents/skills` in the same folder, so with a copy in each, the one
        // listed and edited here is the one ZCode uses; and installing there
        // leaves the shared store, which other agents read, alone. Of the
        // project folders, the bridge's command list reads only the cwd's
        // `.agents/skills`, so project skills created here are not offered as
        // commands, though the runtime loads them. Codeg runs the agent in the
        // session cwd, which is what both the bridge and the runtime scan from.
        AgentType::ZCode => {
            let home = inherited_node_home_dir();
            Some(SkillStorageSpec {
                kind: SkillStorageKind::SkillDirectoryOnly,
                global_dirs: vec![
                    home.join(".zcode").join("skills"),
                    home.join(".agents").join("skills"),
                ],
                project_rel_dirs: vec![".zcode/skills", ".agents/skills"],
            })
        }
        // GitHub Copilot loads `<id>/SKILL.md` bundles from its own home and the
        // shared `~/.agents/skills` store (which it leaves out when
        // `COPILOT_HOME` is set), and from `.github/skills`, `.agents/skills`
        // and `.claude/skills` in the project (its docs and changelog, 1.0.129).
        // Its own directories lead in both scopes, so linking leaves the shared
        // ones alone.
        AgentType::Copilot => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![
                crate::parsers::copilot::resolve_copilot_home_dir().join("skills"),
                home_dir_or_default().join(".agents").join("skills"),
            ],
            project_rel_dirs: vec![".github/skills", ".agents/skills", ".claude/skills"],
        }),
        // MiniMax Code's native profile roots and external skill discovery are
        // CLI-owned; do not install into a different profile than the launch
        // env selects.
        AgentType::MiniMaxCode => None,
        // codeg cannot detect where an arbitrary ACP agent loads skills from,
        // so custom agents are gated on the user's own declaration: that the
        // agent reads the shared `.agents/skills` store (the cross-agent
        // convention OpenCode, Gemini, Cline, Codex, pi, and Cursor already
        // follow), that it reads a dedicated directory of its own, or both.
        // The dedicated directory is listed first so linking targets it
        // without cross-agent side effects on the shared store — the same
        // ordering rationale as pi and Cursor. Undeclared (or deleted) agents
        // return `None`, which is also the gate that keeps them out of the
        // experts / office / science matrices (`supported_agents` derives from
        // this function). The dedicated path was normalized to absolute at
        // save time; a non-absolute value (a hand-edited database) is ignored
        // rather than resolved against an arbitrary working directory.
        AgentType::Custom(id) => {
            let decl = crate::acp::custom_registry::skills_decl(id);
            let mut global_dirs = Vec::new();
            if let Some(dir) = decl
                .dir
                .map(std::path::Path::new)
                .filter(|p| p.is_absolute())
            {
                global_dirs.push(dir.to_path_buf());
            }
            if decl.shared_store {
                global_dirs.push(home_dir_or_default().join(".agents").join("skills"));
            }
            if global_dirs.is_empty() {
                None
            } else {
                Some(SkillStorageSpec {
                    kind: SkillStorageKind::SkillDirectoryOnly,
                    global_dirs,
                    // Only the shared convention has a project-local layout;
                    // a dedicated directory is global by definition.
                    project_rel_dirs: if decl.shared_store {
                        vec![".agents/skills"]
                    } else {
                        vec![]
                    },
                })
            }
        }
    }
}

pub fn validate_skill_id(raw: &str) -> Result<String, AcpError> {
    let id = raw.trim();
    if id.is_empty() {
        return Err(AcpError::protocol("skill id cannot be empty"));
    }
    if id.starts_with('.') {
        return Err(AcpError::protocol("skill id cannot start with a dot (.)"));
    }
    if id.contains('/') || id.contains('\\') || id.contains("..") {
        return Err(AcpError::protocol(
            "skill id cannot contain path separators",
        ));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return Err(AcpError::protocol(
            "skill id can only include letters, numbers, '-', '_' and '.'",
        ));
    }
    Ok(id.to_string())
}

pub fn scoped_skill_dirs(
    agent_type: AgentType,
    scope: AgentSkillScope,
    workspace_path: Option<&str>,
) -> Result<Vec<PathBuf>, AcpError> {
    let spec = skill_storage_spec(agent_type).ok_or_else(|| {
        AcpError::protocol(format!(
            "{agent_type} skills are not supported in Settings yet"
        ))
    })?;

    match scope {
        AgentSkillScope::Global => Ok(spec.global_dirs),
        AgentSkillScope::Project => {
            let workspace = workspace_path
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .ok_or_else(|| {
                    AcpError::protocol("workspace_path is required for project scoped skills")
                })?;
            Ok(project_skill_dirs(agent_type, &spec, workspace))
        }
    }
}

/// Every directory an agent's PROJECT-scoped skills are read from, in the
/// order it reads them: its `project_rel_dirs`, in their declared order, under
/// each base [`project_skill_bases`] names, nearest base first. The first one
/// is where a new project skill goes.
pub fn project_skill_dirs(
    agent_type: AgentType,
    spec: &SkillStorageSpec,
    workspace: &str,
) -> Vec<PathBuf> {
    project_skill_bases(agent_type, workspace)
        .iter()
        .flat_map(|base| {
            spec.project_rel_dirs
                .iter()
                .map(move |relative| base.join(relative))
        })
        .collect()
}

/// The directories an agent's PROJECT-relative skill dirs hang off, nearest
/// first.
///
/// Normally just the workspace itself. DeepSeek and Kimi Code use one other
/// directory instead: both walk up from the session cwd to the nearest ancestor
/// containing `.git` before joining their project-relative skill dirs, falling
/// back to the cwd when they reach the filesystem root — DeepSeek in
/// `dsh-skill-filesystem`'s `findProjectRoot`, Kimi in
/// `features/skill/catalog/skillRoots.ts`'s `projectRoots` →
/// `findUpwardRoot(workDir, ".git", exists)`. Opening a subdirectory of a repo
/// as the workspace would otherwise make codeg create and list
/// `<subdir>/.dsh/skills` / `<subdir>/.kimi-code/skills` — a directory the agent
/// never scans, so the skill would simply never load, with nothing on screen
/// saying so.
///
/// Kimi's half was confirmed live: `kimi acp` launched with `cwd` at
/// `<repo>/sub` advertised the skills under `<repo>/.kimi-code/skills` and
/// `<repo>/.agents/skills` and ignored the ones under `<repo>/sub/...`.
///
/// ZCode scans every directory on that walk: `resolveProjectSkillDirectories`
/// in its runtime's `skills/roots.ts` returns each one from the cwd up to the
/// nearest ancestor containing `.git`, the cwd first, and the cwd alone when no
/// ancestor has one. A skill it loads from a parent folder is then listed and
/// edited where it is, and the copy listed for an id is the one the runtime
/// ranks first among its project folders. It loads a skill by its declared
/// `name`, though, and ranks user skills above project ones.
///
/// `.git` is matched as a plain path, file or directory: in a linked worktree
/// (which codeg creates routinely) it is a FILE, and all three upstreams'
/// existence probes (`pathExists` / `stat`) accept that too.
pub(super) fn project_skill_bases(agent_type: AgentType, workspace: &str) -> Vec<PathBuf> {
    let workspace = PathBuf::from(workspace);
    let every_level = match agent_type {
        AgentType::DeepSeek | AgentType::KimiCode => false,
        AgentType::ZCode => true,
        _ => return vec![workspace],
    };
    let mut walked = Vec::new();
    let mut current = workspace.as_path();
    loop {
        walked.push(current.to_path_buf());
        if current.join(".git").exists() {
            return if every_level {
                walked
            } else {
                vec![current.to_path_buf()]
            };
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent,
            _ => return vec![workspace.clone()],
        }
    }
}

pub(super) fn is_markdown_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("md"))
        .unwrap_or(false)
}

pub(super) fn skill_name_from_id(id: &str) -> String {
    id.to_string()
}

/// Best-effort extraction of a one-line skill description from a markdown
/// file's YAML frontmatter. Prefers `short-description` (commonly nested under
/// a `metadata:` block) and falls back to a top-level `description`. Only the
/// first 4 KiB is read; frontmatter always fits, and skill bodies can be large.
pub fn read_skill_description(content_path: &Path) -> Option<String> {
    use std::io::Read;
    let mut file = fs::File::open(content_path).ok()?;
    let mut buf = [0u8; 4096];
    let n = file.read(&mut buf).ok()?;
    let head = std::str::from_utf8(&buf[..n]).ok()?;

    let mut lines = head.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }

    let mut short: Option<String> = None;
    let mut long: Option<String> = None;
    for line in lines {
        let trimmed_end = line.trim_end();
        if trimmed_end == "---" || trimmed_end == "..." {
            break;
        }
        let is_top_level = !line.starts_with(|c: char| c.is_whitespace());
        let stripped = line.trim();

        // `short-description` is allowed at any indent so it resolves when
        // nested under `metadata:` (Codex's `.system` skills follow this).
        if short.is_none() {
            if let Some(rest) = stripped.strip_prefix("short-description:") {
                if let Some(val) = parse_frontmatter_scalar(rest) {
                    short = Some(val);
                    break;
                }
            }
        }
        // `description` is only honored at the top level to avoid colliding
        // with unrelated nested `description:` keys.
        if is_top_level && long.is_none() {
            if let Some(rest) = line.strip_prefix("description:") {
                if let Some(val) = parse_frontmatter_scalar(rest) {
                    long = Some(val);
                }
            }
        }
    }
    short.or(long)
}

/// Read a single-line YAML scalar (with optional matching quotes). Returns
/// `None` for empty values or block-scalar markers (`|` / `>`) we can't span.
pub(super) fn parse_frontmatter_scalar(rest: &str) -> Option<String> {
    let val = rest.trim();
    if val.starts_with('|') || val.starts_with('>') {
        return None;
    }
    let unquoted = val
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(val)
        .trim();
    if unquoted.is_empty() {
        None
    } else {
        Some(unquoted.to_string())
    }
}

pub fn build_skill_item(
    id: String,
    scope: AgentSkillScope,
    layout: AgentSkillLayout,
    path: PathBuf,
) -> AgentSkillItem {
    let description = read_skill_description(&skill_content_path(layout, &path));
    AgentSkillItem {
        name: skill_name_from_id(&id),
        id,
        scope,
        layout,
        path: path.to_string_lossy().to_string(),
        description,
        read_only: false,
        // Filled in by `crate::skills::world::annotate_items` where a listing
        // is served.
        link_target: None,
        owner: crate::acp::types::AgentSkillOwner::Agent,
        pack: None,
        codeg_copy: false,
        plugin: None,
    }
}

/// Codex ships a handful of built-in skills under `~/.codex/skills/.system/`
/// (imagegen, skill-creator, etc.). We scan that directory so users see
/// these in the `$` autocomplete and the Skills settings list — but any
/// write to those files would clobber the CLI's own assets.
pub fn is_read_only_skill_path(agent_type: AgentType, skill_path: &Path) -> bool {
    let ro_root = match agent_type {
        AgentType::Codex => codex_home_dir().join("skills").join(".system"),
        // Cursor's bundled builtin skills; the CLI restores them on update,
        // so editing/deleting through codeg would silently be undone.
        AgentType::Cursor => home_dir_or_default().join(".cursor").join("skills-cursor"),
        // `dsh-skill-filesystem` sets `skipSystem` on the `$DSH_HOME/skills`
        // root, so anything under `.system/` there belongs to the DeepSeek
        // Harness product CLI, not to the user — never write through it.
        AgentType::DeepSeek => crate::parsers::deepseek::resolve_dsh_home_dir()
            .join("skills")
            .join(".system"),
        _ => return false,
    };
    skill_path.starts_with(&ro_root)
}

pub fn skill_content_path(layout: AgentSkillLayout, skill_path: &Path) -> PathBuf {
    match layout {
        AgentSkillLayout::SkillDirectory => skill_path.join("SKILL.md"),
        AgentSkillLayout::MarkdownFile => skill_path.to_path_buf(),
    }
}

/// Symlink-safe removal: if `path` is a symlink (to a file or directory),
/// only the link itself is removed. Otherwise directories are removed
/// recursively and files are unlinked. This prevents `remove_dir_all` from
/// accidentally wiping the contents of a symlink target — which is critical
/// for the Experts feature where agent skill dirs may contain symlinks into
/// the central `~/.codeg/skills/` store.
pub fn remove_skill_entry(path: &Path) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    let file_type = meta.file_type();

    #[cfg(windows)]
    let is_reparse_point = {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    };

    if file_type.is_symlink() {
        #[cfg(windows)]
        {
            // Directory symlinks on Windows require remove_dir.
            return match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                    fs::remove_dir(path)
                }
                Err(err) => Err(err),
            };
        }

        #[cfg(not(windows))]
        {
            return fs::remove_file(path);
        }
    }

    if file_type.is_dir() {
        #[cfg(windows)]
        {
            // Junctions are directory reparse points; remove only the link.
            if is_reparse_point {
                return fs::remove_dir(path);
            }
        }
        return fs::remove_dir_all(path);
    }

    fs::remove_file(path)
}

pub fn list_skills_from_dir(
    scope: AgentSkillScope,
    dir: &Path,
    kind: SkillStorageKind,
) -> Result<Vec<AgentSkillItem>, AcpError> {
    if !dir.exists() {
        return Ok(Vec::new());
    }

    let entries = fs::read_dir(dir)
        .map_err(|e| AcpError::protocol(format!("failed to read skills directory: {e}")))?;

    let mut by_id: BTreeMap<String, AgentSkillItem> = BTreeMap::new();
    for entry in entries {
        let entry = match entry {
            Ok(value) => value,
            Err(_) => continue,
        };
        let path = entry.path();
        let file_name = entry.file_name();
        let id = file_name.to_string_lossy().to_string();

        if path.is_dir()
            && matches!(
                kind,
                SkillStorageKind::SkillDirectoryOnly
                    | SkillStorageKind::SkillDirectoryOrMarkdownFile
            )
        {
            let skill_doc = path.join("SKILL.md");
            if !skill_doc.is_file() {
                continue;
            }
            by_id.insert(
                id.clone(),
                build_skill_item(id, scope, AgentSkillLayout::SkillDirectory, path),
            );
            continue;
        }

        if path.is_file()
            && matches!(kind, SkillStorageKind::SkillDirectoryOrMarkdownFile)
            && is_markdown_file(&path)
        {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_string)
                .unwrap_or_else(|| id.clone());
            if by_id.contains_key(&stem) {
                continue;
            }
            by_id.insert(
                stem.clone(),
                build_skill_item(stem, scope, AgentSkillLayout::MarkdownFile, path),
            );
        }
    }

    Ok(by_id.into_values().collect())
}

pub(super) fn locate_existing_skill(
    dir: &Path,
    kind: SkillStorageKind,
    skill_id: &str,
    scope: AgentSkillScope,
) -> Option<AgentSkillItem> {
    if matches!(
        kind,
        SkillStorageKind::SkillDirectoryOnly | SkillStorageKind::SkillDirectoryOrMarkdownFile
    ) {
        let skill_dir = dir.join(skill_id);
        if skill_dir.is_dir() && skill_dir.join("SKILL.md").is_file() {
            return Some(build_skill_item(
                skill_id.to_string(),
                scope,
                AgentSkillLayout::SkillDirectory,
                skill_dir,
            ));
        }
    }

    if matches!(kind, SkillStorageKind::SkillDirectoryOrMarkdownFile) {
        let file_path = dir.join(format!("{skill_id}.md"));
        if file_path.is_file() {
            return Some(build_skill_item(
                skill_id.to_string(),
                scope,
                AgentSkillLayout::MarkdownFile,
                file_path,
            ));
        }
    }

    None
}

pub fn locate_existing_skill_across_dirs(
    dirs: &[PathBuf],
    kind: SkillStorageKind,
    skill_id: &str,
    scope: AgentSkillScope,
) -> Option<AgentSkillItem> {
    for dir in dirs {
        if let Some(found) = locate_existing_skill(dir, kind, skill_id, scope) {
            return Some(found);
        }
    }
    None
}
