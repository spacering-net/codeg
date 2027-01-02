pub mod acp_native;
mod agent_env;
pub mod antigravity;
pub mod claude;
mod claude_rewind;
pub mod cline;
pub mod codebuddy;
pub mod codex;
pub mod codex_agent_message_text;
pub mod codex_code_mode;
mod codex_desktop_attachments;
pub mod codex_async_questions;
mod codex_file_citations;
mod codex_heartbeat;
pub mod copilot;
pub mod cursor;
pub mod deepseek;
pub mod gemini;
pub mod grok;
pub mod hermes;
mod jsonl_file;
pub mod kimi_code;
pub mod kiro;
pub mod openclaw;
pub mod opencode;
mod opencode_context_window;
pub mod pi;
pub mod qoder;
mod summary_cache;
mod trae_usage;
pub mod zcode;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub use agent_env::{AgentEnv, AgentEnvs};

/// A root of external agent-CLI transcript data, archived under
/// `external/<agent>/` by the optional "include conversation content" toggle.
/// These paths are owned by the respective CLIs — codeg only reads them.
#[derive(Clone)]
pub struct ExternalSource {
    /// Stable directory name inside the archive (`external/<agent>/`).
    pub agent: &'static str,
    /// Live source path (a directory, or a single file when `is_file`).
    pub root: PathBuf,
    pub is_file: bool,
    /// This source's `.db` and `.sqlite` files are SQLite databases owned by the
    /// agent CLI.
    ///
    /// Backup then snapshots each one with a read-only page copy — never
    /// `VACUUM` (it renumbers implicit rowids, and we cannot audit a
    /// third-party schema for tables that treat rowid as a key) and never a
    /// read-write open (that runs WAL recovery inside someone else's live
    /// store). Exactly one self-contained file per database enters the
    /// archive, never a `-wal`/`-shm`; restore deletes the live sidecars
    /// before the rename so a stale WAL can never be replayed onto a database
    /// it does not belong to. See `commands::backup::external`.
    pub sqlite: bool,
    /// When `Some`, only entries whose first path component (relative to
    /// `root`) is in this allowlist are archived. Used to keep the backup to
    /// transcript/session data and exclude sibling credential/config/cache
    /// files in shared base dirs (e.g. `~/.gemini/oauth_creds.json`). `None`
    /// means the whole root is already transcript-scoped.
    pub include_top: Option<&'static [&'static str]>,
    /// The append-only JSONL indexes among this source's files. Restore
    /// merges one into the live copy instead of skipping or replacing it —
    /// see [`AppendOnlyIndex`].
    pub indexes: &'static [AppendOnlyIndex],
}

/// A file the agent CLI only ever appends to, one JSON object per line, the
/// newest usable line for a key winning (codex's `session_index.jsonl`,
/// kimi's).
///
/// The live copy usually exists when a backup is restored — every session the
/// CLI created since is in it — so neither conflict policy fits a whole-file
/// restore: skipping drops the restored sessions' lines, replacing drops every
/// line written since the backup. Restore appends the backup's lines for the
/// keys the live copy lacks instead (`commands::backup::external`).
#[derive(Clone, Copy, Debug)]
pub struct AppendOnlyIndex {
    /// Path relative to the source's [`ExternalSource::restore_base`],
    /// `/`-separated.
    pub path: &'static str,
    /// The string field naming the record a line describes.
    pub key: &'static str,
    /// The string field a line exists to set.
    pub value: &'static str,
    /// Whether a value is one the index's reader acts on — the reader's own
    /// test, so the merge and the reader agree on every line. A line the
    /// reader skips (an empty name, say) never counts as a key's newest line.
    pub usable: fn(&str) -> bool,
}

impl ExternalSource {
    /// The base directory a `external/<agent>/<rest>` entry restores under.
    /// For file sources that is the file's parent; for dir sources, the root.
    pub fn restore_base(&self) -> PathBuf {
        if self.is_file {
            self.root
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| self.root.clone())
        } else {
            self.root.clone()
        }
    }
}

/// Enumerate every external transcript source, resolved against the current
/// environment (honoring `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, etc.). Sources
/// whose root does not exist are still listed; callers skip missing roots.
pub fn external_transcript_sources() -> Vec<ExternalSource> {
    let mut sources = vec![
        ExternalSource {
            agent: "claude",
            root: claude::resolve_claude_config_dir().join("projects"),
            is_file: false,
            sqlite: false,
            include_top: None,
            indexes: &[],
        },
        ExternalSource {
            agent: "codex",
            root: codex::resolve_codex_home_dir().join("sessions"),
            is_file: false,
            sqlite: false,
            include_top: None,
            indexes: &[],
        },
        ExternalSource {
            // Every thread name — a `/rename`, or the title codex-acp
            // generates — lives only in `~/.codex/session_index.jsonl`, never
            // in a rollout (`parsers::codex::load_thread_name_index`), so
            // without it a restored session reads as its first prompt.
            //
            // A SEPARATE source rather than re-rooting the one above at
            // `~/.codex`: `agent` is the restore key, and every archive made
            // so far holds its rollouts relative to `sessions/`. Under an
            // allowlist at the new root those would map to nothing and be
            // dropped on restore without a word.
            agent: "codex-session-index",
            root: codex::resolve_codex_home_dir().join("session_index.jsonl"),
            is_file: true,
            sqlite: false,
            include_top: None,
            indexes: &[AppendOnlyIndex {
                path: "session_index.jsonl",
                key: "id",
                value: "thread_name",
                usable: codex::is_usable_thread_name,
            }],
        },
        ExternalSource {
            // Gemini's base dir mixes transcripts with credentials/config; only
            // pack the transcript/session subtrees, never `oauth_creds.json` etc.
            agent: "gemini",
            root: gemini::resolve_gemini_base_dir(),
            is_file: false,
            sqlite: false,
            include_top: Some(&["tmp", "history", "projects.json"]),
            indexes: &[],
        },
        ExternalSource {
            // cline 3.x keeps transcripts in `sessions/` and indexes them in
            // the live SQLite store `db/sessions.db`; `state/` + `tasks/` are
            // the pre-3.x layout, still read by the parser. Everything else
            // under the same base dir is credentials and machine state —
            // `secrets.json`, `settings/`, `cache/`, `locks/` — so the
            // allowlist is what keeps a backup from carrying API keys.
            //
            // `sqlite: true` because of `db/`: archiving a live store as plain
            // files would pack its main file next to a `-wal` written at
            // another moment, which is a corrupt store on restore.
            agent: "cline",
            root: cline::cline_data_dir(),
            is_file: false,
            sqlite: true,
            include_top: Some(&["sessions", "db", "state", "tasks"]),
            indexes: &[],
        },
        ExternalSource {
            // The default file even when `$OPENCODE_DB` moves the database the
            // history is read from: the archive keys this entry by file name,
            // and only a database's name is snapshotted as SQLite.
            agent: "opencode",
            root: opencode::resolve_opencode_base_dir().join(opencode::OPENCODE_DB_FILE),
            is_file: true,
            sqlite: true,
            include_top: None,
            indexes: &[],
        },
        ExternalSource {
            // Hermes self-manages its session store at `~/.hermes/state.db`.
            // `sqlite: true` is what makes the backup carry the frames that
            // only exist in the WAL: the store is page-copied through a
            // read-only connection into one self-contained archive entry,
            // rather than the raw main file being copied and its WAL dropped.
            agent: "hermes",
            root: hermes::resolve_hermes_home_dir().join("state.db"),
            is_file: true,
            sqlite: true,
            include_top: None,
            indexes: &[],
        },
        ExternalSource {
            // CodeBuddy stores its JSONL transcripts under
            // `~/.codebuddy/projects` — Claude Code's directory layout, but an
            // OpenAI Agents-SDK item record schema (see `parsers::codebuddy`).
            agent: "codebuddy",
            root: codebuddy::resolve_codebuddy_config_dir().join("projects"),
            is_file: false,
            sqlite: false,
            include_top: None,
            indexes: &[],
        },
        ExternalSource {
            // Kimi Code keeps a directory-per-session transcript store under
            // `~/.kimi-code/sessions/` plus a `session_index.jsonl` (the only
            // source of each session's working directory). Archive both, but
            // allowlist them so the sibling `config.toml` / `credentials/` /
            // `oauth/` are excluded (see `parsers::kimi_code`).
            agent: "kimi-code",
            root: kimi_code::resolve_kimi_code_home_dir(),
            is_file: false,
            sqlite: false,
            include_top: Some(&["sessions", "session_index.jsonl"]),
            indexes: &[AppendOnlyIndex {
                path: "session_index.jsonl",
                key: "sessionId",
                value: "workDir",
                usable: kimi_code::is_usable_work_dir,
            }],
        },
        ExternalSource {
            // Grok keeps a directory-per-session transcript store under
            // `~/.grok/sessions/<encoded-cwd>/<uuid>/` (relocatable via
            // `GROK_HOME`). `resolve_grok_home_dir()` points at `~/.grok`, so
            // scope the archive to the `sessions/` subtree — never the sibling
            // `auth.json` / `config.toml` / `bin/` under the same home.
            agent: "grok",
            root: grok::resolve_grok_home_dir().join("sessions"),
            is_file: false,
            sqlite: false,
            include_top: None,
            indexes: &[],
        },
        ExternalSource {
            // Cursor keeps a SQLite blob store per chat under
            // `~/.cursor/chats/<md5-of-cwd>/<uuid>/store.db`, and one per ACP
            // session under `~/.cursor/acp-sessions/<uuid>/store.db` (both
            // relocatable via `CURSOR_CONFIG_DIR`). Allowlist exactly those
            // two subtrees — never the sibling `cli-config.json` / `mcp.json`
            // / IDE state under the same home.
            agent: "cursor",
            root: cursor::resolve_cursor_config_dir(),
            is_file: false,
            sqlite: true,
            include_top: Some(&["chats", "acp-sessions"]),
            indexes: &[],
        },
        ExternalSource {
            // pi writes one JSONL per session under `~/.pi/agent/sessions/`
            // (relocatable via `PI_CODING_AGENT_SESSION_DIR` /
            // `PI_CODING_AGENT_DIR`). `resolve_pi_sessions_dir()` already points
            // at the `sessions/` subtree, so sibling credentials (`auth.json`,
            // `models.json`) under `~/.pi/agent` are never archived.
            agent: "pi",
            root: pi::resolve_pi_sessions_dir(),
            is_file: false,
            sqlite: false,
            include_top: None,
            indexes: &[],
        },
        ExternalSource {
            // DeepSeek Harness (deepseek-acp) keeps a directory-per-session
            // log store under `~/.dsh/sessions/<munged-cwd>/<uuid>/`
            // (relocatable via `DEEPSEEK_ACP_SESSIONS_ROOT` / `DSH_HOME`).
            // The resolver already points at the `sessions/` subtree, so the
            // sibling `.credentials.yaml` under `~/.dsh` is never archived.
            agent: "deepseek",
            root: deepseek::resolve_deepseek_sessions_root(),
            is_file: false,
            sqlite: false,
            include_top: None,
            indexes: &[],
        },
        ExternalSource {
            // Since deepseek-acp 0.6.0 a prompt can carry images, and the log
            // keeps only a `sha256:` reference — the pixels live in the
            // content-addressed store at `$DSH_HOME/attachments/v1/objects/`.
            // Without this source a backup restores every image as the
            // `[image …]` placeholder `parsers::deepseek` falls back to, which
            // is unrecoverable: the bytes exist nowhere else.
            //
            // A SEPARATE source rather than widening the one above, for two
            // reasons. `DEEPSEEK_ACP_SESSIONS_ROOT` relocates the logs
            // INDEPENDENTLY of `DSH_HOME`, so re-rooting both at `$DSH_HOME`
            // would silently stop archiving the logs of any deployment that
            // uses it. And `agent` is the restore key — `map_external_to_target`
            // resolves `external/<agent>/…` by `find(|s| s.agent == agent)`, so
            // two sources sharing a name would restore this one's entries under
            // the sessions root.
            //
            // Scoped to `objects/`: the siblings are `tmp/` (upload staging)
            // and `request-images/` (per-provider re-encodings derived from
            // `objects/`), neither of which is conversation content, and both
            // of which the agent rebuilds on demand.
            agent: "deepseek-attachments",
            root: deepseek::resolve_deepseek_attachments_root(),
            is_file: false,
            sqlite: false,
            include_top: Some(&["objects"]),
            indexes: &[],
        },
        ExternalSource {
            // Qoder keeps one JSONL per session under
            // `~/.qoder/projects/<encoded-cwd>/<sessionId>.jsonl` (relocatable
            // via `QODER_CONFIG_DIR`). The resolver already points at the
            // `projects/` subtree, so the sibling `settings.json` /
            // `security/` / `cache/` under `~/.qoder` are never archived.
            agent: "qoder",
            root: qoder::resolve_qoder_config_dir().join("projects"),
            is_file: false,
            sqlite: false,
            include_top: None,
            indexes: &[],
        },
        ExternalSource {
            // Antigravity CLI (`agy acp`) 把会话轨迹存放在
            // `<GEMINI_HOME>/antigravity-cli/conversations/<id>.db`。
            // 根目录仅指向 `conversations` 子目录而非 `antigravity-cli` 本身，
            // 避免将同级凭据、缓存或设置文件打进备份包。
            //
            // The CLI's shared `conversation_summaries.db` is deliberately NOT
            // archived: it indexes every conversation, so a whole-file restore
            // either skips the restored sessions' rows or replaces the rows of
            // sessions created since the backup. Nothing needs it — each
            // trajectory `.db` records its own workspace in
            // `trajectory_metadata_blob`, which the parser reads.
            agent: "antigravity",
            root: antigravity::resolve_antigravity_sessions_dir(),
            is_file: false,
            sqlite: true,
            include_top: None,
            indexes: &[],
        },
        ExternalSource {
            // Sessions the standalone `agy_acp_server` wrote under
            // `<GEMINI_HOME>/antigravity-acp/conversations` (`.db` + `.meta`).
            // codeg still lists them and copies each into the CLI's tree only
            // when it is reopened, so one never reopened lives here alone and
            // must still reach a backup. As above, the root is `conversations`
            // and never `antigravity-acp`, whose siblings are the old server's
            // OAuth token files. Restores back into the legacy tree, which the
            // parser keeps reading.
            agent: "antigravity-acp",
            root: antigravity::resolve_antigravity_legacy_sessions_dir(),
            is_file: false,
            sqlite: true,
            include_top: None,
            indexes: &[],
        },
        ExternalSource {
            // Kiro keeps each session as `<id>.jsonl` (event log) + `<id>.json`
            // (metadata) under `<KIRO_HOME>/sessions/cli/` (default
            // `~/.kiro/...`). The root is the `sessions/` subtree, never
            // `<KIRO_HOME>` itself, whose `settings/`, `agents/` and MCP config
            // are the user's configuration, not conversation content.
            agent: "kiro",
            root: kiro::resolve_kiro_sessions_root(),
            is_file: false,
            sqlite: false,
            include_top: None,
            indexes: &[],
        },
        ExternalSource {
            // GitHub Copilot keeps a directory per session under
            // `<COPILOT_HOME>/session-state/` (default `~/.copilot/...`), its
            // `events.jsonl` and `workspace.yaml` among them. Never the home
            // itself, whose `config.json` can hold a login.
            agent: "copilot",
            root: copilot::resolve_copilot_sessions_root(),
            is_file: false,
            sqlite: false,
            include_top: None,
            indexes: &[],
        },
    ];
    if let Some(home) = dirs::home_dir() {
        sources.push(ExternalSource {
            agent: "openclaw",
            root: home.join(".openclaw").join("agents"),
            is_file: false,
            sqlite: false,
            include_top: None,
            indexes: &[],
        });
    }
    // ZCode's conversations are in one database, and the texts too long for it in a
    // folder. Never what is around them: its configuration can hold keys.
    let var = |name: &str| std::env::var(name).ok();
    if let Some(root) = zcode::database(var) {
        sources.push(ExternalSource {
            agent: "zcode",
            root,
            is_file: true,
            sqlite: true,
            include_top: None,
            indexes: &[],
        });
    }
    if let Some(root) = zcode::artifacts(var) {
        sources.push(ExternalSource {
            agent: "zcode-artifacts",
            root,
            is_file: false,
            sqlite: false,
            include_top: None,
            indexes: &[],
        });
    }
    sources
}

use chrono::{DateTime, Utc};
use regex::Regex;

use crate::models::{
    AgentType, ContentBlock, ConversationDetail, ConversationSummary, MessageTurn, SessionStats,
    TurnRole, TurnUsage,
};

#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Database error: {0}")]
    Db(#[from] sea_orm::DbErr),
    #[error("Conversation not found: {0}")]
    ConversationNotFound(String),
    #[error("Invalid data: {0}")]
    InvalidData(String),
}

pub trait AgentParser {
    fn list_conversations(&self) -> Result<Vec<ConversationSummary>, ParseError>;
    fn get_conversation(&self, conversation_id: &str) -> Result<ConversationDetail, ParseError>;

    /// Whether the AGENT'S OWN record of `conversation_id` holds `needle`
    /// verbatim — read raw, before anything strips codeg's internal frames
    /// out of it. The personal agent's ledger asks it for a send's operation
    /// id: found, the agent received that prompt (`personal_agent::ledger`).
    ///
    /// `None` when there is no such record to ask: the parser reads codeg's
    /// own transcript (written before the prompt went out, so it proves
    /// nothing), or the session's file cannot be found. Only parsers over a
    /// store the agent writes itself answer.
    fn own_record_contains(&self, _conversation_id: &str, _needle: &str) -> Option<bool> {
        None
    }

    /// [`Self::read_events`] for a reader that shows no pictures (the search):
    /// the same items under the same ids. A picture that has data has some here
    /// too, but a parser may leave it less than the whole, which is most of what
    /// a long conversation with pictures takes; a tool's output that quotes it
    /// then quotes that. Default: the whole.
    fn read_events_without_images(
        &self,
        conversation_id: &str,
        segment: &str,
    ) -> Result<Vec<crate::history_events::AgentEvent>, ParseError> {
        self.read_events(conversation_id, segment)
    }

    /// The conversation as normalized events. Default: `get_conversation`,
    /// then every turn's blocks through `NativeIds` + `NoHooks` (positional
    /// within the detail). Parsers override it to use their `UnifiedMessage`
    /// list and scheme.
    fn read_events(
        &self,
        conversation_id: &str,
        segment: &str,
    ) -> Result<Vec<crate::history_events::AgentEvent>, ParseError> {
        let detail = self.get_conversation(conversation_id)?;
        let kind = detail.summary.agent_type;
        Ok(crate::history_events::events_from_turns(
            kind,
            segment,
            conversation_id,
            &detail.turns,
            &crate::history_events::NativeIds { kind },
            &crate::history_events::NoHooks,
        ))
    }
}

/// Whether the file at `path` holds `needle` on one of its lines, read line by
/// line so a long transcript is never held whole. `None` when it cannot be
/// read.
pub fn file_lines_contain(path: &Path, needle: &str) -> Option<bool> {
    use std::io::BufRead;
    let file = std::fs::File::open(path).ok()?;
    for line in std::io::BufReader::new(file).split(b'\n') {
        let line = line.ok()?;
        if line
            .windows(needle.len().max(1))
            .any(|w| w == needle.as_bytes())
        {
            return Some(true);
        }
    }
    Some(false)
}

/// The JSON document `file` is, from its first byte on, parsed as it is read:
/// its text is never held next to what it becomes.
pub(crate) fn read_json<T: serde::de::DeserializeOwned>(
    mut file: &std::fs::File,
) -> Result<T, ParseError> {
    std::io::Seek::rewind(&mut file)?;
    Ok(serde_json::from_reader(std::io::BufReader::new(file))?)
}

/// What a picture's `data` is kept as where no picture is shown
/// ([`AgentParser::read_events_without_images`]): a name, the same one for the
/// same picture, so what is recorded twice is still seen to be.
pub(crate) fn picture_name(data: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    data.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// The ONE place a history parser is constructed.
///
/// Every caller goes through here so the internal `@agent` routing frame is
/// stripped from every agent's history — not just the one agent whose parser
/// happens to know about it. `codeg-mcp` is injected into every MCP-capable
/// agent, so the frame lands in each of their native transcripts; a per-parser
/// fix would silently miss whichever parser was written next.
///
/// `env` is the environment this agent is launched with — load it with
/// `agent_setting_service::load_agent_env`. Each agent keeps its history where
/// THAT environment points (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, …), and a
/// relocation set in the agent's settings never reaches codeg's own process,
/// so a parser handed [`AgentEnv::inherited`] instead reads the default
/// directory while the agent writes elsewhere (#948).
pub fn build_agent_parser(agent_type: AgentType, env: &AgentEnv) -> Box<dyn AgentParser> {
    let inner: Box<dyn AgentParser> = match agent_type {
        AgentType::ClaudeCode => Box::new(claude::ClaudeParser::for_env(env)),
        AgentType::Codex => Box::new(codex::CodexParser::for_env(env)),
        AgentType::OpenCode => Box::new(opencode::OpenCodeParser::for_env(env)),
        AgentType::Gemini => Box::new(gemini::GeminiParser::for_env(env)),
        // This parser reads a fixed `~/.openclaw/agents` and follows no
        // relocation variable at all — not even codeg's own — so `env` has
        // nothing to move for it.
        AgentType::OpenClaw => Box::new(openclaw::OpenClawParser::new()),
        AgentType::Cline => Box::new(cline::ClineParser::for_env(env)),
        AgentType::Hermes => Box::new(hermes::HermesParser::for_env(env)),
        AgentType::CodeBuddy => Box::new(codebuddy::CodeBuddyParser::for_env(env)),
        AgentType::KimiCode => Box::new(kimi_code::KimiCodeParser::for_env(env)),
        AgentType::Pi => Box::new(pi::PiParser::for_env(env)),
        AgentType::Grok => Box::new(grok::GrokParser::for_env(env)),
        AgentType::Cursor => Box::new(cursor::CursorParser::for_env(env)),
        AgentType::DeepSeek => Box::new(deepseek::DeepSeekParser::for_env(env)),
        AgentType::Qoder => Box::new(qoder::QoderParser::for_env(env)),
        AgentType::Antigravity => Box::new(antigravity::AntigravityParser::for_env(env)),
        AgentType::Kiro => Box::new(kiro::KiroParser::for_env(env)),
        AgentType::Copilot => Box::new(copilot::CopilotParser::for_env(env)),
        AgentType::ZCode => Box::new(zcode::recorded::ZCodeHistory::for_env(env)),
        // Custom ACP agents have no native store to reverse-engineer; their
        // history is codeg's own ACP transcript. TRAE CLI takes the same route
        // for message history, but AcpNativeParser enriches those turns from
        // the precise token_usage_record rows in TRAE's native rollouts.
        // Command Code's undocumented session tree remains ACP-only.
        AgentType::Custom(_)
        | AgentType::Trae
        | AgentType::CommandCode
        | AgentType::MiniMaxCode => {
            Box::new(acp_native::AcpNativeParser::for_env(agent_type, env))
        }
    };
    Box::new(RouteSanitized(inner))
}

/// [`build_agent_parser`] for the sessions a conversation has left: each is
/// read from its own record, also when its agent went on from there in another
/// one ([`carried_on_in`]).
pub fn build_left_session_parser(agent_type: AgentType, env: &AgentEnv) -> Box<dyn AgentParser> {
    match agent_type {
        AgentType::ClaudeCode => {
            let parser = claude::ClaudeParser::for_env(env).of_own_transcripts();
            Box::new(RouteSanitized(Box::new(parser)))
        }
        _ => build_agent_parser(agent_type, env),
    }
}

/// The session [`build_agent_parser`]'s parser reads for `session_id` when its
/// agent carried that on in another one (a Claude `/clear`); `None` when it
/// reads `session_id` itself.
pub fn carried_on_in(agent_type: AgentType, env: &AgentEnv, session_id: &str) -> Option<String> {
    match agent_type {
        AgentType::ClaudeCode => claude::clear_rollover(env, session_id),
        _ => None,
    }
}

/// A parser wrapped the way [`build_agent_parser`] wraps every one, for tests
/// that build their parser over a fixture directory.
#[cfg(test)]
pub fn sanitized(inner: impl AgentParser + 'static) -> Box<dyn AgentParser> {
    Box::new(RouteSanitized(Box::new(inner)))
}

/// Removes Codeg's internal prompt frames — the `@agent` and `@assistant`
/// routing frames and the assistant brief — from whatever a parser read back
/// out of an agent's own transcript.
///
/// Only complete frames that re-render byte-for-byte are touched (see
/// [`crate::acp::agent_mentions::strip_internal_frames`]), and the
/// separator that opens one is scrubbed from every prompt at ingress, so
/// look-alike user prose is never eligible. A BLOCK left with no content after
/// stripping carried nothing but the frame and is dropped; a user turn left
/// with no content at all was a transport-only record and is dropped rather
/// than rendered as a phantom turn.
///
/// Not every agent hands the frame back the way it was sent: Antigravity's ACP
/// server joins the prompt's text blocks with a space and replaces each
/// separator with one, so its trajectory holds the frame's body with the
/// separators gone. That form is matched on the body alone and removed here
/// too — which is also why the [`sanitize_text`] trim below is not optional for
/// those agents, since the spaces that replaced the separators survive the
/// strip.
///
/// Dropping the emptied block — not just emptying it — is what keeps an
/// `@`-mention turn from growing a blank band when it is reopened from history.
/// `append_agent_routes` appends the frame as its OWN prompt block, and the
/// parsers that keep one block per recorded text item (claude's
/// `extract_user_content`, `acp_native`'s `prompt_blocks`) therefore hand back
/// `[Text(prose), Text(frame)]`. Emptying the second in place left a zero-height
/// text part that still takes a `space-y-4` gap in the bubble.
///
/// The Codex parser additionally handles route-only records STRUCTURALLY
/// (canonical-channel coverage is positional and cannot be repaired after the
/// fact); this pass is idempotent on top of that.
struct RouteSanitized(Box<dyn AgentParser>);

/// `detail` with the frames taken out of its user turns ([`RouteSanitized`]).
fn without_frames(mut detail: ConversationDetail) -> ConversationDetail {
    let before = detail.turns.len();
    detail.turns.retain_mut(|turn| {
        if !matches!(turn.role, TurnRole::User) {
            return true;
        }
        // A prompt an extension rewrote carries its send id in a
        // `send-ref v1` frame (plan §7.3): read it BEFORE the strip below
        // removes the frame — one per turn, the first one counts. An
        // extension context the agent did not keep byte for byte with its
        // separators (separators eaten, newlines reflowed, wording
        // dropped) is listed in `extension_appended`, in the order it
        // appears, and taken out of the text; one kept whole is stripped
        // silently.
        let mut send_id = None;
        let mut appended = Vec::new();
        turn.blocks.retain_mut(|block| {
            let ContentBlock::Text { text } = block else {
                return true;
            };
            if send_id.is_none() {
                send_id = crate::acp::agent_mentions::send_ref_ids_in(text)
                    .into_iter()
                    .next();
            }
            appended.extend(extension_contexts_not_kept(text));
            let stripped = sanitize_text(text);
            let degraded = take_degraded_frames(text, &mut send_id);
            // Only a block that actually HELD a frame is eligible to go: an
            // empty text block a parser produced for some other reason is
            // left exactly as it was found.
            !((stripped || degraded) && text.trim().is_empty())
        });
        if send_id.is_some() {
            turn.send_id = send_id;
        }
        turn.extension_appended.extend(appended);
        // A turn whose ONLY content was the frame carried no user message.
        !turn.blocks.iter().all(|block| match block {
            ContentBlock::Text { text } => text.trim().is_empty(),
            _ => false,
        })
    });
    // Keep the count the sidebar shows in step with the turns actually
    // rendered; the summary rides along inside the detail.
    let dropped = (before - detail.turns.len()) as u32;
    detail.summary.message_count = detail.summary.message_count.saturating_sub(dropped);
    sanitize_summary(&mut detail.summary);
    detail
}

impl AgentParser for RouteSanitized {
    // Raw on purpose: the operation frame this is asked for is exactly what
    // the sanitizing below removes.
    fn own_record_contains(&self, conversation_id: &str, needle: &str) -> Option<bool> {
        self.0.own_record_contains(conversation_id, needle)
    }

    fn list_conversations(&self) -> Result<Vec<ConversationSummary>, ParseError> {
        let mut summaries = self.0.list_conversations()?;
        for summary in &mut summaries {
            sanitize_summary(summary);
        }
        Ok(summaries)
    }

    fn get_conversation(&self, conversation_id: &str) -> Result<ConversationDetail, ParseError> {
        self.0.get_conversation(conversation_id).map(without_frames)
    }

    fn read_events(
        &self,
        conversation_id: &str,
        segment: &str,
    ) -> Result<Vec<crate::history_events::AgentEvent>, ParseError> {
        self.0
            .read_events(conversation_id, segment)
            .map(Self::events_without_frames)
    }

    fn read_events_without_images(
        &self,
        conversation_id: &str,
        segment: &str,
    ) -> Result<Vec<crate::history_events::AgentEvent>, ParseError> {
        self.0
            .read_events_without_images(conversation_id, segment)
            .map(Self::events_without_frames)
    }
}

impl RouteSanitized {
    /// The same strip as [`without_frames`], on the text of every
    /// `user_message` item: a part that held only a frame goes, and a message
    /// that held only frames goes too. A turn such a message opened is then
    /// what the dropped user turn leaves in the detail: with nothing else in
    /// it, it is gone (no empty `turn.started` / `turn.completed`, and the
    /// turn before keeps its own completion); with items, and right after the
    /// previous turn ended, it is part of that turn, its completion closing
    /// both.
    fn events_without_frames(
        events: Vec<crate::history_events::AgentEvent>,
    ) -> Vec<crate::history_events::AgentEvent> {
        use crate::acp::agent_mentions::delivery_in;
        use crate::history_events::AgentEvent;

        /// A turn's events, `turn.started` first; whether the message that
        /// opened it held only frames.
        struct Turn {
            events: Vec<AgentEvent>,
            framed_opener: bool,
        }
        enum Piece {
            Event(Box<AgentEvent>),
            Turn(Turn),
        }

        // Strip, and cut the stream into turns.
        let mut pieces: Vec<Piece> = Vec::new();
        let mut open: Option<Turn> = None;
        for mut event in events {
            if matches!(event, AgentEvent::TurnStarted { .. }) {
                if let Some(turn) = open.take() {
                    pieces.push(Piece::Turn(turn));
                }
                open = Some(Turn {
                    events: vec![event],
                    framed_opener: false,
                });
                continue;
            }
            if let AgentEvent::ItemUpsert { item } = &mut event {
                if strip_frames(&mut item.body, delivery_in) {
                    if let Some(turn) = open.as_mut() {
                        // Nothing but `turn.started` before it: it opened the turn.
                        if turn.events.len() == 1 {
                            turn.framed_opener = true;
                        }
                    }
                    continue;
                }
            }
            let closes = matches!(event, AgentEvent::TurnCompleted { .. });
            match open.as_mut() {
                Some(turn) => turn.events.push(event),
                None => pieces.push(Piece::Event(Box::new(event))),
            }
            if closes {
                if let Some(turn) = open.take() {
                    pieces.push(Piece::Turn(turn));
                }
            }
        }
        if let Some(turn) = open.take() {
            pieces.push(Piece::Turn(turn));
        }

        let mut kept: Vec<AgentEvent> = Vec::new();
        for piece in pieces {
            let turn = match piece {
                Piece::Event(event) => {
                    kept.push(*event);
                    continue;
                }
                Piece::Turn(turn) if !turn.framed_opener => {
                    kept.extend(turn.events);
                    continue;
                }
                Piece::Turn(turn) => turn,
            };
            let is_bracket = |event: &AgentEvent| {
                matches!(
                    event,
                    AgentEvent::TurnStarted { .. } | AgentEvent::TurnCompleted { .. }
                )
            };
            // Nothing left in it: the turn goes, and the one before keeps its
            // completion.
            if !turn
                .events
                .iter()
                .any(|event| matches!(event, AgentEvent::ItemUpsert { .. }))
            {
                kept.extend(turn.events.into_iter().filter(|event| !is_bracket(event)));
                continue;
            }
            let from = match turn.events.first() {
                Some(AgentEvent::TurnStarted { turn_id, .. }) => turn_id.clone(),
                _ => {
                    kept.extend(turn.events);
                    continue;
                }
            };
            let completes = matches!(
                turn.events.last(),
                Some(AgentEvent::TurnCompleted { .. })
            );
            let into = match kept.last() {
                Some(AgentEvent::TurnCompleted {
                    turn_id, origin, ..
                }) if completes => Some((turn_id.clone(), *origin)),
                _ => None,
            };
            let Some((into, into_origin)) = into else {
                kept.extend(turn.events);
                continue;
            };
            // Part of the turn before: its completion now closes both.
            kept.pop();
            for mut event in turn.events.into_iter().skip(1) {
                match &mut event {
                    AgentEvent::ItemUpsert { item } if item.turn_id.as_ref() == Some(&from) => {
                        item.turn_id = Some(into.clone());
                    }
                    AgentEvent::TurnCompleted {
                        turn_id, origin, ..
                    } => {
                        *turn_id = into.clone();
                        *origin = into_origin;
                    }
                    _ => {}
                }
                kept.push(event);
            }
        }
        kept
    }
}

/// Takes Codeg's internal frames ([`RouteSanitized`]) out of a `user_message`
/// item's text parts, a part that held only a frame with them; `true` when the
/// message held frames and nothing else. Any other item is left alone. For the
/// live transcript: an agent repeats a prompt as it was sent, frames included.
///
/// A message between agents is made one here ([`UserMessageSource::Collab`]):
/// by the id it was sent under, or by a frame that nobody but Codeg can have
/// written.
///
/// [`UserMessageSource::Collab`]: codeg_protocol::agent::UserMessageSource::Collab
pub fn strip_message_frames(body: &mut codeg_protocol::agent::ItemBody) -> bool {
    strip_frames(body, crate::acp::agent_mentions::delivery_as_sent)
}

/// [`strip_message_frames`], `delivery` reading which one a text names. In
/// history that is `delivery_in`: an agent may have kept the frame in any form,
/// and what it says is asked of the database (`commands::history_transcript`).
fn strip_frames(
    body: &mut codeg_protocol::agent::ItemBody,
    delivery: fn(&str) -> Option<String>,
) -> bool {
    use crate::acp::agent_mentions::is_delivery_id;
    use codeg_protocol::agent::{ItemBody, UserBlock, UserMessageSource};

    let ItemBody::UserMessage {
        source,
        content,
        op_id,
    } = body
    else {
        return false;
    };
    let named = content.iter().rev().find_map(|block| match block {
        UserBlock::Text { text } => delivery(text),
        UserBlock::Image { .. } => None,
    });
    if named.is_some() || op_id.as_deref().is_some_and(is_delivery_id) {
        *source = UserMessageSource::Collab;
        // Sent again, it goes by another id, which its sender knows it by.
        *op_id = op_id.take().or(named);
    }
    let mut held_frames = false;
    content.retain_mut(|block| {
        let UserBlock::Text { text } = block else {
            return true;
        };
        let stripped = sanitize_text(text);
        let degraded = take_degraded_frames(text, &mut None);
        let held = stripped || degraded;
        held_frames |= held;
        !(held && text.trim().is_empty())
    });
    held_frames
        && content.iter().all(|block| match block {
            UserBlock::Text { text } => text.trim().is_empty(),
            UserBlock::Image { .. } => false,
        })
}

fn sanitize_summary(summary: &mut ConversationSummary) {
    if let Some(title) = summary.title.as_mut() {
        sanitize_text(title);
        // Titles are capped by their parser BEFORE reaching here, so a frame can
        // straddle the cut and survive `sanitize_text`, which only removes whole
        // frames. Anything from a leftover marker on is truncated frame.
        crate::acp::agent_mentions::cut_at_route_frame_marker(title);
        // Nor is a conversation named after what one agent told another.
        if title.trim().is_empty() || crate::acp::agent_messages::begins_like_one(title) {
            summary.title = None;
        }
    }
}

/// Strip every complete frame from `text`, reporting whether one was there.
///
/// The trailing trim only runs when a frame WAS removed, and it is load-bearing
/// for the agents that join a prompt's text blocks into one record with a blank
/// line: `strip_internal_frames` absorbs a single newline adjacent to the
/// frame, so `"prose\n\n<frame>"` comes back as `"prose\n"` — which
/// `whitespace-pre-wrap` paints as an extra blank line under the message. Text
/// with no frame in it is never touched.
fn sanitize_text(text: &mut String) -> bool {
    // Single scan short-circuit: history with no frame pays one memchr per
    // string, not a parse attempt.
    if !crate::acp::agent_mentions::contains_internal_frames(text) {
        return false;
    }
    *text = crate::acp::agent_mentions::strip_internal_frames(text);
    text.truncate(text.trim_end().len());
    true
}

/// The extension contexts in a user turn's `text` (before any strip) that
/// the agent did not keep exactly as sent, separators and all — plan §7.3: an
/// adapter that cannot keep the frame shows its text in history, marked
/// "added by an extension". In the order they appear. A frame whose
/// separators survived is not listed (it is stripped silently); one whose
/// separators were eaten or rewritten is, even when the body itself came back
/// byte for byte. Text that only looks like a frame yields nothing — nothing
/// is guessed.
fn extension_contexts_not_kept(text: &str) -> Vec<crate::models::message::ExtensionAppendedText> {
    use crate::acp::agent_mentions::{
        degraded_extension_contexts_in, internal_frame_spans, ROUTE_FRAME_SEPARATOR,
    };
    let found = degraded_extension_contexts_in(text);
    if found.is_empty() {
        return Vec::new();
    }
    let kept: Vec<(usize, usize)> = internal_frame_spans(text)
        .into_iter()
        .filter(|&(start, _)| text[start..].starts_with(ROUTE_FRAME_SEPARATOR))
        .collect();
    found
        .into_iter()
        .filter(|(span, _)| {
            !kept
                .iter()
                .any(|&(start, end)| span.start >= start && span.end <= end)
        })
        .map(|(_, frame)| crate::models::message::ExtensionAppendedText {
            extension: frame.extension,
            text: frame.body,
        })
        .collect()
}

/// Take the extension frames an agent did not keep byte for byte (and that
/// the strict strip therefore left) out of a user turn's `text`: each
/// recognizable extension context — already listed by
/// [`extension_contexts_not_kept`] — and each recognizable send reference,
/// which supplies `send_id` when the turn has none yet. Text that only looks
/// like a frame is left alone. Reports whether anything was taken; the
/// trailing trim then runs, as in [`sanitize_text`].
fn take_degraded_frames(text: &mut String, send_id: &mut Option<String>) -> bool {
    let contexts = crate::acp::agent_mentions::degraded_extension_contexts_in(text);
    let refs = crate::acp::agent_mentions::degraded_send_refs_in(text);
    if contexts.is_empty() && refs.is_empty() {
        return false;
    }
    let mut spans = Vec::with_capacity(contexts.len() + refs.len());
    for (span, _) in contexts {
        spans.push(span);
    }
    for (span, id) in refs {
        if send_id.is_none() {
            *send_id = Some(id);
        }
        spans.push(span);
    }
    spans.sort_by_key(|span| span.start);
    let mut kept = String::with_capacity(text.len());
    let mut cursor = 0;
    for span in spans {
        if span.start < cursor {
            continue;
        }
        kept.push_str(&text[cursor..span.start]);
        cursor = span.end;
    }
    kept.push_str(&text[cursor..]);
    *text = kept;
    text.truncate(text.trim_end().len());
    true
}

/// Return `raw` with codeg's internal routing/brief/extension frames removed
/// (the same pass [`RouteSanitized`] applies to user turns), or `None` when
/// nothing user-visible remains. Parsers that choose titles or count summary
/// turns before `RouteSanitized` runs use this without mutating the raw blocks
/// that `RouteSanitized` and turn-timing journals still inspect.
pub(crate) fn visible_user_text_without_internal_frames(raw: &str) -> Option<String> {
    let mut text = raw.to_string();
    let mut send_id = None;
    sanitize_text(&mut text);
    take_degraded_frames(&mut text, &mut send_id);
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Expand a leading `~` in a relocation env var, for the agents whose OWN
/// resolver does that.
///
/// Handles a bare `~` and a `~/` — or, on Windows, `~\` — prefix.
///
/// A `~user` form is left VERBATIM, which is a deliberate divergence rather
/// than a match: Python's `os.path.expanduser` does attempt a passwd lookup for
/// it on unix, and Node's does not. Resolving another account's home here would
/// mean duplicating that lookup to guess at a directory, so the value is passed
/// through instead — and because a literal `~user/...` is not an absolute path,
/// the fs sandbox treats it as unresolvable and refuses the slot. The cost is
/// that this rare form is unsupported, not that it resolves wrongly.
///
/// Deliberately NOT applied everywhere. Antigravity runs `os.path.expanduser`
/// on `GEMINI_HOME` (`acp_server/paths.py`) and DeepSeek expands `DSH_HOME`
/// (`dsh-home-paths`' `expandHomePath`), but Hermes's `get_hermes_home` is a
/// bare `Path(val.strip())` and Codex, Claude and the rest are likewise
/// verbatim. Expanding for one of those would point codeg at `$HOME/...` while
/// the agent used a literal `~` directory — and, in the fs sandbox, would hand
/// out `$HOME` as a writable root the user never selected.
///
/// Shared so the rule lives in ONE place: it is mirrored by
/// `acp::file_system_runtime`'s root table (`EXPANDS_TILDE`), and a copy that
/// drifts from the resolver it mirrors is exactly how the agent ends up unable
/// to write its own directory.
pub fn expand_home_prefix(value: &str, home_dir: Option<&PathBuf>) -> PathBuf {
    let Some(home) = home_dir else {
        return PathBuf::from(value);
    };
    if value == "~" {
        return home.clone();
    }
    if let Some(rest) = value.strip_prefix("~/").or_else(|| value.strip_prefix("~\\")) {
        return home.join(rest);
    }
    PathBuf::from(value)
}

/// Truncate a string to `max_len` characters, appending "..." if truncated.
pub fn truncate_str(s: &str, max_len: usize) -> String {
    if s.chars().count() <= max_len {
        s.to_string()
    } else {
        let truncated: String = s.chars().take(max_len).collect();
        format!("{}...", truncated)
    }
}

/// How deep [`subagent_transcript_paths`] descends below `subagents/`. The
/// layouts written today are one level (`agent-<id>.jsonl`) or three
/// (`workflows/<runId>/agent-<id>.jsonl`); the bound only stops a pathological
/// tree from turning one parse into an unbounded walk.
const SUBAGENT_DIR_MAX_DEPTH: usize = 8;

/// Every `.jsonl` under `<session>/subagents/` (the session transcript path
/// minus its extension), at any depth, sorted so attribution is identical on
/// every parse of the same session.
///
/// Claude Code files a sub-agent's transcript under a per-agent SUBDIRECTORY
/// when it has one (`setAgentTranscriptSubdir`): a Workflow run's agents land
/// in `subagents/workflows/<runId>/agent-<id>.jsonl`, beside the flat
/// `subagents/agent-<id>.jsonl` a `Task` call writes, and the CLI's own listing
/// reads the directory recursively. Reading only its top level skipped every
/// workflow agent's spend — a reported session had 60 such files holding 3,148
/// model calls that no total included. Its forks (Qoder, CodeBuddy) share the
/// layout, so they share the walk.
///
/// Below the top level only `agent-*.jsonl` is a transcript: a workflow run's
/// directory also holds its `journal.jsonl` (the run's step log, in both
/// Claude Code and CodeBuddy), and the CLI itself only recognises an
/// `agent-<id>.jsonl` there. The top level keeps taking any `.jsonl`, as it
/// always did — CodeBuddy names a backgrounded worker's file by its task id.
///
/// Only real directories are descended into (`DirEntry::file_type` does not
/// resolve links). Besides stopping a link cycle, that is what keeps a resumed
/// workflow from counting twice: Claude Code links the resuming session's
/// `subagents/workflows/<runId>` to the directory the run started in, whose
/// own session already counts it.
pub fn subagent_transcript_paths(session_path: &Path) -> Vec<PathBuf> {
    subagent_transcripts_in(&session_path.with_extension("").join("subagents"))
}

/// [`subagent_transcript_paths`] for a `subagents/` directory named directly.
pub fn subagent_transcripts_in(subagents_dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                if depth < SUBAGENT_DIR_MAX_DEPTH {
                    walk(&path, depth + 1, out);
                }
            } else if path.extension().is_some_and(|x| x == "jsonl")
                && (depth == 0
                    || path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("agent-")))
            {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(subagents_dir, 0, &mut out);
    out.sort();
    out
}

/// How many threads [`read_all`] reads with.
const READ_THREADS: usize = 4;

/// `read` of each of `items`, in their order, on a few threads: a session's
/// sub-agent transcripts are often bigger than its own, and one opening reads
/// them all.
pub(crate) fn read_all<T: Sync, R: Send>(items: &[T], read: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = std::thread::available_parallelism()
        .map_or(1, |cores| cores.get())
        .min(READ_THREADS)
        .min(items.len());
    if threads <= 1 {
        return items.iter().map(read).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        loop {
            let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let Some(item) = items.get(at) else {
                return done;
            };
            done.push((at, read(item)));
        }
    };
    let mut done: Vec<(usize, R)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
        workers
            .into_iter()
            .flat_map(|worker| match worker.join() {
                Ok(done) => done,
                Err(panic) => std::panic::resume_unwind(panic),
            })
            .collect()
    });
    done.sort_by_key(|(at, _)| *at);
    done.into_iter().map(|(_, result)| result).collect()
}

/// Add `extra` to the assistant turn that was speaking at `at` — the latest one
/// starting no later than it — or, when none had started yet, to the earliest
/// one after it. Without `at`, the last assistant turn; a session with no
/// assistant turn at all has nowhere to put it.
///
/// For spend no turn of its own carries — a sub-agent's, a summary request's,
/// a reply the transcript no longer shows. It is this session's spend, placed
/// by its own time so a session running across midnight attributes it to the
/// day it actually happened. A fact takes the date (and model) of the turn it
/// rides on, so spend from a day with no turn of its own still takes its
/// turn's day — facts are per turn. Turns are compared by timestamp, not by
/// their order in the transcript, which some agents keep by sequence.
///
/// Returns whether a turn took it; see [`add_unplaced_usage_to_total`] for
/// what to do with spend that found none.
pub fn add_usage_to_turn_current_at(
    turns: &mut [MessageTurn],
    at: Option<DateTime<Utc>>,
    extra: &TurnUsage,
) -> bool {
    let replies = || {
        turns
            .iter()
            .enumerate()
            .filter(|(_, t)| matches!(t.role, TurnRole::Assistant))
    };
    let target = match at {
        Some(at) => replies()
            .filter(|(_, t)| t.timestamp <= at)
            // Latest start; on a tie, the later turn.
            .max_by_key(|(i, t)| (t.timestamp, *i))
            .or_else(|| {
                replies()
                    .filter(|(_, t)| t.timestamp > at)
                    .min_by_key(|(i, t)| (t.timestamp, *i))
            })
            .map(|(i, _)| i),
        None => replies().next_back().map(|(i, _)| i),
    };
    let Some(turn) = target.and_then(|i| turns.get_mut(i)) else {
        return false;
    };
    turn.usage = Some(match turn.usage.take() {
        Some(own) => sum_usage(&own, extra),
        None => extra.clone(),
    });
    true
}

fn sum_usage(a: &TurnUsage, b: &TurnUsage) -> TurnUsage {
    TurnUsage {
        input_tokens: a.input_tokens.saturating_add(b.input_tokens),
        output_tokens: a.output_tokens.saturating_add(b.output_tokens),
        cache_creation_input_tokens: a
            .cache_creation_input_tokens
            .saturating_add(b.cache_creation_input_tokens),
        cache_read_input_tokens: a
            .cache_read_input_tokens
            .saturating_add(b.cache_read_input_tokens),
    }
}

/// Fold spend that no turn could take into the session total.
///
/// A session with no assistant turn — one whose rendered branch is only a
/// summary, say — leaves [`add_usage_to_turn_current_at`] nowhere to put it,
/// and with no turn carrying usage, the session total is exactly what
/// `commands::token_usage::facts_from_detail` records instead.
pub fn add_unplaced_usage_to_total(
    stats: Option<SessionStats>,
    unplaced: &TurnUsage,
) -> Option<SessionStats> {
    let tokens = unplaced
        .input_tokens
        .saturating_add(unplaced.output_tokens)
        .saturating_add(unplaced.cache_creation_input_tokens)
        .saturating_add(unplaced.cache_read_input_tokens);
    if tokens == 0 {
        return stats;
    }
    let mut stats = stats.unwrap_or(SessionStats {
        total_usage: None,
        total_tokens: None,
        total_duration_ms: 0,
        context_window_used_tokens: None,
        context_window_max_tokens: None,
        context_window_usage_percent: None,
    });
    stats.total_usage = Some(match stats.total_usage.take() {
        Some(total) => sum_usage(&total, unplaced),
        None => unplaced.clone(),
    });
    stats.total_tokens = Some(stats.total_tokens.unwrap_or(0).saturating_add(tokens));
    Some(stats)
}

/// True when `id` is safe to embed as a single filename component beneath a
/// session's `subagents/` directory (Claude Code's and CodeBuddy's sub-agent
/// transcript layout). The id is read straight from transcript JSON
/// (`agentId` / `subAgent.sessionId`), so a corrupted or hostile transcript
/// could otherwise smuggle a path that escapes the directory once it is joined
/// and a file is opened.
///
/// Rejects: empty, a path separator (`/` or `\`), a parent ref (`..`), a colon
/// (Windows drive prefix `C:` / NTFS alternate-data-stream), or a NUL. The
/// checks are conservative and platform-independent — we reject `:` and `\`
/// even on Unix (where they are legal filename chars) so the same id can never
/// escape if the transcript is later read on Windows, where `Path::join("C:x")`
/// silently replaces the whole base path.
pub fn is_safe_subagent_id(id: &str) -> bool {
    !id.is_empty()
        && !id.contains('/')
        && !id.contains('\\')
        && !id.contains("..")
        && !id.contains(':')
        && !id.contains('\0')
}

/// Punctuation the serializer escapes with a leading backslash inside a
/// reference label (mirrors `escapeMarkdownText` in `src/lib/reference-text.ts`
/// and the class in the frontend `unescapeReferenceLabel`).
fn is_escapable_reference_punct(c: char) -> bool {
    matches!(
        c,
        '\\' | '`' | '*' | '_' | '~' | '[' | ']' | '(' | ')' | '<' | '>'
    )
}

/// Reverse the serializer's label escaping: drop the backslash from each escaped
/// inline-significant punctuation char so the recovered label reads literally.
/// Mirrors the frontend `unescapeReferenceLabel`.
fn unescape_reference_label(label: &[char]) -> String {
    let mut out = String::with_capacity(label.len());
    let mut i = 0;
    while i < label.len() {
        if label[i] == '\\' && i + 1 < label.len() && is_escapable_reference_punct(label[i + 1]) {
            out.push(label[i + 1]);
            i += 2;
        } else {
            out.push(label[i]);
            i += 1;
        }
    }
    out
}

/// Mirror ECMAScript's `/\s/` — the whitespace class the frontend
/// `foldReferenceLinks` (`src/lib/reference-link.ts`) scans destinations with —
/// so this port stays in step with it. It deliberately differs from Rust's
/// `char::is_whitespace()` in exactly two code points: `U+FEFF` (BOM) is
/// whitespace to JS but not to Rust, and `U+0085` (NEL) is whitespace to Rust
/// but not to JS. The set is ECMAScript WhiteSpace + LineTerminator.
fn is_markdown_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}'      // tab, LF, VT, FF, CR
            | '\u{0020}'             // space
            | '\u{00A0}'             // no-break space
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'             // line separator
            | '\u{2029}'             // paragraph separator
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'             // zero-width no-break space (BOM)
    )
}

/// Whether the backslash at `k` escapes the next character. CommonMark never
/// lets a backslash escape whitespace, so `\` + whitespace ENDS (not extends) a
/// label/destination scan — only `\` + a non-whitespace char is a real escape.
fn reference_escapes_next(chars: &[char], k: usize) -> bool {
    chars.get(k) == Some(&'\\') && chars.get(k + 1).is_some_and(|c| !is_markdown_whitespace(*c))
}

/// If a well-formed `(destination)` begins at `start`, return the index just
/// past its closing `)`; otherwise `None`. Mirrors the frontend `destinationEnd`
/// and the serializer's two forms: a `<…>`-wrapped destination (interior `\`,
/// `<`, `>` backslash-escaped) or a bare run with no `(`, `)`, whitespace, `<` or
/// `>`.
fn reference_destination_end(chars: &[char], start: usize) -> Option<usize> {
    let n = chars.len();
    if start >= n || chars[start] != '(' {
        return None;
    }
    let mut k = start + 1;
    if chars.get(k) == Some(&'<') {
        k += 1;
        while k < n {
            if reference_escapes_next(chars, k) {
                k += 2;
                continue;
            }
            match chars[k] {
                '>' => {
                    return if chars.get(k + 1) == Some(&')') {
                        Some(k + 2)
                    } else {
                        None
                    };
                }
                // An unescaped `<` or a line break is forbidden inside `<…>`;
                // bailing here also bounds the scan so a missing `>` stops at the
                // next `<` instead of running to EOF (keeps adversarial input
                // linear).
                '<' | '\n' | '\r' => return None,
                _ => k += 1,
            }
        }
        return None;
    }
    while k < n {
        if reference_escapes_next(chars, k) {
            k += 2;
            continue;
        }
        let c = chars[k];
        if c == ')' {
            return Some(k + 1);
        }
        if c == '(' || c == '<' || c == '>' || is_markdown_whitespace(c) {
            return None;
        }
        k += 1;
    }
    None
}

/// Replace every inline `[label](destination)` reference link in `text` with its
/// unescaped `label`, leaving all other prose (including malformed `[…]`/`(…)`
/// fragments and invocation tokens like `@Codex`) untouched.
///
/// This is the Rust counterpart of the frontend canonical fold
/// (`foldReferenceLinks` in `src/lib/reference-link.ts`) and MUST stay in step
/// with it: a single O(n) left-to-right scan over a stack of unmatched `[`
/// positions, matching each `]` against the most recent opener so a balanced
/// nested label closes at the right bracket, requiring a non-empty label and a
/// well-formed `(dest)` for a link, and recovering later links after a
/// stray/unbalanced `[`. Used to derive conversation titles from a user's first
/// message: folding BEFORE truncation means a long `file://` destination can
/// never be sliced mid-link into an unterminable `[label](file://…` fragment.
pub fn fold_reference_links(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(text.len());
    // Start of the pending prose run; flushed before each link and at the end.
    let mut text_start = 0usize;
    // Indices of `[` seen but not yet matched by a `]` (most recent on top).
    let mut openers: Vec<usize> = Vec::new();
    let mut i = 0usize;

    while i < n {
        if reference_escapes_next(&chars, i) {
            // `\[` / `\]` (and any `\x`) is literal — skip both chars.
            i += 2;
            continue;
        }
        match chars[i] {
            '[' => {
                openers.push(i);
                i += 1;
            }
            ']' if !openers.is_empty() => {
                let open = openers.pop().expect("openers is non-empty");
                match reference_destination_end(&chars, i + 1) {
                    // A link needs a well-formed `(dest)` right after `]` and a
                    // non-empty label between the brackets.
                    Some(end) if i > open + 1 => {
                        out.extend(chars[text_start..open].iter());
                        out.push_str(&unescape_reference_label(&chars[open + 1..i]));
                        // Everything up to `open` is committed, so any still-open
                        // outer `[` can no longer span a link.
                        openers.clear();
                        i = end;
                        text_start = end;
                    }
                    // Not a link: keep the brackets in the pending prose run and
                    // keep scanning so a later valid link is still found.
                    _ => i += 1,
                }
            }
            _ => i += 1,
        }
    }
    out.extend(chars[text_start..n].iter());
    out
}

/// What the destination of a reference begins with.
const REFERENCE_SCHEMES: [&str; 4] = ["codeg://", "file://", "http://", "https://"];

/// `text`, which ends in the middle of a reference link, with the label in
/// place of what is there of it: `… [@Pi · low](codeg://agent`. Mirrors
/// `foldCutReferenceLink` in `src/lib/reference-link.ts`.
fn fold_cut_reference_link(text: &str) -> String {
    let whole = || text.to_owned();
    let Some((before, rest)) = text.rsplit_once('[').filter(|(before, _)| !before.ends_with('\\'))
    else {
        return whole();
    };
    if let Some((label, destination)) = rest.split_once("](").filter(|(label, _)| !label.is_empty())
    {
        let destination = destination.strip_prefix('<').unwrap_or(destination);
        // Whoever cut it may say so.
        let destination = destination.trim_end_matches(['.', '…']);
        let known = REFERENCE_SCHEMES
            .iter()
            .any(|scheme| destination.starts_with(scheme) || scheme.starts_with(destination));
        if !known || destination.contains([')', '>']) {
            return whole();
        }
        let label: Vec<char> = label.chars().collect();
        return format!("{before}{}", unescape_reference_label(&label));
    }
    // Cut in its label, which begins like this for an agent and an assistant.
    let label = rest.strip_suffix(']').unwrap_or(rest);
    if !label.starts_with('@') || label.contains([']', ')']) {
        return whole();
    }
    let label = if label == "@" { "" } else { label };
    format!("{before}{label}").trim_end().to_owned()
}

/// The title an agent gave a session, as it reads: some name one after its
/// first message and cut that wherever so many characters end, in the middle
/// of a reference link as well.
pub fn title_in_words(title: &str) -> String {
    fold_cut_reference_link(&fold_reference_links(title))
}

/// Derive a conversation title from a user's first message: fold inline
/// reference links to their labels, then cap the length. Folding first ensures a
/// `[name](file://<long path>)` mention becomes `name` instead of a raw — and,
/// once truncated, unterminable — Markdown link.
pub fn title_from_user_text(text: &str) -> String {
    truncate_str(&fold_reference_links(text), 100)
}

/// Widen one projected prompt block into a rendered turn's block type.
///
/// The projection itself is [`crate::acp::types::project_user_prompt_block`] —
/// the SINGLE rule shared with the live broadcast. This only carries the result
/// across into `models::message`, keeping the image `uri` that the live wire
/// type has nowhere to put but the frontend uses for an image's display name.
pub fn user_turn_block(block: &crate::acp::types::PromptInputBlock) -> ContentBlock {
    match crate::acp::types::project_user_prompt_block(block) {
        crate::acp::types::UserTurnBlock::Text { text } => ContentBlock::Text { text },
        crate::acp::types::UserTurnBlock::Image {
            data,
            mime_type,
            uri,
        } => ContentBlock::Image {
            data,
            mime_type,
            uri,
        },
    }
}

/// Read one recorded ACP content block off disk and project it the way the
/// live path projects the same prompt. `None` when the block has nothing to
/// render — see [`crate::acp::types::prompt_block_from_wire`].
///
/// Every history parser that reconstructs a user turn from raw ACP content
/// goes through here, so "how an attachment appears in a user message" is
/// decided once rather than per agent.
pub fn user_turn_block_from_wire(item: &serde_json::Value) -> Option<ContentBlock> {
    crate::acp::types::prompt_block_from_wire(item).map(|b| user_turn_block(&b))
}

/// The record an agent wrote for a turn that FAILED, as the message closing
/// its round: a `System` message holding the agent's account of why as one
/// [`ContentBlock::TurnError`] — `None` when it gives no account.
///
/// A `System` turn, never an assistant one: the error is not the model's
/// reply, so rendering it as one put it in the model's mouth (the reason the
/// parsers used to drop these records), and every reply count —
/// `syncTurnMetadata`'s alignment of live replies with parsed ones, the
/// window's history baseline — counts assistant turns only, so a failure the
/// live view and the transcript disagree about can never shift those.
pub fn turn_error_message(
    id: String,
    message: &str,
    timestamp: DateTime<Utc>,
) -> Option<crate::models::UnifiedMessage> {
    let message = message.trim();
    if message.is_empty() {
        return None;
    }
    Some(crate::models::UnifiedMessage {
        id,
        role: crate::models::MessageRole::System,
        content: vec![ContentBlock::TurnError {
            message: message.to_string(),
        }],
        timestamp,
        usage: None,
        duration_ms: None,
        model: None,
        completed_at: Some(timestamp),
        agent_message_id: None,
    })
}

/// [`turn_error_message`] for a reply the model's output token limit cut off, for
/// an agent that records the cut-off without words of its own.
///
/// Reasoning can use the whole limit, so such a reply may hold nothing but a
/// thought: without the line the thread ends there with no word of why. Only for
/// a run that ended on it: most agents carry on by themselves first.
pub fn truncated_reply_message(
    id: String,
    output_tokens: Option<u64>,
    timestamp: DateTime<Utc>,
) -> Option<crate::models::UnifiedMessage> {
    turn_error_message(id, &truncated_reply_text(output_tokens), timestamp)
}

/// What that line says. A live driver says it too, so a cut-off reads the same
/// before and after the conversation is reopened.
pub fn truncated_reply_text(output_tokens: Option<u64>) -> String {
    let output = output_tokens
        .filter(|output| *output > 0)
        .map(|output| format!(" ({output} output tokens)"))
        .unwrap_or_default();
    format!("Response was truncated: the model reached its output token limit{output}.")
}

/// A failure line ([`turn_error_message`]) as a turn, for a parser that builds
/// turns directly.
pub fn turn_error_turn(id: String, line: crate::models::UnifiedMessage) -> MessageTurn {
    MessageTurn {
        send_id: None,
        extension_appended: Vec::new(),
        id,
        role: TurnRole::System,
        blocks: line.content,
        timestamp: line.timestamp,
        usage: None,
        duration_ms: None,
        model: None,
        completed_at: line.completed_at,
        agent_message_id: None,
    }
}

/// Where the failure lines of `turns` are, and what they say.
#[cfg(test)]
pub(crate) fn turn_error_lines(turns: &[MessageTurn]) -> Vec<(usize, String)> {
    turns
        .iter()
        .enumerate()
        .filter_map(|(i, turn)| match turn.blocks.as_slice() {
            [ContentBlock::TurnError { message }] => {
                assert!(matches!(turn.role, TurnRole::System));
                Some((i, message.clone()))
            }
            _ => None,
        })
        .collect()
}

/// The failure items of a `read_events` stream, in order: what each says, and how
/// the turn holding it ended.
#[cfg(test)]
pub(crate) fn error_items(
    events: &[codeg_protocol::agent::AgentEvent],
) -> Vec<(String, codeg_protocol::agent::StopReason)> {
    use codeg_protocol::agent::{AgentEvent, ItemBody};

    let mut open = Vec::new();
    let mut lines = Vec::new();
    for event in events {
        match event {
            AgentEvent::ItemUpsert { item } => {
                if let ItemBody::Error { failure } = &item.body {
                    open.push(failure.message.clone());
                }
            }
            AgentEvent::TurnCompleted { stop_reason, .. } => {
                lines.extend(open.drain(..).map(|message| (message, *stop_reason)));
            }
            _ => {}
        }
    }
    assert!(open.is_empty(), "a failure outside any turn: {open:?}");
    lines
}

/// How many of `turns` are somebody's message: all but a failed turn's line
/// ([`turn_error_message`]), which reports a failure rather than saying
/// anything — the list summaries never counted its record either.
pub fn message_turn_count(turns: &[MessageTurn]) -> u32 {
    turns
        .iter()
        .filter(|turn| {
            !(matches!(turn.role, TurnRole::System)
                && !turn.blocks.is_empty()
                && turn
                    .blocks
                    .iter()
                    .all(|block| matches!(block, ContentBlock::TurnError { .. })))
        })
        .count() as u32
}

/// Fill in `duration_ms` for assistant turns whose agent reports no timing of
/// its own, by *tiling* the conversation timeline: a reply took as long as the
/// span between the end of the previous activity and its own completion.
///
/// Why tiling rather than "elapsed since the prompt": most agents split one
/// reply into several assistant turns (a thinking block, each tool round, the
/// final message), and the UI merges those sub-turns back into one card by
/// **summing** their durations (`mergeAdjacentToolGroups` in
/// `message-list-view.tsx`), as do `compute_session_stats` and the token
/// dashboard. Durations must therefore partition the turn, not each restate it
/// from the same origin; measuring every sub-turn from the prompt made a
/// 9-minute Codex reply report ~49 minutes.
///
/// Each assistant turn's span starts at the latest of: the previous turn's
/// completion (so the user's thinking time between a reply and their next
/// prompt is charged to nobody) and any `turn_starts` marker at or before this
/// turn's end. `turn_starts` is for agents that log an explicit start-of-turn
/// event (Codex's `task_started` / `turn_context`); it keeps the measurement
/// anchored even when the prompt itself never made it into the parsed turns.
///
/// Turns that already carry a duration from the agent are left untouched — an
/// agent-reported span always beats an inferred one.
pub fn backfill_turn_durations(turns: &mut [MessageTurn], turn_starts: &[DateTime<Utc>]) {
    // End of the previous turn / latest start marker seen so far. `None` until
    // the first boundary: a transcript that opens mid-reply has nothing to
    // measure that first turn against, and a guess there would be unbounded.
    let mut cursor: Option<DateTime<Utc>> = None;
    let mut next_start = 0usize;

    for turn in turns.iter_mut() {
        let end = turn.completed_at.unwrap_or(turn.timestamp);

        // Adopt every marker that opened at or before this turn ended. Markers
        // are chronological, so this walks each one once across the whole scan.
        while next_start < turn_starts.len() && turn_starts[next_start] <= end {
            advance_duration_cursor(&mut cursor, turn_starts[next_start]);
            next_start += 1;
        }

        if matches!(turn.role, TurnRole::Assistant) && turn.duration_ms.is_none() {
            if let Some(start) = cursor {
                let ms = (end - start).num_milliseconds();
                if ms > 0 {
                    turn.duration_ms = Some(ms as u64);
                }
            }
        }

        advance_duration_cursor(&mut cursor, end);
    }
}

/// Move `cursor` forward to `candidate`, never backward — an out-of-order
/// record (skewed clocks, a tool result written after the reply that follows
/// it) must not rewind the boundary and hand the next turn an inflated span.
fn advance_duration_cursor(cursor: &mut Option<DateTime<Utc>>, candidate: DateTime<Utc>) {
    if cursor.is_none_or(|current| candidate > current) {
        *cursor = Some(candidate);
    }
}

/// Aggregate turn-level usage and duration into a single `SessionStats`.
///
/// The two halves stand on their own: an agent that times its turns but reports
/// no token split still gets its duration (mirrors `acp_native::session_stats`,
/// which already had to hand-roll this). Token totals stay `None` in that case
/// rather than becoming a row of zeros — the footer reads `None` as "this agent
/// doesn't say" and omits the breakdown, where zeros would read as "it says the
/// reply was free".
pub fn compute_session_stats(turns: &[MessageTurn]) -> Option<SessionStats> {
    let mut total_in = 0u64;
    let mut total_out = 0u64;
    let mut total_cache_create = 0u64;
    let mut total_cache_read = 0u64;
    let mut total_duration = 0u64;
    let mut has_usage = false;

    for turn in turns {
        if let Some(ref u) = turn.usage {
            total_in += u.input_tokens;
            total_out += u.output_tokens;
            total_cache_create += u.cache_creation_input_tokens;
            total_cache_read += u.cache_read_input_tokens;
            has_usage = true;
        }
        if let Some(d) = turn.duration_ms {
            total_duration += d;
        }
    }

    if !has_usage && total_duration == 0 {
        return None;
    }

    Some(SessionStats {
        total_usage: has_usage.then_some(TurnUsage {
            input_tokens: total_in,
            output_tokens: total_out,
            cache_creation_input_tokens: total_cache_create,
            cache_read_input_tokens: total_cache_read,
        }),
        total_tokens: has_usage
            .then_some(total_in + total_out + total_cache_create + total_cache_read),
        total_duration_ms: total_duration,
        context_window_used_tokens: None,
        context_window_max_tokens: None,
        context_window_usage_percent: None,
    })
}

fn model_capacity_suffix_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\[\s*([0-9]+(?:\.[0-9]+)?)\s*([km])\s*\]\s*$")
            .expect("valid model capacity regex")
    })
}

/// Matches the SDK's *id* spelling of Anthropic's 1M-context lane, where `1m`
/// is its own delimited token (`claude-opus-4-6-1m`). `\b1m\b` is the same
/// test claude-agent-acp's `inferContextWindowFromModel` applies, and it
/// deliberately does not match embedded runs like `10m`.
fn claude_one_million_id_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\b1m\b").expect("valid claude 1m id regex"))
}

/// Whether `model` names Anthropic's 1M-context lane through the SDK's id
/// spelling (`claude-opus-4-6-1m`). The CLI's *display* spelling
/// (`claude-sonnet-5[1m]`) carries the same meaning but is handled by
/// [`parse_model_capacity_suffix`], which reads the bracketed number directly.
fn is_claude_one_million_context_id(model: &str) -> bool {
    claude_one_million_id_regex().is_match(model)
}

/// `claude-<family>-<major>[-<minor>]`, then a snapshot date, a gateway
/// suffix or nothing. The minor may be dotted (`claude-opus-4.7`), as gateways
/// that rename Anthropic's ids write it. It is at most two digits, so a
/// snapshot date such as `-20251001` is never read as one.
fn claude_family_version_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^claude-(opus|sonnet|haiku|fable|mythos)-(\d{1,2})(?:[-.](\d{1,2}))?(?:$|\D)")
            .expect("valid claude family regex")
    })
}

/// Whether `model` (lowercased, provider prefix stripped) is a Claude model
/// whose DEFAULT window is 1M, with no opt-in. This follows the `native_1m`
/// flag of the model catalog baked into Claude Code (CLI 2.1.293): every Fable
/// and Mythos, Opus from 4.7, Sonnet from 5, and Haiku from 5.5. Opus 4.6 and
/// Sonnet 4.5 / 4.6 reach 1M only through the beta lane, which an id spells as
/// `-1m` ([`is_claude_one_million_context_id`]).
fn is_claude_native_one_million_model(model: &str) -> bool {
    let Some(captures) = claude_family_version_regex().captures(model) else {
        return false;
    };
    let major: u32 = captures[2].parse().unwrap_or(0);
    let minor: u32 = captures
        .get(3)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0);
    match &captures[1] {
        "fable" | "mythos" => true,
        "opus" => (major, minor) >= (4, 7),
        "sonnet" => major >= 5,
        "haiku" => (major, minor) >= (5, 5),
        _ => false,
    }
}

fn parse_model_capacity_suffix(model: &str) -> Option<u64> {
    let captures = model_capacity_suffix_regex().captures(model.trim())?;
    let value = captures.get(1)?.as_str().parse::<f64>().ok()?;
    if !value.is_finite() || value <= 0.0 {
        return None;
    }

    let unit = captures
        .get(2)
        .map(|m| m.as_str().to_ascii_lowercase())
        .unwrap_or_default();
    let multiplier = match unit.as_str() {
        "m" => 1_000_000.0,
        "k" => 1_000.0,
        _ => return None,
    };

    Some((value * multiplier) as u64)
}

pub fn infer_context_window_max_tokens(model: Option<&str>) -> Option<u64> {
    let raw = model?.trim();
    if raw.is_empty() {
        return None;
    }

    if let Some(suffixed_limit) = parse_model_capacity_suffix(raw) {
        return Some(suffixed_limit);
    }

    let normalized = raw
        .rsplit('/')
        .next()
        .unwrap_or(raw)
        .split(':')
        .next()
        .unwrap_or(raw)
        .trim()
        .to_ascii_lowercase();

    // The current Claude models are natively 1M (Opus from 4.7, Sonnet from 5,
    // Haiku from 5.5, every Fable and Mythos). For the older ones the default
    // lane is 200K, and the opt-in 1M lane shows up in the model id itself.
    // Agents other than Claude Code record the id the way their backend named
    // it, so the marker survives here — unlike Claude Code's own transcripts,
    // where it is stripped (see
    // `claude::claude_context_window_max_tokens_for_model`).
    if normalized.starts_with("claude") {
        if is_claude_one_million_context_id(&normalized)
            || is_claude_native_one_million_model(&normalized)
        {
            return Some(1_000_000);
        }
        return Some(200_000);
    }
    // gemini-cli's own `tokenLimit()` (packages/core/src/core/tokenLimits.ts,
    // 0.60.0): 1 << 20 for every Gemini model, a separate 256K bucket for the
    // Gemma family. The round 1_000_000 that used to sit here reported the
    // gauge ~4.9% high.
    if normalized.starts_with("gemini") {
        return Some(1_048_576);
    }
    if normalized.starts_with("gemma") {
        return Some(256_000);
    }
    if normalized.starts_with("kimi") {
        // The k3 family is the 1M lane; k2.x and everything older is 256K.
        // Source of truth is the models.dev catalog kimi-code bundles itself
        // (`app/kosongConfig/builtInModelsDev.ts`): under Moonshot's own
        // `moonshotai` provider, `kimi-k3` is 1048576 while `kimi-k2.6` /
        // `kimi-k2.7-code` / `kimi-k2.7-code-highspeed` are all 262144, and
        // across every third-party provider in that catalog the `kimi-k3*` ids
        // cluster on 1048576 (a handful round it to 1000000). Only the HISTORY
        // gauge lands here — a live Kimi session gets the real window from the
        // agent's own `usage_update {used, size}` frame.
        if normalized.starts_with("kimi-k3") {
            return Some(1_048_576);
        }
        return Some(262_144);
    }
    if normalized.starts_with("grok") {
        // Context windows per x.ai docs (docs.x.ai/developers/models, 2026-07).
        // Grok's model names churn, so match the known families before the
        // generic fallback, most-specific first:
        //   grok-4.5              → 500K
        //   grok-4.3 / grok-4.20  → 1M
        //   grok-build-* / grok-code-fast-1 → 256K (coding models; the latter
        //                           is 256K despite the "fast" in its name)
        //   general -fast (grok-4-fast) → 2M
        // Default any unknown grok model to the conservative 256K rather than
        // guessing high.
        //
        // This is the LAST resort. Grok publishes every model's real window —
        // `availableModels[]._meta.totalContextTokens` on the wire, and
        // `models_cache.json` / a BYO `[model.<id>].context_window` on disk — so
        // both the live path and `grok::build_detail` consult those first and
        // only land here for a model nothing on this machine names.
        if normalized.contains("4.5") {
            return Some(500_000);
        }
        if normalized.contains("4.3") || normalized.contains("4.20") {
            return Some(1_000_000);
        }
        if normalized.contains("code") || normalized.contains("build") {
            return Some(256_000);
        }
        // The 2M lane is grok's OWN `-fast` line. `grok-composer-2.5-fast` is
        // Cursor's Composer, merely offered in grok's model list, and shares
        // none of that capacity — it takes the conservative default below.
        if normalized.contains("fast") && !normalized.contains("composer") {
            return Some(2_000_000);
        }
        return Some(256_000);
    }

    match normalized.as_str() {
        "gpt-5.2-codex" | "gpt-5.1-codex-max" | "gpt-5.1-codex-mini" | "gpt-5.2" => Some(258_000),
        "gpt-5.1" | "gpt-5.1-codex" | "gpt-4o" | "gpt-4o-mini" | "gpt-4-turbo" | "o1-mini"
        | "o1-preview" => Some(128_000),
        "gpt-4" => Some(8_192),
        "o3" | "o3-mini" | "o1" => Some(200_000),
        _ => {
            // 258K is the *effective* window OpenAI's own catalog advertises for
            // this whole generation: `context_window: 272000` with
            // `effective_context_window_percent: 95`. gpt-6 shares that profile
            // byte for byte (see `resources/codex/bundled-catalog.json`), so it
            // rides the same lane rather than falling through to `None` and
            // leaving those sessions with no context meter at all. The
            // exceptions are the 500K models at the same 95%: GPT-6.1 Terra
            // (codex 0.165), and from codex 0.170 GPT-6.2 Sol and GPT-6.1 Sol
            // (272K up to 0.166). GPT-6.2 Astra, and GPT-6.3 Astra (codex
            // 0.177), stay on 272K.
            if normalized.starts_with("gpt-6.1-terra")
                || normalized.starts_with("gpt-6.1-sol")
                || normalized.starts_with("gpt-6.2-sol")
            {
                Some(475_000)
            } else if normalized.starts_with("gpt-5") || normalized.starts_with("gpt-6") {
                Some(258_000)
            } else if normalized.starts_with("gpt-4o")
                || normalized.starts_with("gpt-4.1")
                || normalized.starts_with("gpt-4-turbo")
            {
                Some(128_000)
            } else if normalized.starts_with("o3") || normalized == "o1" {
                Some(200_000)
            } else if normalized.starts_with("o1-mini") || normalized.starts_with("o1-preview") {
                Some(128_000)
            } else {
                None
            }
        }
    }
}

pub fn latest_turn_total_usage_tokens(turns: &[MessageTurn]) -> Option<u64> {
    turns.iter().rev().find_map(|turn| {
        turn.usage.as_ref().map(|usage| {
            usage
                .input_tokens
                .saturating_add(usage.output_tokens)
                .saturating_add(usage.cache_creation_input_tokens)
                .saturating_add(usage.cache_read_input_tokens)
        })
    })
}

/// Context-window occupancy for agents whose transcripts carry ANTHROPIC-SHAPED
/// usage counters (`input_tokens` + `cache_creation_input_tokens` +
/// `cache_read_input_tokens` are the whole prompt; `output_tokens` is the reply).
///
/// Deliberately NOT [`latest_turn_total_usage_tokens`], which adds
/// `output_tokens` too: for this counter shape the reply is not resident in the
/// prompt window that produced it, so including it over-reports the gauge by
/// the last turn's output. Claude Code, Qoder and OpenCode all write this
/// shape (OpenCode's `tokens.input` already has the cached part taken out).
pub fn latest_turn_prompt_usage_tokens(turns: &[MessageTurn]) -> Option<u64> {
    turns.iter().rev().find_map(|turn| {
        turn.usage.as_ref().and_then(|usage| {
            let used = usage
                .input_tokens
                .saturating_add(usage.cache_creation_input_tokens)
                .saturating_add(usage.cache_read_input_tokens);
            (used > 0).then_some(used)
        })
    })
}

pub fn merge_context_window_stats(
    stats: Option<SessionStats>,
    used_tokens: Option<u64>,
    max_tokens: Option<u64>,
) -> Option<SessionStats> {
    if used_tokens.is_none() && max_tokens.is_none() {
        return stats;
    }

    let usage_percent = match (used_tokens, max_tokens) {
        (Some(used), Some(max)) if max > 0 => Some((used as f64 / max as f64) * 100.0),
        _ => None,
    };

    match stats {
        Some(mut s) => {
            s.context_window_used_tokens = used_tokens;
            s.context_window_max_tokens = max_tokens;
            s.context_window_usage_percent = usage_percent;
            Some(s)
        }
        None => Some(SessionStats {
            total_usage: None,
            total_tokens: None,
            total_duration_ms: 0,
            context_window_used_tokens: used_tokens,
            context_window_max_tokens: max_tokens,
            context_window_usage_percent: usage_percent,
        }),
    }
}

/// Stamp a context-window occupancy the AGENT stated directly, overriding
/// whatever [`merge_context_window_stats`] recomputed from used/max.
///
/// Most agents publish token counts and codeg derives the percentage. Qoder
/// publishes the percentage (`usage.context_usage_ratio`) and, for its own
/// hosted models, redacts the token counters to zero — so for those sessions
/// the stated figure is the ONLY occupancy signal that exists, and
/// `merge_context_window_stats` has nothing to divide. It wins even when the
/// counters ARE present, because a recomputation would divide by a window this
/// parser had to back-derive or guess.
///
/// `None` leaves `stats` untouched. A non-finite value is dropped and an
/// out-of-range one is clamped rather than dropped: a gauge is drawn from this,
/// and "no ring" is a worse answer than "pinned at 100%".
pub fn with_reported_context_percent(
    stats: Option<SessionStats>,
    percent: Option<f64>,
) -> Option<SessionStats> {
    let Some(percent) = percent.filter(|p| p.is_finite()) else {
        return stats;
    };
    let percent = percent.clamp(0.0, 100.0);
    match stats {
        Some(mut s) => {
            s.context_window_usage_percent = Some(percent);
            Some(s)
        }
        None => Some(SessionStats {
            total_usage: None,
            total_tokens: None,
            total_duration_ms: 0,
            context_window_used_tokens: None,
            context_window_max_tokens: None,
            context_window_usage_percent: Some(percent),
        }),
    }
}

/// `_meta` key claiming that a context-compaction call's result IS the summary
/// the agent kept of the history it dropped.
///
/// The live reader stamps it on every call it translates from the ACP
/// compaction lifecycle (`acp::connection::session_compaction_event`); a history
/// parser stamps it through [`attach_compaction_summary`] on a divider whose
/// summary its transcript still holds. Codeg-namespaced (like
/// `codeg.delegation`) rather than nested in `contextCompaction`, whose members
/// are the adapters' reserved vocabulary. The frontend twin is
/// `COMPACTION_SUMMARY_META_KEY` in `src/lib/context-compaction.ts`, which shows
/// a compaction call's output as its summary only under this claim.
pub const COMPACTION_SUMMARY_META_KEY: &str = "codeg.compactionSummary";

/// Hand a synthesized compaction divider — the `_meta.contextCompaction`
/// ToolUse and its paired ToolResult that every parser emits for a compaction —
/// the summary its agent retained, so the reopened divider opens onto the same
/// "Summary" the live one does: the result carries the text, the call carries
/// the claim.
///
/// Returns `false`, touching nothing, unless `blocks` is such a pair still
/// waiting for its summary; a divider takes exactly one.
pub fn attach_compaction_summary(blocks: &mut [ContentBlock], summary: String) -> bool {
    let [ContentBlock::ToolUse {
        meta: Some(serde_json::Value::Object(meta)),
        ..
    }, ContentBlock::ToolResult { output_preview, .. }] = blocks
    else {
        return false;
    };
    if !meta.contains_key("contextCompaction") || output_preview.is_some() {
        return false;
    }
    meta.insert(
        COMPACTION_SUMMARY_META_KEY.to_string(),
        serde_json::Value::Bool(true),
    );
    *output_preview = Some(summary);
    true
}

/// Relocate orphaned tool_result blocks to the turn that contains their matching tool_use.
///
/// After `group_into_turns` splits assistant rounds, async tool execution can cause
/// a tool_result to land in a later turn than its corresponding tool_use.
/// This post-processing step moves such orphaned results back.
pub fn relocate_orphaned_tool_results(turns: &mut Vec<MessageTurn>) {
    // Build map: tool_use_id → turn index
    let mut tool_use_turn: HashMap<String, usize> = HashMap::new();
    for (idx, turn) in turns.iter().enumerate() {
        for block in &turn.blocks {
            if let ContentBlock::ToolUse {
                tool_use_id: Some(ref id),
                ..
            } = block
            {
                tool_use_turn.insert(id.clone(), idx);
            }
        }
    }

    if tool_use_turn.is_empty() {
        return;
    }

    // Collect (source_turn, target_turn, block) for orphaned results
    let mut relocations: Vec<(usize, usize, ContentBlock)> = Vec::new();
    for (turn_idx, turn) in turns.iter().enumerate() {
        for block in &turn.blocks {
            if let ContentBlock::ToolResult {
                tool_use_id: Some(ref id),
                ..
            } = block
            {
                if let Some(&target) = tool_use_turn.get(id) {
                    if target != turn_idx {
                        relocations.push((turn_idx, target, block.clone()));
                    }
                }
            }
        }
    }

    if relocations.is_empty() {
        return;
    }

    // Build set of (turn_idx, tool_use_id) to remove
    let remove_set: HashMap<usize, Vec<String>> = {
        let mut map: HashMap<usize, Vec<String>> = HashMap::new();
        for (from, _, block) in &relocations {
            if let ContentBlock::ToolResult {
                tool_use_id: Some(ref id),
                ..
            } = block
            {
                map.entry(*from).or_default().push(id.clone());
            }
        }
        map
    };

    // Remove from source turns
    for (&turn_idx, ids) in &remove_set {
        turns[turn_idx].blocks.retain(|block| {
            if let ContentBlock::ToolResult {
                tool_use_id: Some(ref id),
                ..
            } = block
            {
                !ids.contains(id)
            } else {
                true
            }
        });
    }

    // Append to target turns
    for (_, target, block) in relocations {
        turns[target].blocks.push(block);
    }

    // Remove turns that became empty after relocation
    turns.retain(|turn| !turn.blocks.is_empty());
}

/// Convert Read tool output from numbered-line format to `{"start_line":N,"content":"..."}`.
///
/// Claude Code embeds line numbers in Read output like `   115→content`.
/// This splits on the `→` delimiter (or tab for older `cat -n` format),
/// extracts the starting line number, and returns clean content.
pub fn structurize_read_tool_output(turns: &mut [MessageTurn]) {
    let mut read_tool_ids: HashSet<String> = HashSet::new();
    for turn in turns.iter() {
        for block in &turn.blocks {
            if let ContentBlock::ToolUse {
                tool_use_id: Some(ref id),
                ref tool_name,
                ..
            } = block
            {
                let name = tool_name.to_lowercase();
                if matches!(
                    name.as_str(),
                    "read" | "read_file" | "readfile" | "read file" | "cat" | "view"
                ) {
                    read_tool_ids.insert(id.clone());
                }
            }
        }
    }

    for turn in turns.iter_mut() {
        for block in turn.blocks.iter_mut() {
            let is_read_result = matches!(
                block,
                ContentBlock::ToolResult { tool_use_id: Some(ref id), .. }
                if read_tool_ids.contains(id)
            );
            if !is_read_result {
                continue;
            }
            if let ContentBlock::ToolResult {
                ref mut output_preview,
                ..
            } = block
            {
                if let Some(ref text) = output_preview {
                    if let Some(json) = strip_numbered_lines(text) {
                        *output_preview = Some(json);
                    }
                }
            }
        }
    }
}

/// Known delimiters between line number and content.
const LINE_NUM_DELIMITERS: &[&str] = &["→", "\t"];

/// Try to split a line at a known delimiter, returning (line_number, content).
fn split_line_number(line: &str) -> Option<(u64, &str)> {
    for delim in LINE_NUM_DELIMITERS {
        if let Some(pos) = line.find(delim) {
            let prefix = line[..pos].trim();
            if let Ok(num) = prefix.parse::<u64>() {
                let content_start = pos + delim.len();
                return Some((num, &line[content_start..]));
            }
        }
    }
    None
}

/// If most lines have a recognized line-number prefix, strip them all
/// and return `{"start_line":N,"content":"clean text"}`.
pub fn strip_numbered_lines(text: &str) -> Option<String> {
    let raw_lines: Vec<&str> = text.lines().collect();
    if raw_lines.len() < 2 {
        return None;
    }

    let matched = raw_lines
        .iter()
        .filter(|l| l.is_empty() || split_line_number(l).is_some())
        .count();
    if matched < raw_lines.len() * 4 / 5 {
        return None;
    }

    let mut start_line: u64 = 1;
    let mut first = true;
    let stripped: Vec<&str> = raw_lines
        .iter()
        .map(|line| {
            if let Some((num, content)) = split_line_number(line) {
                if first {
                    start_line = num;
                    first = false;
                }
                content
            } else {
                first = false;
                *line
            }
        })
        .collect();

    Some(
        serde_json::json!({
            "start_line": start_line,
            "content": stripped.join("\n")
        })
        .to_string(),
    )
}

/// Resolve line numbers for `*** Update File` / `*** Add File` style patches.
///
/// When a hunk header is just `@@` without `-N,M +N,M`, this reads the actual
/// file from disk and matches the context lines to calculate real line numbers.
/// Falls back gracefully if the file doesn't exist or context doesn't match.
pub fn resolve_patch_line_numbers(turns: &mut [MessageTurn], cwd: Option<&str>) {
    for turn in turns.iter_mut() {
        for block in turn.blocks.iter_mut() {
            if let ContentBlock::ToolUse {
                ref tool_name,
                ref mut input_preview,
                ..
            } = block
            {
                let name = tool_name.to_lowercase();
                if !matches!(
                    name.as_str(),
                    "apply_patch" | "edit" | "patch" | "applypatch"
                ) {
                    continue;
                }
                if let Some(ref text) = input_preview {
                    if text.contains("@@\n") || text.contains("@@\r\n") {
                        if let Some(resolved) = resolve_patch_text(text, cwd) {
                            *input_preview = Some(resolved);
                        }
                    }
                }
            }
        }
    }
}

/// Resolve a single patch text, replacing bare `@@` with `@@ -N,M +N,M @@`.
pub fn resolve_patch_text(patch: &str, cwd: Option<&str>) -> Option<String> {
    let mut output = String::with_capacity(patch.len() + 256);
    let mut current_file_path: Option<String> = None;
    let mut file_lines: Option<Vec<String>> = None;
    // Lines the file's earlier hunks added (or, below zero, removed): what
    // separates a hunk's old start from its new one.
    let mut delta: isize = 0;
    let mut any_resolved = false;

    let lines: Vec<&str> = patch.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];

        // Detect file markers
        if line.starts_with("*** Update File: ") || line.starts_with("*** Add File: ") {
            let marker_end = if line.starts_with("*** Update File: ") {
                17
            } else {
                14
            };
            let path = line[marker_end..].trim();
            current_file_path = Some(path.to_string());
            file_lines = load_file_lines(path, cwd);
            delta = 0;
            output.push_str(line);
            output.push('\n');
            i += 1;
            continue;
        }

        // A renamed file is only at its new path once the patch has been
        // applied, so read it there when the old path is gone.
        if let Some(path) = line.strip_prefix("*** Move to: ") {
            if current_file_path.is_some() && file_lines.is_none() {
                file_lines = load_file_lines(path.trim(), cwd);
            }
            output.push_str(line);
            output.push('\n');
            i += 1;
            continue;
        }

        // Detect bare @@ hunk header (no line numbers)
        if line == "@@" {
            if let (Some(ref fl), true) = (&file_lines, current_file_path.is_some()) {
                // Collect context lines from this hunk to find match position
                let hunk_lines = collect_hunk_lines(&lines, i + 1);
                let (old_count, new_count) = hunk_line_counts(&hunk_lines);
                let position = find_hunk_position(fl, &hunk_lines);
                if let Some((start, side)) = position {
                    let (old_start, new_start) = match side {
                        HunkSide::Old => (start, start.saturating_add_signed(delta)),
                        HunkSide::New => (start.saturating_add_signed(-delta).max(1), start),
                    };
                    output.push_str(&format!(
                        "@@ -{},{} +{},{} @@\n",
                        old_start, old_count, new_start, new_count
                    ));
                    any_resolved = true;
                    i += 1;
                    continue;
                }
            }
            // Fallback: keep bare @@
            output.push_str(line);
            output.push('\n');
            i += 1;
            continue;
        }

        // Counted line by line, so a hunk under a header that names its place
        // (`@@ fn main() {`), or under none, moves the ones after it as well.
        if line.starts_with('+') {
            delta += 1;
        } else if line.starts_with('-') {
            delta -= 1;
        }
        output.push_str(line);
        output.push('\n');
        i += 1;
    }

    if any_resolved {
        Some(output)
    } else {
        None
    }
}

/// Load file lines from disk, trying both absolute path and cwd-relative.
pub fn load_file_lines(path: &str, cwd: Option<&str>) -> Option<Vec<String>> {
    use std::fs;
    use std::path::Path;

    let p = Path::new(path);
    if p.is_absolute() {
        if let Ok(content) = fs::read_to_string(p) {
            return Some(content.lines().map(|l| l.to_string()).collect());
        }
    }
    if let Some(base) = cwd {
        let full = Path::new(base).join(path);
        if let Ok(content) = fs::read_to_string(&full) {
            return Some(content.lines().map(|l| l.to_string()).collect());
        }
    }
    None
}

/// Collect lines belonging to a hunk (until the next hunk header, bare or not,
/// or `*** ` marker or end).
fn collect_hunk_lines<'a>(lines: &'a [&'a str], start: usize) -> Vec<&'a str> {
    let mut result = Vec::new();
    for &line in &lines[start..] {
        if line.starts_with("@@") || line.starts_with("*** ") {
            break;
        }
        result.push(line);
    }
    result
}

/// `(old_count, new_count)` of a hunk: the lines it spans before and after.
fn hunk_line_counts(hunk_lines: &[&str]) -> (usize, usize) {
    let mut old_count = 0usize;
    let mut new_count = 0usize;
    for hl in hunk_lines {
        if hl.starts_with(' ') {
            old_count += 1;
            new_count += 1;
        } else if hl.starts_with('-') {
            old_count += 1;
        } else if hl.starts_with('+') {
            new_count += 1;
        }
    }
    (old_count, new_count)
}

/// Which version of the file a hunk's position was found in.
enum HunkSide {
    /// The file before the patch: the position is the hunk's old start.
    Old,
    /// The file after the patch: the position is the hunk's new start.
    New,
}

/// Find where a hunk's context lines match in the file, returning the 1-based
/// line and which side of the hunk that line numbers.
///
/// The file on disk may be in either pre-patch or post-patch state, and may
/// have been further modified. We try three strategies in order:
/// 1. Contiguous match of context+added lines (post-patch file, no further edits)
/// 2. Contiguous match of context+deleted lines (pre-patch file)
/// 3. Subsequence match of context-only lines (file has been further modified)
fn find_hunk_position(file_lines: &[String], hunk_lines: &[&str]) -> Option<(usize, HunkSide)> {
    // Strategy 1: contiguous match of context+added (post-patch)
    let new_view: Vec<&str> = hunk_lines
        .iter()
        .filter(|l| l.starts_with(' ') || l.starts_with('+'))
        .map(|l| &l[1..])
        .collect();
    if let Some(pos) = find_contiguous(file_lines, &new_view) {
        return Some((pos + 1, HunkSide::New));
    }

    // Strategy 2: contiguous match of context+deleted (pre-patch)
    let old_view: Vec<&str> = hunk_lines
        .iter()
        .filter(|l| l.starts_with(' ') || l.starts_with('-'))
        .map(|l| &l[1..])
        .collect();
    if let Some(pos) = find_contiguous(file_lines, &old_view) {
        return Some((pos + 1, HunkSide::Old));
    }

    // Strategy 3: subsequence match of context-only lines (file further modified)
    let ctx_only: Vec<&str> = hunk_lines
        .iter()
        .filter(|l| l.starts_with(' '))
        .map(|l| &l[1..])
        .collect();
    if let Some(pos) = find_subsequence(file_lines, &ctx_only) {
        return Some((pos + 1, HunkSide::New));
    }

    None
}

/// Find contiguous `view` lines in `file_lines`. Returns 0-based start index.
fn find_contiguous(file_lines: &[String], view: &[&str]) -> Option<usize> {
    if view.is_empty() || view.len() > file_lines.len() {
        return None;
    }
    let first = view[0];
    for i in 0..=(file_lines.len() - view.len()) {
        if file_lines[i].as_str() != first {
            continue;
        }
        if view
            .iter()
            .enumerate()
            .all(|(j, v)| file_lines[i + j].as_str() == *v)
        {
            return Some(i);
        }
    }
    None
}

/// Find `needles` as an ordered subsequence in `file_lines` within a small window.
/// Returns 0-based index of the first needle's position.
fn find_subsequence(file_lines: &[String], needles: &[&str]) -> Option<usize> {
    if needles.is_empty() {
        return None;
    }
    let first = needles[0];
    for start in 0..file_lines.len() {
        if file_lines[start].as_str() != first {
            continue;
        }
        let mut cursor = start + 1;
        let mut all_found = true;
        for &needle in &needles[1..] {
            // Allow up to 10 lines gap between consecutive context lines
            let limit = std::cmp::min(cursor + 10, file_lines.len());
            match file_lines[cursor..limit]
                .iter()
                .position(|fl| fl.as_str() == needle)
            {
                Some(offset) => cursor = cursor + offset + 1,
                None => {
                    all_found = false;
                    break;
                }
            }
        }
        if all_found {
            return Some(start);
        }
    }
    None
}

/// Extract the last path component as the folder name.
pub fn folder_name_from_path(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

/// Normalize a filesystem path string for tolerant cross-platform comparison.
/// This intentionally does not hit the filesystem (no canonicalize), and only
/// normalizes separators/casing differences that commonly break exact matching.
pub fn normalize_path_for_matching(path: &str) -> String {
    let mut normalized = path.trim().replace('\\', "/");

    #[cfg(target_os = "windows")]
    {
        if let Some(stripped) = normalized.strip_prefix("//?/") {
            normalized = stripped.to_string();
        }
        normalized = normalized.to_ascii_lowercase();
    }

    while normalized.ends_with('/') {
        if normalized == "/" {
            break;
        }
        // Keep Windows drive root such as "c:/" intact.
        if normalized.len() == 3
            && normalized.as_bytes().get(1) == Some(&b':')
            && normalized.as_bytes().get(2) == Some(&b'/')
        {
            break;
        }
        normalized.pop();
    }

    normalized
}

pub fn path_eq_for_matching(left: &str, right: &str) -> bool {
    normalize_path_for_matching(left) == normalize_path_for_matching(right)
}

#[cfg(test)]
mod route_sanitizer_tests {

    use super::{AgentParser, ParseError, RouteSanitized};
    use crate::acp::agent_mentions::append_agent_routes;
    use crate::acp::types::PromptInputBlock;
    use crate::models::{
        AgentType, ContentBlock, ConversationDetail, ConversationSummary, MessageTurn, TurnRole,
    };

    /// The ledger's question — did the agent get this prompt? — is answered
    /// from the agent's OWN record only, read raw so the operation frame the
    /// display strips still counts; codeg's own transcript never answers.
    #[test]
    fn only_the_agents_own_record_says_whether_it_got_a_prompt() {
        use super::AgentEnv;
        use crate::models::AgentType;
        let dir = tempfile::tempdir().unwrap();
        let frame = crate::acp::agent_mentions::render_operation_frame("pa-abc123").unwrap();
        let line = serde_json::json!({
            "type": "user",
            "message": { "role": "user", "content": [{ "type": "text", "text": format!("go on{frame}") }] }
        });
        // Claude Code: <projects>/<project>/<session>.jsonl.
        let projects = dir.path().join("projects");
        std::fs::create_dir_all(projects.join("-repo")).unwrap();
        std::fs::write(projects.join("-repo").join("s-1.jsonl"), format!("{line}\n")).unwrap();
        let claude = super::sanitized(super::claude::ClaudeParser::with_base_dir(projects));
        assert_eq!(claude.own_record_contains("s-1", "pa-abc123"), Some(true));
        assert_eq!(claude.own_record_contains("s-1", "pa-other"), Some(false));
        assert_eq!(claude.own_record_contains("s-missing", "pa-abc123"), None);
        // Codex: every rollout of the thread, a revert's new file included.
        let day = dir.path().join("sessions").join("2026").join("11").join("07");
        std::fs::create_dir_all(&day).unwrap();
        let thread = "0199a1b2-0000-7000-8000-000000000001";
        std::fs::write(
            day.join(format!("rollout-2026-11-07T10-00-00-{thread}.jsonl")),
            "{\"type\":\"session_meta\"}\n",
        )
        .unwrap();
        std::fs::write(
            day.join(format!(
                "rollout-2026-11-07T11-00-00-{thread}_0199a1b2-0000-7000-8000-000000000002.jsonl"
            )),
            format!("{line}\n"),
        )
        .unwrap();
        let codex = super::sanitized(super::codex::CodexParser::with_base_dir(dir.path().join("sessions")));
        assert_eq!(codex.own_record_contains(thread, "pa-abc123"), Some(true));
        assert_eq!(codex.own_record_contains(thread, "pa-other"), Some(false));
        assert_eq!(
            codex.own_record_contains("0199a1b2-0000-7000-8000-00000000000f", "pa-abc123"),
            None
        );
        // codeg's own transcript of an agent without a store of its own.
        let native = super::build_agent_parser(AgentType::Trae, &AgentEnv::inherited());
        assert_eq!(native.own_record_contains("s-1", "pa-abc123"), None);
    }

    /// The exact bytes `append_agent_routes` puts on the wire — the same thing
    /// every MCP-capable agent then persists into its own transcript.
    fn routing_frame(agent_wire: &str) -> String {
        let mut blocks = vec![PromptInputBlock::Text {
            text: format!("ask [@A](codeg://agent/{agent_wire}) to help"),
        }];
        append_agent_routes(&mut blocks, true);
        match &blocks[1] {
            PromptInputBlock::Text { text } => text.clone(),
            _ => unreachable!("the routing block is text"),
        }
    }

    fn turn(role: TurnRole, text: &str) -> MessageTurn {
        MessageTurn {
            send_id: None,
            extension_appended: Vec::new(),
            id: format!("{role:?}-{}", text.len()),
            role,
            blocks: vec![ContentBlock::Text { text: text.into() }],
            timestamp: "2026-03-01T10:00:00Z".parse().expect("valid timestamp"),
            usage: None,
            duration_ms: None,
            model: None,
            completed_at: None,
        agent_message_id: None,
        }
    }

    fn summary(title: Option<&str>, message_count: u32) -> ConversationSummary {
        ConversationSummary {
            id: "conv-1".into(),
            agent_type: AgentType::ClaudeCode,
            folder_path: None,
            folder_name: None,
            title: title.map(str::to_string),
            started_at: "2026-03-01T10:00:00Z".parse().expect("valid timestamp"),
            ended_at: None,
            message_count,
            model: None,
            git_branch: None,
            parent_id: None,
            parent_tool_use_id: None,
            delegation_call_id: None,
        }
    }

    struct Fixture {
        summary: ConversationSummary,
        turns: Vec<MessageTurn>,
    }

    impl AgentParser for Fixture {
        fn list_conversations(&self) -> Result<Vec<ConversationSummary>, ParseError> {
            Ok(vec![self.summary.clone()])
        }
        fn get_conversation(&self, _id: &str) -> Result<ConversationDetail, ParseError> {
            Ok(ConversationDetail {
                summary: self.summary.clone(),
                turns: self.turns.clone(),
                session_stats: None,
                transcript_watermark: None,
            })
        }
    }

    fn sanitized(fixture: Fixture) -> ConversationDetail {
        RouteSanitized(Box::new(fixture))
            .get_conversation("conv-1")
            .expect("fixture parses")
    }

    /// A title is capped by its parser BEFORE it reaches the decorator, and the
    /// cap has no idea where the frame starts. A short first prompt puts the cut
    /// inside the frame, leaving an opening separator and half a descriptor with
    /// no closing one — which the whole-frame strip pass will not touch.
    #[test]
    fn a_title_truncated_mid_frame_leaks_no_route_metadata() {
        let frame = routing_frame("antigravity");
        // Exactly what `acp_native::first_prompt_title` builds: the prompt's
        // text blocks joined with no separator, then capped at 80.
        let truncated = super::truncate_str(format!("hi{frame}").trim(), 80);
        assert!(
            truncated.contains('\u{001e}')
                && !crate::acp::agent_mentions::contains_internal_frames(&truncated),
            "fixture must straddle the frame, or it proves nothing"
        );

        let fixture = || Fixture {
            summary: summary(Some(&truncated), 1),
            turns: vec![turn(TurnRole::User, &format!("hi\n{frame}"))],
        };
        assert_eq!(sanitized(fixture()).summary.title.as_deref(), Some("hi"));
        // The sidebar reads the list path, which never sees the turns.
        let listed = RouteSanitized(Box::new(fixture()))
            .list_conversations()
            .expect("fixture parses");
        assert_eq!(listed[0].title.as_deref(), Some("hi"));
    }

    #[test]
    fn frames_are_stripped_from_any_agents_history_not_just_codex() {
        // The whole point of the shared decorator: this fixture stands in for
        // claude / gemini / opencode / … , none of which know about the frame.
        let frame = routing_frame("antigravity");
        let visible = "ask [@A](codeg://agent/antigravity) to help";
        let detail = sanitized(Fixture {
            summary: summary(Some(&format!("{visible}\n{frame}")), 2),
            turns: vec![
                turn(TurnRole::User, &format!("{visible}\n{frame}")),
                turn(TurnRole::Assistant, "on it"),
            ],
        });

        assert_eq!(detail.summary.title.as_deref(), Some(visible));
        assert_eq!(detail.turns.len(), 2);
        assert!(matches!(
            detail.turns[0].blocks.as_slice(),
            [ContentBlock::Text { text }] if text == visible
        ));
        assert_eq!(detail.summary.message_count, 2);
    }

    /// The shape `append_agent_routes` ACTUALLY produces: the frame is its own
    /// prompt block, so every parser that keeps one block per recorded text item
    /// (claude's `extract_user_content`, `acp_native`'s `prompt_blocks`) hands
    /// back two. Emptying the second in place used to leave a zero-height text
    /// part that the transcript's `space-y-4` stack still gave a full gap — the
    /// blank band under an `@`-mention bubble reopened from history.
    #[test]
    fn a_frame_in_its_own_block_leaves_no_empty_block_behind() {
        let visible = "ask [@A](codeg://agent/claude_code) to help";
        let mut user = turn(TurnRole::User, visible);
        user.blocks.push(ContentBlock::Text {
            text: routing_frame("claude_code"),
        });
        let detail = sanitized(Fixture {
            summary: summary(Some(visible), 2),
            turns: vec![user, turn(TurnRole::Assistant, "on it")],
        });

        assert_eq!(detail.turns.len(), 2);
        assert!(matches!(
            detail.turns[0].blocks.as_slice(),
            [ContentBlock::Text { text }] if text == visible
        ));
        assert_eq!(detail.summary.message_count, 2);
    }

    /// An agent that joins the prompt's text blocks with a BLANK line leaves the
    /// strip one newline to spare (it absorbs a single adjacent one), and
    /// `whitespace-pre-wrap` paints the survivor as an empty line under the
    /// message — same symptom, different transcript shape.
    #[test]
    fn a_blank_line_before_the_frame_is_not_left_behind() {
        let visible = "ask [@A](codeg://agent/codex) to help";
        let frame = routing_frame("codex");
        let detail = sanitized(Fixture {
            summary: summary(Some(visible), 1),
            turns: vec![turn(TurnRole::User, &format!("{visible}\n\n{frame}"))],
        });

        assert!(matches!(
            detail.turns[0].blocks.as_slice(),
            [ContentBlock::Text { text }] if text == visible
        ));
    }

    /// Antigravity does not persist the prompt verbatim: its ACP server joins
    /// the text blocks with a space and replaces each separator with one, so the
    /// trajectory holds ONE block of prose with the frame trailing it and no
    /// separator anywhere. The whole frame used to render inside the user's
    /// bubble when such a session was reopened — and, sliced by the title cap,
    /// inside the sidebar title as well.
    #[test]
    fn a_frame_an_agent_stored_without_separators_leaves_neither_prose_nor_title() {
        let visible = "ask [@A](codeg://agent/antigravity) to help";
        let frame = routing_frame("antigravity");
        // ` ` block join + each separator rewritten to ` `.
        let persisted = format!("{visible} {}", frame.replace('\u{001e}', " "));
        assert!(!persisted.contains('\u{001e}'), "fixture must lose its separators");

        // The title the parser hands over: folded, then capped mid-frame — the
        // cap is 100 chars and the body alone runs past 500.
        let capped = super::title_from_user_text(&persisted);
        assert!(
            capped.contains("codeg_internal_agent_routes"),
            "fixture must straddle the frame, or the cut proves nothing"
        );
        let detail = sanitized(Fixture {
            summary: summary(Some(&capped), 1),
            turns: vec![turn(TurnRole::User, &persisted)],
        });

        assert!(matches!(
            detail.turns[0].blocks.as_slice(),
            [ContentBlock::Text { text }] if text == visible
        ));
        assert_eq!(detail.summary.title.as_deref(), Some("ask @A to help"));
    }

    /// The 100-char cap can land INSIDE the descriptor prefix rather than
    /// before it, for any first prompt whose prose length falls in a 37-wide
    /// band. A separator can never be halved that way, so this shape only
    /// exists for the agents that rewrite the separators away.
    #[test]
    fn a_title_capped_halfway_through_the_marker_still_leaks_nothing() {
        let prose = format!("{} ask [@A](codeg://agent/antigravity) to help", "x".repeat(66));
        let frame = routing_frame("antigravity");
        let persisted = format!("{prose} {}", frame.replace('\u{001e}', " "));

        let capped = super::title_from_user_text(&persisted);
        let marker = "{\"kind\":\"codeg_internal_agent_routes\"";
        assert!(
            capped.contains("{\"kind\":\"codeg") && !capped.contains(marker),
            "the cap must land INSIDE the marker, or this repeats the previous \
             test — got {capped:?}"
        );

        let detail = sanitized(Fixture {
            summary: summary(Some(&capped), 1),
            turns: vec![turn(TurnRole::User, &persisted)],
        });
        assert_eq!(
            detail.summary.title.as_deref(),
            Some(format!("{} ask @A to help", "x".repeat(66)).as_str())
        );
    }

    #[test]
    fn an_empty_block_the_parser_produced_itself_is_left_in_place() {
        // The drop is scoped to blocks that HELD a frame. An empty text block
        // from anywhere else is the parser's business, not this decorator's, and
        // silently pruning it would hide a bug rather than fix one.
        let mut user = turn(TurnRole::User, "real prompt");
        user.blocks.push(ContentBlock::Text {
            text: String::new(),
        });
        let detail = sanitized(Fixture {
            summary: summary(Some("real prompt"), 1),
            turns: vec![user],
        });

        assert_eq!(detail.turns[0].blocks.len(), 2);
    }

    #[test]
    fn a_turn_whose_only_prose_was_the_frame_keeps_its_image() {
        // Dropping the emptied block must not take the turn with it: an image
        // pasted alongside an `@`-mention is the whole message.
        let mut user = turn(TurnRole::User, &routing_frame("codex"));
        user.blocks.push(ContentBlock::Image {
            data: "QUJD".into(),
            mime_type: "image/png".into(),
            uri: None,
        });
        let detail = sanitized(Fixture {
            summary: summary(None, 1),
            turns: vec![user],
        });

        assert_eq!(detail.turns.len(), 1);
        assert!(matches!(
            detail.turns[0].blocks.as_slice(),
            [ContentBlock::Image { .. }]
        ));
        assert_eq!(detail.summary.message_count, 1);
    }

    #[test]
    fn a_route_only_user_turn_is_dropped_and_uncounted() {
        // Some adapters persist each ACP text block as its own record; the
        // transport-only one must not render as a phantom turn.
        let detail = sanitized(Fixture {
            summary: summary(Some("real prompt"), 3),
            turns: vec![
                turn(TurnRole::User, "real prompt"),
                turn(TurnRole::User, &routing_frame("codex")),
                turn(TurnRole::Assistant, "done"),
            ],
        });

        assert_eq!(detail.turns.len(), 2);
        assert_eq!(detail.summary.message_count, 2);
        assert!(matches!(
            detail.turns[0].blocks.as_slice(),
            [ContentBlock::Text { text }] if text == "real prompt"
        ));
    }

    /// A delegated assistant child's first prompt is the task plus the brief
    /// frame. History shows the task alone — in its own block or joined into
    /// the task's — the title carries no instruction text, and a record that
    /// held only the brief is neither rendered nor counted.
    #[test]
    fn an_assistant_brief_never_surfaces_in_history() {
        let task = "Review the diff in /repo and report findings";
        let brief = crate::acp::agent_mentions::render_assistant_brief(
            "Reviewer",
            "Cite file and line.\n- Be terse",
        )
        .expect("brief");

        let mut own_block = turn(TurnRole::User, task);
        own_block.blocks.push(ContentBlock::Text {
            text: brief.clone(),
        });
        let joined = turn(TurnRole::User, &format!("{task}\n\n{brief}"));
        for user in [own_block, joined] {
            let detail = sanitized(Fixture {
                summary: summary(Some(&format!("{task} {brief}")[..120]), 2),
                turns: vec![user, turn(TurnRole::Assistant, "found two issues")],
            });
            assert_eq!(detail.turns.len(), 2);
            assert!(matches!(
                detail.turns[0].blocks.as_slice(),
                [ContentBlock::Text { text }] if text == task
            ));
            assert_eq!(detail.summary.message_count, 2);
            let title = detail.summary.title.expect("title kept");
            assert!(title.starts_with("Review the diff"));
            assert!(!title.contains("codeg_internal") && !title.contains('\u{1e}'));
        }

        let detail = sanitized(Fixture {
            summary: summary(Some(task), 3),
            turns: vec![
                turn(TurnRole::User, task),
                turn(TurnRole::User, &brief),
                turn(TurnRole::Assistant, "done"),
            ],
        });
        assert_eq!(detail.turns.len(), 2, "the brief-only record is dropped");
        assert_eq!(detail.summary.message_count, 2);
    }

    /// A task dispatch's brief rides in the task's own prompt blocks, after the
    /// task and before the work-task context codeg adds: the ingress scrub
    /// takes its separators, and Claude's parser trims each text block, taking
    /// its last newline. History shows the task and that context, not the
    /// brief.
    #[test]
    fn a_brief_inside_a_tasks_own_prompt_never_surfaces_in_history() {
        let task = "TASK-WORK: look at the bug and report.";
        let context = "—— Work task context ——\nYou are working inside a dedicated git worktree.";
        let brief =
            crate::acp::agent_mentions::render_assistant_brief("Researcher", "Answer briefly.")
                .expect("brief");
        let mut user = turn(TurnRole::User, task);
        user.blocks.push(ContentBlock::Text {
            text: brief.replace('\u{1e}', "").trim().to_string(),
        });
        user.blocks.push(ContentBlock::Text {
            text: context.into(),
        });
        let detail = sanitized(Fixture {
            summary: summary(Some(task), 2),
            turns: vec![user, turn(TurnRole::Assistant, "done")],
        });
        let texts: Vec<&str> = detail.turns[0]
            .blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec![task, context]);
        assert_eq!(detail.summary.message_count, 2);
    }

    #[test]
    fn assistant_turns_and_look_alike_user_prose_are_left_alone() {
        // Only a complete frame that re-renders byte-for-byte is removed, so
        // prose that merely resembles one stays verbatim, on both roles. The
        // separator is scrubbed from every prompt at ingress, so prose a user
        // can actually type is the tag text WITHOUT it.
        let look_alike =
            "see <codeg_internal_agent_routes version=\"2\">note</codeg_internal_agent_routes>";
        // Each frame carries its own nonce, so capture ONE and compare to it.
        let echoed = routing_frame("codex");
        let detail = sanitized(Fixture {
            summary: summary(Some(look_alike), 2),
            turns: vec![
                turn(TurnRole::User, look_alike),
                turn(TurnRole::Assistant, &echoed),
            ],
        });

        assert_eq!(detail.summary.title.as_deref(), Some(look_alike));
        assert_eq!(detail.turns.len(), 2);
        assert!(matches!(
            detail.turns[0].blocks.as_slice(),
            [ContentBlock::Text { text }] if text == look_alike
        ));
        assert!(matches!(
            detail.turns[1].blocks.as_slice(),
            [ContentBlock::Text { text }] if text == &echoed
        ));
    }

    /// The cut is deliberately asymmetric, so pin both halves.
    #[test]
    fn only_a_title_is_cut_at_a_dangling_separator() {
        // A parser caps a title but never a turn's text, so a lone separator is
        // evidence of a sliced frame in the first case and not in the second.
        let dangling = "see \u{001e}<codeg_internal_agent_routes version=\"2\">no";
        let detail = sanitized(Fixture {
            summary: summary(Some(dangling), 1),
            turns: vec![turn(TurnRole::User, dangling)],
        });

        assert_eq!(detail.summary.title.as_deref(), Some("see"));
        assert!(matches!(
            detail.turns[0].blocks.as_slice(),
            [ContentBlock::Text { text }] if text == dangling
        ));
    }

    #[test]
    fn a_title_that_was_only_a_frame_falls_back_to_none() {
        let detail = sanitized(Fixture {
            summary: summary(Some(&routing_frame("codex")), 1),
            turns: vec![turn(TurnRole::Assistant, "hi")],
        });
        assert_eq!(detail.summary.title, None);

        let listed = RouteSanitized(Box::new(Fixture {
            summary: summary(Some(&routing_frame("codex")), 1),
            turns: Vec::new(),
        }))
        .list_conversations()
        .expect("fixture lists");
        assert_eq!(listed[0].title, None);
    }

    /// History takes the frame in whatever form the agent kept it; live only
    /// what Codeg can have written counts, not what a message quotes.
    #[test]
    fn a_frame_without_its_separators_counts_in_history_only() {
        use crate::acp::agent_mentions::{delivery_in, render_operation_frame};
        use codeg_protocol::agent::{ItemBody, UserBlock, UserMessageSource};

        let frame = render_operation_frame("cd-1").expect("a frame");
        let bare = frame.replace('\u{1e}', " ");
        let said = |text: String| ItemBody::UserMessage {
            source: UserMessageSource::Prompt,
            content: vec![UserBlock::Text { text }],
            op_id: None,
        };
        let shown = |source, op_id: Option<&str>| ItemBody::UserMessage {
            source,
            content: vec![UserBlock::Text {
                text: "Done.".to_owned(),
            }],
            op_id: op_id.map(str::to_owned),
        };
        let collab = shown(UserMessageSource::Collab, Some("cd-1"));

        let mut history = said(format!("Done.\n\n{bare}"));
        super::strip_frames(&mut history, delivery_in);
        assert_eq!(history, collab);
        let mut live = said(format!("Done.\n\n{bare}"));
        super::strip_message_frames(&mut live);
        assert_eq!(live, shown(UserMessageSource::Prompt, None));
        let mut live = said(format!("Done.\n\n{frame}"));
        super::strip_message_frames(&mut live);
        assert_eq!(live, collab);
    }

    /// An agent another one started keeps the title its task gave it, and a
    /// session that begins with a report gets none of it.
    #[test]
    fn a_message_between_agents_is_no_title() {
        let introduced = "You are session 10207. Session 10198 (A title long enough to be cut in \
                          the middle) gave you the task below.";
        let report = "<codeg-report session_id=\"10207\" title=\"UI\" status=\"completed\">\nDone.";
        for first in [introduced, report] {
            let title = super::title_from_user_text(&super::truncate_str(first, 80));
            let fixture = || Fixture {
                summary: summary(Some(&title), 1),
                turns: vec![turn(TurnRole::User, first)],
            };
            assert_eq!(sanitized(fixture()).summary.title, None, "{title}");
            let listed = RouteSanitized(Box::new(fixture())).list_conversations();
            assert_eq!(listed.expect("fixture lists")[0].title, None, "{title}");
        }
    }

    /// The extension frames cut a capped title like every other kind, and the
    /// detail keeps the prose a frame was appended to.
    #[test]
    fn a_title_cut_at_an_extension_frame_marker_keeps_the_prose() {
        let frame = crate::acp::agent_mentions::render_send_ref_frame("sr-1").unwrap();
        let truncated = super::truncate_str(&format!("hi{frame}"), 40);
        let detail = sanitized(Fixture {
            summary: summary(Some(&truncated), 1),
            turns: vec![turn(TurnRole::User, &format!("hi{frame}"))],
        });
        assert_eq!(detail.summary.title.as_deref(), Some("hi"));
        assert!(matches!(
            detail.turns[0].blocks.as_slice(),
            [ContentBlock::Text { text }] if text == "hi"
        ));
        let listed = RouteSanitized(Box::new(Fixture {
            summary: summary(Some(&truncated), 1),
            turns: Vec::new(),
        }))
        .list_conversations()
        .expect("fixture lists");
        assert_eq!(listed[0].title.as_deref(), Some("hi"));
    }

    /// Each parser hands back the prompt as its agent stored it; the wrapper
    /// reads the send id off the turn's own `send-ref v1` frame before the
    /// strip — whether the frame rode its own block or the prompt's text, with
    /// separators or without (Antigravity) — and takes it off every other turn
    /// shape untouched.
    #[test]
    fn a_turns_send_ref_is_read_before_its_frame_is_stripped() {
        use crate::acp::agent_mentions::{render_extension_context_frame, render_send_ref_frame};
        let context = render_extension_context_frame("acme.board", "PROJ-1: Login fails").unwrap();
        let send_ref = render_send_ref_frame("sr-0123abc").unwrap();
        // One block per frame (claude's `extract_user_content`, acp_native).
        let mut own_blocks = turn(TurnRole::User, "fix the login");
        own_blocks.blocks.push(ContentBlock::Text { text: context.clone() });
        own_blocks.blocks.push(ContentBlock::Text { text: send_ref.clone() });
        // Everything in one record, as most agents join the text blocks.
        let joined = turn(
            TurnRole::User,
            &format!("fix the login\n\n{context}\n\n{send_ref}"),
        );
        // Antigravity: separators rewritten to spaces.
        let rewritten = turn(
            TurnRole::User,
            &format!("fix the login {context} {send_ref}").replace('\u{1e}', " "),
        );
        let plain = turn(TurnRole::User, "no frame here");
        let reply = turn(TurnRole::Assistant, &format!("echo{send_ref}"));
        let detail = sanitized(Fixture {
            summary: summary(Some("t"), 5),
            turns: vec![own_blocks, joined, rewritten, plain, reply],
        });
        assert_eq!(detail.turns.len(), 5);
        for turn in &detail.turns[..3] {
            assert_eq!(turn.send_id.as_deref(), Some("sr-0123abc"));
            assert!(matches!(
                turn.blocks.as_slice(),
                [ContentBlock::Text { text }] if text.trim() == "fix the login"
            ));
        }
        for turn in &detail.turns[..2] {
            assert!(turn.extension_appended.is_empty(), "an intact frame is stripped silently");
        }
        // Its separators lost, the context is shown as added by an extension.
        let appended: Vec<(&str, &str)> = detail.turns[2]
            .extension_appended
            .iter()
            .map(|a| (a.extension.as_str(), a.text.as_str()))
            .collect();
        assert_eq!(appended, vec![("acme.board", "PROJ-1: Login fails")]);
        assert_eq!(detail.turns[3].send_id, None, "no frame, no send id");
        assert_eq!(detail.turns[4].send_id, None, "only user turns carry one");
    }

    /// An agent that kept the context's text but not the frame (newlines
    /// reflowed, separators gone): the context leaves the turn's text and is
    /// listed in `extension_appended`, in order, with its extension.
    #[test]
    fn a_turn_with_a_degraded_frame_lists_it_as_extension_appended() {
        use crate::acp::agent_mentions::{render_extension_context_frame, render_send_ref_frame};
        let flatten = |frame: String| frame.trim_matches('\u{1e}').replace('\n', " ");
        let first = flatten(render_extension_context_frame("acme.board", "PROJ-1").unwrap());
        let second = flatten(render_extension_context_frame("dev:acme.jira", "line one\nline two").unwrap());
        let send_ref = flatten(render_send_ref_frame("sr-7").unwrap());
        let detail = sanitized(Fixture {
            summary: summary(Some("t"), 1),
            turns: vec![turn(
                TurnRole::User,
                &format!("fix the login {first} {second} {send_ref}"),
            )],
        });
        let parsed = &detail.turns[0];
        assert!(matches!(
            parsed.blocks.as_slice(),
            [ContentBlock::Text { text }] if text == "fix the login"
        ));
        let appended: Vec<(&str, &str)> = parsed
            .extension_appended
            .iter()
            .map(|a| (a.extension.as_str(), a.text.as_str()))
            .collect();
        assert_eq!(
            appended,
            vec![("acme.board", "PROJ-1"), ("dev:acme.jira", "line one\nline two")]
        );
        assert_eq!(parsed.send_id.as_deref(), Some("sr-7"));

        // Prose that merely names the kind stays prose, unmarked.
        let prose = "see {\"kind\":\"codeg_internal_extension_context\"} please";
        let detail = sanitized(Fixture {
            summary: summary(Some("t"), 1),
            turns: vec![turn(TurnRole::User, prose)],
        });
        assert!(detail.turns[0].extension_appended.is_empty());
        assert!(matches!(
            detail.turns[0].blocks.as_slice(),
            [ContentBlock::Text { text }] if text == prose
        ));
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::{
        backfill_turn_durations, fold_reference_links, infer_context_window_max_tokens,
        is_safe_subagent_id, latest_turn_total_usage_tokens, merge_context_window_stats,
        path_eq_for_matching, subagent_transcript_paths, title_from_user_text, title_in_words,
    };
    use crate::models::{MessageTurn, SessionStats, TurnRole, TurnUsage};

    #[test]
    fn bare_hunks_after_one_that_adds_lines_keep_old_and_new_starts_apart() {
        let dir = tempfile::tempdir().unwrap();
        // The file as it is after the patch: the first hunk added two lines.
        std::fs::write(
            dir.path().join("notes.txt"),
            "a\nb\nc\nnew 1\nnew 2\nd\ne\nf\ng\nh\ni\nj\nx 2\nk\n",
        )
        .unwrap();
        let patch = "*** Begin Patch\n\
                     *** Update File: notes.txt\n\
                     @@\n b\n c\n+new 1\n+new 2\n d\n\
                     @@\n i\n j\n-x\n+x 2\n k\n\
                     *** End Patch\n";

        let resolved = super::resolve_patch_text(patch, dir.path().to_str()).unwrap();

        assert!(resolved.contains("@@ -2,3 +2,5 @@\n"), "{resolved}");
        // Line 11 of the new file was line 9 before the two added lines.
        assert!(resolved.contains("@@ -9,4 +11,4 @@\n"), "{resolved}");
    }

    #[test]
    fn bare_hunks_found_in_the_file_before_the_patch_number_the_new_side_from_it() {
        let dir = tempfile::tempdir().unwrap();
        // The file as a permission request sees it: nothing applied yet.
        std::fs::write(
            dir.path().join("notes.txt"),
            "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nx\nk\n",
        )
        .unwrap();
        let patch = "*** Begin Patch\n\
                     *** Update File: notes.txt\n\
                     @@\n b\n-c\n-d\n e\n\
                     @@\n i\n j\n-x\n+x 2\n k\n\
                     *** End Patch\n";

        let resolved = super::resolve_patch_text(patch, dir.path().to_str()).unwrap();

        assert!(resolved.contains("@@ -2,4 +2,2 @@\n"), "{resolved}");
        assert!(resolved.contains("@@ -9,4 +7,4 @@\n"), "{resolved}");
    }

    #[test]
    fn hunks_under_a_named_header_or_none_still_move_the_bare_ones_after_them() {
        let dir = tempfile::tempdir().unwrap();
        // The file as it is after the patch, which added a line in each of its
        // first three hunks.
        std::fs::write(
            dir.path().join("notes.txt"),
            "a\nnew 1\nb\nc\nnew 2\nd\ne\nnew 3\nf\ng\nx 2\nh\n",
        )
        .unwrap();
        let patch = "*** Begin Patch\n\
                     *** Update File: notes.txt\n a\n+new 1\n b\n\
                     @@\n c\n+new 2\n d\n\
                     @@ d\n e\n+new 3\n f\n\
                     @@\n g\n-x\n+x 2\n h\n\
                     *** End Patch\n";

        let resolved = super::resolve_patch_text(patch, dir.path().to_str()).unwrap();

        // Counts only its own lines, not those under the named header after it.
        assert!(resolved.contains("@@ -3,2 +4,3 @@\n"), "{resolved}");
        assert!(resolved.contains("@@ d\n"), "{resolved}");
        assert!(resolved.contains("@@ -7,3 +10,3 @@\n"), "{resolved}");
    }

    #[test]
    fn everything_is_read_once_and_in_order() {
        for count in [0, 1, 3, 100] {
            let items: Vec<usize> = (0..count).collect();
            let reads = std::sync::atomic::AtomicUsize::new(0);
            let read = super::read_all(&items, |item| {
                reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                // The first ones take longest.
                std::thread::sleep(std::time::Duration::from_micros((count - item) as u64));
                item * 2
            });
            assert_eq!(read, items.iter().map(|item| item * 2).collect::<Vec<_>>());
            assert_eq!(reads.into_inner(), count);
        }
    }

    #[test]
    fn folded_spend_rides_the_turn_speaking_then_matched_by_time_not_order() {
        let at = |s: &str| s.parse::<chrono::DateTime<Utc>>().unwrap();
        let reply = |ts: &str| MessageTurn {
            send_id: None,
            extension_appended: Vec::new(),
            id: ts.to_string(),
            role: TurnRole::Assistant,
            blocks: Vec::new(),
            timestamp: at(ts),
            usage: None,
            duration_ms: None,
            model: None,
            completed_at: None,
            agent_message_id: None,
        };
        let spend = TurnUsage {
            input_tokens: 5,
            ..Default::default()
        };
        // Kept in sequence order, not time order.
        let mut turns = vec![
            reply("2026-03-01T23:50:00Z"),
            reply("2026-03-02T00:01:00Z"),
            reply("2026-03-01T23:55:00Z"),
        ];
        // Speaking at 23:59 was the 23:55 reply — not the nearer 00:01 one,
        // which would move the spend to the next day.
        assert!(super::add_usage_to_turn_current_at(
            &mut turns,
            Some(at("2026-03-01T23:59:00Z")),
            &spend
        ));
        assert!(turns[2].usage.is_some() && turns[0].usage.is_none() && turns[1].usage.is_none());
        // Older than every reply: the first one, not the last.
        super::add_usage_to_turn_current_at(&mut turns, Some(at("2026-03-01T08:00:00Z")), &spend);
        assert!(turns[0].usage.is_some());
        // Nowhere to go: reported, not dropped silently.
        let mut none: Vec<MessageTurn> = Vec::new();
        assert!(!super::add_usage_to_turn_current_at(
            &mut none, None, &spend
        ));
    }

    #[test]
    fn subagent_transcripts_are_found_at_any_depth_but_only_as_agent_files_below_the_top() {
        let root = std::env::temp_dir().join(format!("codeg-subwalk-{}", uuid::Uuid::new_v4()));
        let session = root.join("sess.jsonl");
        let sub = root.join("sess").join("subagents");
        let run = sub.join("workflows").join("wf_1");
        std::fs::create_dir_all(&run).unwrap();
        for file in [
            sub.join("agent-a.jsonl"),
            sub.join("task-7.jsonl"),
            sub.join("agent-a.meta.json"),
            run.join("agent-w.jsonl"),
            run.join("journal.jsonl"),
        ] {
            std::fs::write(&file, "{}\n").unwrap();
        }
        // A resumed run's directory is a link to where the run started, whose
        // own session counts it: never followed.
        #[cfg(unix)]
        {
            let elsewhere = root.join("other").join("wf_2");
            std::fs::create_dir_all(&elsewhere).unwrap();
            std::fs::write(elsewhere.join("agent-x.jsonl"), "{}\n").unwrap();
            std::os::unix::fs::symlink(&elsewhere, sub.join("workflows").join("wf_2")).unwrap();
        }

        let found = subagent_transcript_paths(&session);
        assert_eq!(
            found,
            vec![
                sub.join("agent-a.jsonl"),
                sub.join("task-7.jsonl"),
                run.join("agent-w.jsonl"),
            ]
        );
        assert!(subagent_transcript_paths(&root.join("missing.jsonl")).is_empty());

        std::fs::remove_dir_all(&root).ok();
    }

    /// A turn that starts and ends at `start_s`/`end_s` seconds past a fixed
    /// epoch, so a test reads as a small timeline.
    fn at(role: TurnRole, start_s: i64, end_s: i64) -> MessageTurn {
        let base = "2026-03-01T10:00:00Z"
            .parse::<chrono::DateTime<Utc>>()
            .expect("valid base timestamp");
        MessageTurn {
            send_id: None,
            extension_appended: Vec::new(),
            id: format!("t-{start_s}"),
            role,
            blocks: Vec::new(),
            timestamp: base + chrono::Duration::seconds(start_s),
            usage: None,
            duration_ms: None,
            model: None,
            completed_at: Some(base + chrono::Duration::seconds(end_s)),
        agent_message_id: None,
        }
    }

    fn durations(turns: &[MessageTurn]) -> Vec<Option<u64>> {
        turns.iter().map(|t| t.duration_ms).collect()
    }

    #[test]
    fn backfilled_durations_tile_the_turn_instead_of_restating_it() {
        // One prompt at t=0 answered by three assistant sub-turns (thinking,
        // a tool round, the final message). The UI merges these into one card
        // by summing, so the sum must be the reply's wall time (30s) — the
        // regression this guards is each sub-turn reporting elapsed-since-
        // prompt (10 + 25 + 30 = 65s for a 30s reply).
        let mut turns = vec![
            at(TurnRole::User, 0, 0),
            at(TurnRole::Assistant, 3, 10),
            at(TurnRole::Assistant, 12, 25),
            at(TurnRole::Assistant, 26, 30),
        ];
        backfill_turn_durations(&mut turns, &[]);

        assert_eq!(
            durations(&turns),
            vec![None, Some(10_000), Some(15_000), Some(5_000)]
        );
        let total: u64 = turns.iter().filter_map(|t| t.duration_ms).sum();
        assert_eq!(total, 30_000, "sub-turns must partition the 30s reply");
    }

    #[test]
    fn backfill_never_charges_a_reply_for_the_user_thinking_time_before_it() {
        // Reply 1 ends at t=10; the user sits for an hour before prompting
        // again at t=3610. Reply 2 took 5s, not 3615.
        let mut turns = vec![
            at(TurnRole::User, 0, 0),
            at(TurnRole::Assistant, 3, 10),
            at(TurnRole::User, 3610, 3610),
            at(TurnRole::Assistant, 3612, 3615),
        ];
        backfill_turn_durations(&mut turns, &[]);

        assert_eq!(
            durations(&turns),
            vec![None, Some(10_000), None, Some(5_000)]
        );
    }

    #[test]
    fn backfill_leaves_agent_reported_durations_untouched() {
        let mut turns = vec![at(TurnRole::User, 0, 0), at(TurnRole::Assistant, 3, 10)];
        turns[1].duration_ms = Some(4_200);
        backfill_turn_durations(&mut turns, &[]);

        assert_eq!(turns[1].duration_ms, Some(4_200));
    }

    #[test]
    fn a_turn_start_marker_anchors_a_reply_whose_prompt_is_not_a_parsed_turn() {
        // Codex records `task_started` even when the prompt itself never
        // surfaces as a user turn (injected/deduped context). Without the
        // marker, reply 2 would measure from reply 1's end at t=10 and report
        // an hour; with it, from the marker at t=3600.
        let base = "2026-03-01T10:00:00Z"
            .parse::<chrono::DateTime<Utc>>()
            .expect("valid base timestamp");
        let mut turns = vec![
            at(TurnRole::User, 0, 0),
            at(TurnRole::Assistant, 3, 10),
            at(TurnRole::Assistant, 3612, 3615),
        ];
        backfill_turn_durations(&mut turns, &[base + chrono::Duration::seconds(3600)]);

        assert_eq!(durations(&turns), vec![None, Some(10_000), Some(15_000)]);
    }

    #[test]
    fn backfill_skips_a_reply_with_no_boundary_and_survives_out_of_order_records() {
        // A transcript that opens mid-reply has nothing to measure the first
        // turn against — better a missing chip than an invented span. And a
        // turn that ends BEFORE the previous one must neither produce a
        // negative span nor rewind the boundary for the turn after it.
        let mut turns = vec![
            at(TurnRole::Assistant, 0, 10),
            at(TurnRole::Assistant, 4, 6),
            at(TurnRole::Assistant, 12, 20),
        ];
        backfill_turn_durations(&mut turns, &[]);

        assert_eq!(durations(&turns), vec![None, None, Some(10_000)]);
    }

    #[test]
    fn safe_subagent_id_accepts_plain_ids_and_rejects_traversal() {
        // Real CodeBuddy / Claude sub-agent ids are plain tokens.
        assert!(is_safe_subagent_id("agent-cdd7c1ea"));
        assert!(is_safe_subagent_id("agent-test01"));
        // Every escape vector is rejected — including the Windows-only drive
        // colon that the old `/ \\ ..`-only guard let through.
        for hostile in [
            "",
            "..",
            "../../etc/passwd",
            "a/b",
            "a\\b",
            "C:evil",
            "C:\\Windows\\System32",
            "a\0b",
        ] {
            assert!(
                !is_safe_subagent_id(hostile),
                "expected rejection for {hostile:?}"
            );
        }
    }

    #[test]
    fn fold_reference_links_reduces_links_to_labels() {
        // Plain prose is untouched.
        assert_eq!(fold_reference_links("hello world"), "hello world");
        // A file link folds to its label; surrounding text is preserved.
        assert_eq!(
            fold_reference_links("看看 [README.md](file:///Users/x/README.md) 这是什么"),
            "看看 README.md 这是什么"
        );
        // codeg:// links fold too; an agent mention keeps its `@`.
        assert_eq!(
            fold_reference_links("调用 [@Codex CLI](codeg://agent/codex) 执行"),
            "调用 @Codex CLI 执行"
        );
        // Multiple links in one string.
        assert_eq!(
            fold_reference_links("compare [a.ts](file:///a.ts) and [b.ts](file:///b.ts)"),
            "compare a.ts and b.ts"
        );
    }

    /// The same cases as `reference-link.test.ts`.
    #[test]
    fn a_title_cut_in_a_reference_reads_as_its_label() {
        for (title, words) in [
            (
                "[@Codex CLI](codeg://agent/codex) [@Pi · low](codeg://agent",
                "@Codex CLI @Pi · low",
            ),
            ("调用 [@Codex](codeg://agent/codex) [@Pi](", "调用 @Codex @Pi"),
            ("see [@Codex CL", "see @Codex CL"),
            ("see [@Codex CLI]", "see @Codex CLI"),
            ("see [@", "see"),
            ("what is [a (1).png](<file:///tmp/a (1", "what is a (1).png"),
            ("look [a.png](file:///Users/x/new...", "look a.png"),
            ("ask [@Pi](cod...", "ask @Pi"),
            // Nothing of the kind.
            ("fix [WIP] the page", "fix [WIP] the page"),
            ("call f[0](x", "call f[0](x"),
            ("a list [1, 2", "a list [1, 2"),
            ("plain", "plain"),
        ] {
            assert_eq!(title_in_words(title), words, "{title}");
        }
    }

    #[test]
    fn fold_reference_links_handles_escapes_and_angle_destinations() {
        // A `<…>`-wrapped destination (spaces/parens in the path) still folds.
        assert_eq!(
            fold_reference_links("[report (1).pdf](<file:///tmp/report (1).pdf>)"),
            "report (1).pdf"
        );
        // Escaped punctuation in the label is unescaped.
        assert_eq!(fold_reference_links("[a\\]b\\(c](file:///x)"), "a]b(c");
        // A balanced nested-bracket label closes at the outer `]`.
        assert_eq!(fold_reference_links("[a [b]](https://x)"), "a [b]");
        // A later link is recovered after a stray/unbalanced `[`.
        assert_eq!(fold_reference_links("[a [b](url)"), "[a b");
    }

    #[test]
    fn fold_reference_links_matches_js_whitespace_class() {
        // Parity with the frontend `foldReferenceLinks`, whose destination scan
        // uses ECMAScript `/\s/` rather than Rust's `char::is_whitespace()`. The
        // two classes differ on exactly these code points (verified against the
        // TS module): U+FEFF (BOM) and U+00A0 (NBSP) ARE JS whitespace, so a bare
        // destination containing them is malformed and the text stays raw…
        assert_eq!(
            fold_reference_links("[a](foo\u{FEFF}bar)"),
            "[a](foo\u{FEFF}bar)"
        );
        assert_eq!(
            fold_reference_links("[a](foo\u{00A0}bar)"),
            "[a](foo\u{00A0}bar)"
        );
        // …while U+0085 (NEL) is NOT JS whitespace, so it is an ordinary
        // destination char and the link folds (Rust's is_whitespace would have
        // wrongly rejected it).
        assert_eq!(fold_reference_links("[a](foo\u{0085}bar)"), "a");
    }

    #[test]
    fn fold_reference_links_leaves_malformed_fragments_raw() {
        // An unterminated link (no closing `)`) is left verbatim — exactly the
        // truncated-title shape this fix keeps from ever being stored.
        assert_eq!(
            fold_reference_links("[oops no close](file:///x"),
            "[oops no close](file:///x"
        );
        // An empty-label `[](x)` is not a link.
        assert_eq!(fold_reference_links("[](x)"), "[](x)");
        // A bare destination with an unescaped space is malformed.
        assert_eq!(fold_reference_links("[a](foo bar)"), "[a](foo bar)");
    }

    #[test]
    fn title_from_user_text_folds_before_truncating() {
        // The regression: a long percent-encoded file mention used to be
        // truncated mid-destination into an unterminable `[label](file://…`
        // fragment. Folding first yields the short, clean filename.
        let long_path = "%E5%85%A8".repeat(40); // > 100 chars when raw
        let raw = format!("[全天候运维.xlsx](file:///Users/xggz/Desktop/{long_path}.xlsx)");
        assert!(raw.chars().count() > 100, "fixture must exceed the cap");
        assert_eq!(title_from_user_text(&raw), "全天候运维.xlsx");
    }

    #[test]
    fn title_from_user_text_still_caps_plain_prose() {
        let long = "x".repeat(250);
        let title = title_from_user_text(&long);
        assert_eq!(title.chars().count(), 103); // 100 + "..."
        assert!(title.ends_with("..."));
    }

    #[test]
    fn infers_model_context_limits() {
        assert_eq!(
            infer_context_window_max_tokens(Some("claude-sonnet-4-6")),
            Some(200_000)
        );
        // gemini-cli's `tokenLimit()` is 1 << 20, not a round million.
        assert_eq!(
            infer_context_window_max_tokens(Some("gemini-2.5-pro")),
            Some(1_048_576)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("gemma-4-31b-it")),
            Some(256_000)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("claude-sonnet-4-6 [1.5M]")),
            Some(1_500_000)
        );
        // The 1M lane also travels as a bare id token (`-1m`), which is how the
        // SDK — and therefore every agent that records the resolved id — spells
        // it. `\b1m\b` must not fire on an embedded run like `10m`.
        assert_eq!(
            infer_context_window_max_tokens(Some("claude-opus-4-6-1m")),
            Some(1_000_000)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("my-gateway/claude-opus-4-6-1m")),
            Some(1_000_000)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("claude-opus-4-6-10m-preview")),
            Some(200_000)
        );
        // Natively 1M models need no marker: Claude Code's baked catalog
        // (CLI 2.1.293) flags Opus from 4.7, Sonnet from 5, Haiku from 5.5 and
        // every Fable and Mythos as `native_1m` (CLI 2.1.321 adds Fable 5.2 and
        // Mythos 5.2, CLI 2.1.354 Opus 5.6 and Sonnet 5.6).
        for model in [
            "claude-haiku-5-5",
            "claude-sonnet-5",
            "claude-sonnet-5-5",
            "claude-sonnet-5-6",
            "claude-sonnet-5-20260101",
            "claude-opus-4-7",
            "claude-opus-4-8",
            "claude-opus-5",
            "claude-opus-5-5",
            "claude-opus-5-6",
            "claude-fable-5",
            "claude-fable-5-1",
            "claude-fable-5-2",
            "claude-mythos-5-1",
            "claude-mythos-5-2",
            "anthropic/claude-opus-4.7",
            "claude-opus-4-7@20260101",
        ] {
            assert_eq!(
                infer_context_window_max_tokens(Some(model)),
                Some(1_000_000),
                "{model}"
            );
        }
        // The older models stay on the 200K default lane, snapshot dates
        // included (`-20251001` is not a minor version).
        for model in [
            "claude-haiku-4-5",
            "claude-haiku-4-5-20251001",
            "claude-sonnet-4-5",
            "claude-opus-4-6",
            "claude-opus-4-20250514",
            "claude-3-7-sonnet-20250219",
            "claude-mythos-preview",
        ] {
            assert_eq!(
                infer_context_window_max_tokens(Some(model)),
                Some(200_000),
                "{model}"
            );
        }
        // Grok context windows per x.ai docs: grok-4.5 = 500K, grok-4.3 /
        // grok-4.20 = 1M, the coding/build models = 256K (grok-code-fast-1
        // despite "fast"), the general -fast variants = 2M, and any unknown
        // grok model falls back to the conservative 256K.
        assert_eq!(
            infer_context_window_max_tokens(Some("grok-4.5")),
            Some(500_000)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("grok-4.3")),
            Some(1_000_000)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("grok-4.20-0309-reasoning")),
            Some(1_000_000)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("grok-build-0.1")),
            Some(256_000)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("grok-code-fast-1")),
            Some(256_000)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("grok-4-fast")),
            Some(2_000_000)
        );
        // Cursor's Composer rides in grok's model list; the "fast" in its name
        // must NOT put it on grok's own 2M lane.
        assert_eq!(
            infer_context_window_max_tokens(Some("grok-composer-2.5-fast")),
            Some(256_000)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("grok-7-experimental")),
            Some(256_000)
        );
        // gpt-6 shares gpt-5's 272K/95% profile, so it takes the same effective
        // window instead of falling through to `None`.
        assert_eq!(
            infer_context_window_max_tokens(Some("gpt-6-astra")),
            Some(258_000)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("gpt-5.6-sol")),
            Some(258_000)
        );
        // …bar GPT-6.1 Terra, whose catalog window is 500K at the same 95%.
        assert_eq!(
            infer_context_window_max_tokens(Some("gpt-6.1-terra")),
            Some(475_000)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("openai/gpt-6.1-terra")),
            Some(475_000)
        );
        // codex 0.170 moves GPT-6.1 Sol to 500K and ships GPT-6.2 Sol there;
        // GPT-6.2 Astra keeps the 272K profile.
        assert_eq!(
            infer_context_window_max_tokens(Some("gpt-6.1-sol")),
            Some(475_000)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("gpt-6.2-sol")),
            Some(475_000)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("gpt-6.2-astra")),
            Some(258_000)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("gpt-6.3-astra")),
            Some(258_000)
        );
        // Kimi's k3 family is the 1M lane; k2.x stays on 256K. The provider
        // prefix and the `:tag` suffix are stripped before matching, and the
        // whole id is lowercased, so the catalog's `Kimi-K3-TEE` /
        // `moonshotai/kimi-k3` / `kimi-k3:fast` spellings all land on 1M.
        assert_eq!(
            infer_context_window_max_tokens(Some("kimi-k3")),
            Some(1_048_576)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("moonshotai/kimi-k3")),
            Some(1_048_576)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("kimi-k3:fast")),
            Some(1_048_576)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("Kimi-K3-TEE")),
            Some(1_048_576)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("kimi-k2.7-code")),
            Some(262_144)
        );
        assert_eq!(
            infer_context_window_max_tokens(Some("kimi-k2.6")),
            Some(262_144)
        );
        assert_eq!(infer_context_window_max_tokens(Some("unknown-model")), None);
    }

    #[test]
    fn picks_latest_turn_usage_total_tokens() {
        let timestamp = Utc::now();
        let turns = vec![
            MessageTurn {
                send_id: None,
                extension_appended: Vec::new(),
                id: "turn-0".to_string(),
                role: TurnRole::Assistant,
                blocks: vec![],
                timestamp,
                usage: Some(TurnUsage {
                    input_tokens: 10,
                    output_tokens: 20,
                    cache_creation_input_tokens: 30,
                    cache_read_input_tokens: 40,
                }),
                duration_ms: None,
                model: None,
                completed_at: None,
            agent_message_id: None,
            },
            MessageTurn {
                send_id: None,
                extension_appended: Vec::new(),
                id: "turn-1".to_string(),
                role: TurnRole::Assistant,
                blocks: vec![],
                timestamp,
                usage: Some(TurnUsage {
                    input_tokens: 11,
                    output_tokens: 21,
                    cache_creation_input_tokens: 31,
                    cache_read_input_tokens: 41,
                }),
                duration_ms: None,
                model: None,
                completed_at: None,
            agent_message_id: None,
            },
        ];

        assert_eq!(latest_turn_total_usage_tokens(&turns), Some(104));
    }

    #[test]
    fn merges_context_window_stats() {
        let merged = merge_context_window_stats(None, Some(1500), Some(3000))
            .expect("context stats should exist");
        assert_eq!(merged.context_window_used_tokens, Some(1500));
        assert_eq!(merged.context_window_max_tokens, Some(3000));
        assert!(merged.total_usage.is_none());
        let percent = merged
            .context_window_usage_percent
            .expect("usage percent should exist");
        assert!((percent - 50.0).abs() < f64::EPSILON);

        let existing = Some(SessionStats {
            total_usage: Some(TurnUsage {
                input_tokens: 1,
                output_tokens: 2,
                cache_creation_input_tokens: 3,
                cache_read_input_tokens: 4,
            }),
            total_tokens: Some(10),
            total_duration_ms: 100,
            context_window_used_tokens: None,
            context_window_max_tokens: None,
            context_window_usage_percent: None,
        });
        let merged_existing =
            merge_context_window_stats(existing, Some(200), Some(1000)).expect("merged");
        assert_eq!(merged_existing.total_tokens, Some(10));
        assert_eq!(merged_existing.context_window_used_tokens, Some(200));
        assert_eq!(merged_existing.context_window_max_tokens, Some(1000));
    }

    #[test]
    fn bare_hunks_of_a_moved_file_are_numbered_from_where_it_moved() {
        let dir = tempfile::tempdir().unwrap();
        // After the patch only the new path exists.
        std::fs::write(dir.path().join("new.txt"), "a\nb\nc 2\nd\n").unwrap();
        let patch = "*** Begin Patch\n\
                     *** Update File: old.txt\n\
                     *** Move to: new.txt\n\
                     @@\n b\n-c\n+c 2\n d\n\
                     *** End Patch\n";

        let resolved = super::resolve_patch_text(patch, dir.path().to_str()).unwrap();

        assert!(
            resolved.contains("*** Move to: new.txt\n@@ -2,3 +2,3 @@\n"),
            "{resolved}"
        );
    }

    #[test]
    fn bare_hunks_of_a_file_not_moved_yet_are_numbered_from_the_old_path() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("old.txt"), "a\nb\nc\nd\n").unwrap();
        // The move will overwrite this file, where the hunk would sit lower.
        std::fs::write(dir.path().join("new.txt"), "x\ny\nz\nb\nc\nd\n").unwrap();
        let patch = "*** Begin Patch\n\
                     *** Update File: old.txt\n\
                     *** Move to: new.txt\n\
                     @@\n b\n-c\n+c 2\n d\n\
                     *** End Patch\n";

        let resolved = super::resolve_patch_text(patch, dir.path().to_str()).unwrap();

        assert!(
            resolved.contains("*** Move to: new.txt\n@@ -2,3 +2,3 @@\n"),
            "{resolved}"
        );
    }

    #[test]
    fn path_matching_handles_separator_differences() {
        assert!(path_eq_for_matching(
            "/Users/demo/workspace/codeg",
            "/Users/demo/workspace/codeg/"
        ));
        assert!(path_eq_for_matching(
            "C:\\Users\\demo\\workspace\\codeg",
            "C:/Users/demo/workspace/codeg"
        ));
    }
}
