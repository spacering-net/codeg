//! Static catalog data for the built-in agents (DESIGN §8.1).
//!
//! One [`AgentRecord`] per built-in [`AgentType`] holds what is fixed about
//! the kind: protocol, install routes, floor and tested version, home
//! variables, account modes, sign-in methods, static [`SessionCapabilities`],
//! settings sections, onboarding order, and three agent-specific lists
//! (Claude Code's own entrypoints, Pi's quota patterns, Codex's `-c` keys).
//! Readiness, install, instances, sign-in, sources and the UI read these
//! records instead of matching on `AgentType`.
//!
//! # Format
//!
//! One JSON file per kind, `data/<wire name>.json` (the name
//! [`AgentType::as_wire`] gives), compiled in with `include_str!` and parsed
//! once, on first use. Each file is the serde form of one [`AgentRecord`] and
//! follows the contract's convention (`codeg_protocol::agent`): `snake_case`
//! field and enum names, tagged unions under a `"type"` field. Unknown fields
//! are rejected; `static_caps` writes every flag, because a flag left out
//! reads as its least capable value. JSON rather than a Rust table so the
//! scheduled CI diff (§8.8) can read the Pi patterns and the Codex keys
//! without building Codeg.
//!
//! The tests load every file, so a bad one fails CI; [`all`] panics if one
//! ever ships.

mod version;

#[cfg(test)]
mod tests;

pub use version::Version;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use codeg_protocol::agent::{
    AccountMode, ApprovalEnforcement, ContextUsageSupport, ForkSupport, KeyForm, LimitKind,
    McpDelivery, PromptCapabilities, RewindSupport, SessionCapabilities, SteeringMode,
};
use codeg_protocol::models::AgentType;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

/// The data files, by wire name.
const DATA: &[(&str, &str)] = &[
    ("claude_code", include_str!("data/claude_code.json")),
    ("codex", include_str!("data/codex.json")),
    ("open_code", include_str!("data/open_code.json")),
    ("gemini", include_str!("data/gemini.json")),
    ("open_claw", include_str!("data/open_claw.json")),
    ("cline", include_str!("data/cline.json")),
    ("hermes", include_str!("data/hermes.json")),
    ("code_buddy", include_str!("data/code_buddy.json")),
    ("kimi_code", include_str!("data/kimi_code.json")),
    ("pi", include_str!("data/pi.json")),
    ("grok", include_str!("data/grok.json")),
    ("cursor", include_str!("data/cursor.json")),
    ("deepseek", include_str!("data/deepseek.json")),
    ("qoder", include_str!("data/qoder.json")),
    ("antigravity", include_str!("data/antigravity.json")),
    ("kiro", include_str!("data/kiro.json")),
    ("zcode", include_str!("data/zcode.json")),
    ("trae", include_str!("data/trae.json")),
    ("command_code", include_str!("data/command_code.json")),
    ("minimax_code", include_str!("data/minimax_code.json")),
    ("copilot", include_str!("data/copilot.json")),
];

/// The static capabilities of a kind without a record (a custom ACP agent).
///
/// Static capabilities are upper bounds: the effective set is static ∩
/// negotiated (`codeg_acp::driver::capabilities::effective`). So every flag a
/// session negotiates is fully open here and the handshake decides it. Only
/// the flags no session negotiates are conservative: reading MCP servers from
/// the agent's own config, resuming after background work, and work outside a
/// prompt turn. A built-in ACP record differs from this only where Codeg
/// knows its kind: the fork point and `_session/rewind` are honoured per kind,
/// plus the three conservative flags, MCP delivery, and a message sent during a
/// turn that the agent keeps for after it (Cline 3.0.77).
pub const GENERIC_ACP_CAPS: SessionCapabilities = SessionCapabilities {
    fork: ForkSupport::Checkpoint,
    rewind: RewindSupport::Files,
    compact: true,
    steering: SteeringMode::Inject,
    steering_accepts_attachments: true,
    goal: true,
    async_tasks: true,
    prompt: PromptCapabilities {
        image: true,
        audio: true,
        embedded_context: true,
    },
    mcp_delivery: McpDelivery::Wire,
    reads_own_mcp_config: false,
    own_titles: true,
    approval_enforcement: ApprovalEnforcement::Agent,
    reports_rate_limits: true,
    context_usage: ContextUsageSupport::Report,
    resumes_after_background_work: false,
    out_of_turn_activity: false,
};

/// Stands for the chosen provider id in [`LoginCommand::args`] (Pi).
const PROVIDER_PLACEHOLDER: &str = "{provider}";
/// Stands for a source's own folder in `folder_stores` and `folder_args`.
pub const FOLDER_PLACEHOLDER: &str = "{folder}";

/// The static facts about one built-in agent kind.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentRecord {
    pub kind: AgentType,
    pub protocol: Protocol,
    /// The CLI's command name on PATH. The login and update hints run it.
    pub command: String,
    /// Where Codeg installs it from, in order of preference (§4).
    #[serde(default)]
    pub install: Vec<InstallRoute>,
    /// The oldest version Codeg launches; `None` when it takes any.
    #[serde(default)]
    pub floor_version: Option<String>,
    /// The version of the vendor's desktop app that `floor_version` comes with,
    /// for a CLI that is part of one: the number its user knows. The app
    /// updates itself.
    #[serde(default)]
    pub floor_app_version: Option<String>,
    /// The version Codeg is tested with and installs: the registry pin for
    /// ACP agents. `None` for an agent only the vendor installs.
    #[serde(default)]
    pub tested_version: Option<String>,
    /// The "update mine" hint: the command that updates the user's own copy.
    #[serde(default)]
    pub update_command: Option<String>,
    /// The variables that relocate the agent's directories: one list per
    /// root, in the order the agent reads them (`agent_root_slots` in
    /// `codeg_acp::acp::file_system_runtime`).
    #[serde(default)]
    pub home_vars: Vec<Vec<String>>,
    /// The folder the agent makes for its files inside the one its first home
    /// variable names (Gemini CLI's `.gemini`); left out where that is the one.
    #[serde(default)]
    pub folder_in_home: Option<String>,
    /// The variables that move one of the agent's stores without naming a
    /// root: its database (`CODEX_SQLITE_HOME`, `OPENCODE_DB`) or the root
    /// directory's own name (Qoder's `QODER_CONFIG_DIR_NAME`, the
    /// `dir_name_env` of `agent_root_slots`). Like `home_vars`, only the
    /// resolver sets them for a source with a folder of its own.
    #[serde(default)]
    pub store_vars: Vec<String>,
    /// The `store_vars` a folder of its own comes with, each with its value,
    /// where `{folder}` stands for that folder: for a store the agent keeps in
    /// one place for the whole computer, whatever its home variable says. In
    /// Kiro's database and in Antigravity's keyring entry is the sign-in, so
    /// without it a second login would take the place of the first. Claude
    /// Code reads a Console sign-in without a key, and a company's, from
    /// Anthropic's folder: an added login would run on the user's.
    #[serde(default)]
    pub folder_stores: BTreeMap<String, String>,
    /// How a login of this kind can be kept beside the one in the kind's own
    /// folder; empty for a kind that can't have two.
    pub account_modes: Vec<AccountMode>,
    /// The key of the kind's own vendor, where the CLI takes one from its
    /// environment beside its login. Left out where the key goes in the CLI's
    /// own configuration, and where a model provider's key does the same.
    #[serde(default)]
    pub own_key: Option<KeyForm>,
    /// The sign-in methods, preferred first (§8A).
    #[serde(default)]
    pub sign_in: Vec<SignInMethod>,
    /// The terminal sign-in, present exactly when `sign_in` has `terminal`.
    #[serde(default)]
    pub login: Option<LoginCommand>,
    /// Upper bounds: effective = static ∩ negotiated, never below what a session can negotiate.
    pub static_caps: SessionCapabilities,
    /// How long the agent waits for a call of one of codeg-mcp's tools, set up
    /// as Codeg sets it up; `None`: nobody knows.
    #[serde(default)]
    pub tool_call_limit: Option<ToolCallLimit>,
    /// In every mode it has a tool of its own to ask the user with, and Codeg
    /// shows what it asks. An agent that asks only while it plans (Codex) has
    /// none.
    #[serde(default)]
    pub own_question_tool: bool,
    /// The settings page's sections for this kind, in page order (§8.5).
    pub settings_sections: Vec<SettingsSection>,
    /// The row's place among the onboarding's featured agents (§8A).
    #[serde(default)]
    pub featured: Option<u8>,
    /// Quota error patterns (Pi, §5C): JavaScript sources mirrored from the
    /// tested pi-ai, matched case-insensitively.
    #[serde(default)]
    pub limit_patterns: Vec<LimitPattern>,
    /// The keys Codeg may pass as `-c` overrides (Codex, §16.3). A trailing
    /// `.*` takes any key under the prefix.
    #[serde(default)]
    pub config_override_keys: Vec<String>,
    /// The CLI's own `CLAUDE_CODE_ENTRYPOINT` values (Claude Code, §16.8).
    #[serde(default)]
    pub own_entrypoints: Option<OwnEntrypoints>,
    /// The agent's modes by how much each lets it do without asking, one pair
    /// `[mode, level]` each. A mode that isn't listed is one whose level nobody
    /// can tell (the named profiles of a Codex configuration); empty: the
    /// agent's modes aren't about that, or it never asks.
    #[serde(default)]
    pub permission_modes: Vec<(String, PermissionLevel)>,
    /// The option beside the modes that, once on, has the agent ask nothing,
    /// whatever mode it is in; at `auto` a model decides what it asks.
    #[serde(default)]
    pub full_access_option: Option<String>,
    /// Which entries of a shadow home are links to its base (Codex, §5A);
    /// `None` for a kind without shadow homes.
    #[serde(default)]
    pub shadow_layout: Option<ShadowLayout>,
    /// The files of an account's sign-in, at the top of its first home root
    /// (Codex `auth.json`, Claude `.credentials.json`): what deleting an
    /// account removes from a home Codeg made for it
    /// (`agents::shadow_home::remove_login`), and what signs an account out.
    /// Plain names only.
    #[serde(default)]
    pub login_files: Vec<String>,
    /// The files below that root where a kind Codeg can't sign out keeps its
    /// sign-in and the keys it was given, as paths with `/`: they go from a
    /// home Codeg made as `login_files` do. A kind that lists neither keeps
    /// them somewhere else, or nobody knows where.
    #[serde(default)]
    pub secret_files: Vec<String>,
    /// The files that hold nothing but a sign-in, by the same root: taking
    /// them away signs a kind out that has no command for it. Never one that
    /// can hold anything else the user wrote.
    #[serde(default)]
    pub sign_out_files: Vec<String>,
    /// A sign-in in a folder set up with another provider is what the agent
    /// then runs on (its launch asks for the login). Without it, one could be
    /// signed in to and the provider still be paid.
    #[serde(default)]
    pub login_beside_settings: bool,
    /// Its sessions are files Codeg can copy to another source's folder, where
    /// they go on whole (`codeg_acp::moves`).
    #[serde(default)]
    pub session_copy: bool,
    /// `limit_patterns`, compiled, in the same order.
    #[serde(skip)]
    limit_matchers: Vec<Regex>,
}

/// The longest one tool call may take.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCallLimit {
    /// In seconds, with the progress codeg-mcp reports while a call waits, for
    /// an agent whose clock that sets back.
    pub secs: u64,
    /// The first version it holds for; `None`: all Codeg runs.
    #[serde(default)]
    pub since: Option<String>,
}

/// How Codeg talks to the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    NativeClaude,
    NativeCodex,
    NativePi,
    NativeOpenCode,
    #[serde(rename = "native_zcode")]
    NativeZCode,
    Acp,
}

impl Protocol {
    pub fn is_native(self) -> bool {
        !matches!(self, Protocol::Acp)
    }
}

/// One way to install the agent (§4, §8.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InstallRoute {
    /// Codeg's managed copy from the vendor's release channel.
    ManagedDownload {
        source: String,
        integrity: Integrity,
        /// Where to download when `source` is unreachable.
        #[serde(default)]
        fallback: Option<String>,
        /// The fingerprint of the key that signs the release manifest.
        #[serde(default)]
        signing_key: Option<String>,
    },
    /// An npm package at `tested_version`.
    Npm {
        package: String,
        #[serde(default)]
        min_node: Option<String>,
        /// Only where the managed download has no build (Pi on musl).
        #[serde(default)]
        musl_only: bool,
    },
    /// Per-platform archives released under `source` (the registry lists the
    /// URLs).
    BinaryRelease { source: String },
    /// Only the vendor's own installer; Codeg links to its instructions.
    Vendor { url: String },
}

/// How much an agent does without asking, least first. What a mode is called
/// says little: what runs in it without a question decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionLevel {
    /// Asks before it changes a file or runs a command.
    Ask,
    /// Changes files; asks before it runs a command.
    Edits,
    /// Runs commands too, in a sandbox or judged by a reviewer.
    Auto,
    /// Asks nothing.
    Full,
}

/// How a managed download is verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Integrity {
    /// The version's manifest lists each build's sha256 (Claude).
    ManifestSha256,
    /// The channel entry carries the sha256 (Codex).
    ChannelSha256,
    /// A `SHA256SUMS` file beside the release assets (Pi).
    Sha256Sums,
}

/// A sign-in method: the `type` of the contract's
/// [`SignInInteraction`](codeg_protocol::agent::SignInInteraction), without
/// the per-request payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignInMethod {
    Browser,
    DeviceCode,
    PasteCode,
    Terminal,
}

/// The agent's own sign-in command, run in Codeg's terminal with the
/// instance's resolved executable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoginCommand {
    /// The arguments; `{provider}` stands for the chosen provider id.
    pub args: Vec<String>,
    /// Added for a remote client, which must not open a browser here.
    #[serde(default)]
    pub remote_args: Vec<String>,
    /// The arguments that sign out; none = the CLI has no such command Codeg
    /// runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logout_args: Vec<String>,
    /// All the arguments instead for a source with a folder of its own, where
    /// the command doesn't read the home variable; `{folder}` stands for that
    /// folder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folder_args: Vec<String>,
    /// It starts the whole agent, or its setup, where signing in is one of
    /// the things to do: that it ended well doesn't say somebody signed in.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub whole_app: bool,
    /// What the code it shows looks like, as a regular expression, for the
    /// sign-in page that asks for one. Without it no code is looked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_pattern: Option<String>,
}

/// The settings page's sections, declared in page order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingsSection {
    Sources,
    Defaults,
    Instructions,
    Mcp,
    Trust,
    Advanced,
}

/// One quota pattern (§5C): an error that matches is a usage limit, not a
/// transient failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitPattern {
    /// The JavaScript regex source, verbatim.
    pub pattern: String,
    pub kind: LimitKind,
    /// The limit covers only the requested model (`LimitScope::Model`).
    #[serde(default)]
    pub model_scoped: bool,
}

/// Claude Code's own entrypoint values: a user-set `CLAUDE_CODE_ENTRYPOINT`
/// is kept unless it is one of these.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnEntrypoints {
    /// The names in the CLI's bundle.
    pub names: Vec<String>,
    /// Prefixes that count as the CLI's own as well.
    pub prefixes: Vec<String>,
}

/// The entries of a shadow home that are links to the same entry of its base
/// (§5A, `agents::shadow_home`). Every entry not listed is private, unknown
/// ones included. Paths are relative to the home, `/`-separated; an entry
/// under a private directory (`.tmp/bundled-marketplaces`) is linked inside
/// that directory, which stays the shadow's own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowLayout {
    /// Directories linked to the base's (a junction on Windows).
    pub shared_dirs: Vec<String>,
    /// Files linked to the base's (a file symlink on Windows). A `*` in the
    /// last component matches any run of characters (`AGENTS*.md`).
    pub shared_files: Vec<String>,
    /// Shared directories that hold live locks: never replaced or moved,
    /// whatever is in the way. A shared file named `*.lock` is one too.
    #[serde(default)]
    pub lock_dirs: Vec<String>,
}

impl ShadowLayout {
    /// Whether the shared entry `entry` is a live lock.
    pub fn is_lock(&self, entry: &str) -> bool {
        entry.ends_with(".lock") || self.lock_dirs.iter().any(|dir| dir == entry)
    }
}

impl AgentRecord {
    /// The variable a separate-folder instance sets: the first one of the
    /// first root.
    pub fn instance_home_var(&self) -> Option<&str> {
        self.home_vars.first()?.first().map(String::as_str)
    }

    /// What the paths of `login_files`, `secret_files` and `sign_out_files`
    /// begin at, by the folder the agent keeps its files in (`home`): that
    /// one, but Gemini CLI's is one inside the folder its variable names.
    pub fn sign_in_root<'a>(&self, home: &'a Path) -> &'a Path {
        match &self.folder_in_home {
            Some(folder) if home.ends_with(folder) => home.parent().unwrap_or(home),
            _ => home,
        }
    }

    /// The sign-in methods to offer, preferred first. A remote client never
    /// gets `Browser`: it would open a browser on this computer (§8A).
    pub fn sign_in_methods(&self, remote: bool) -> Vec<SignInMethod> {
        self.sign_in
            .iter()
            .copied()
            .filter(|method| !(remote && *method == SignInMethod::Browser))
            .collect()
    }

    /// The terminal sign-in's arguments, after the executable; `None` when
    /// the kind has none. Without a `provider`, the provider argument is left
    /// out: whoever runs the command puts it at
    /// [`Self::login_provider_index`], as the agent doesn't ask for it.
    pub fn login_args(&self, provider: Option<&str>, remote: bool) -> Option<Vec<String>> {
        let login = self.login.as_ref()?;
        let extra = if remote {
            login.remote_args.as_slice()
        } else {
            &[]
        };
        let args = login
            .args
            .iter()
            .chain(extra)
            .filter_map(|arg| {
                if arg == PROVIDER_PLACEHOLDER {
                    provider.map(str::to_owned)
                } else {
                    Some(arg.clone())
                }
            })
            .collect();
        Some(args)
    }

    /// Where among [`Self::login_args`] the provider goes; `None` for a login
    /// that takes none.
    pub fn login_provider_index(&self) -> Option<usize> {
        let args = &self.login.as_ref()?.args;
        args.iter().position(|arg| arg == PROVIDER_PLACEHOLDER)
    }

    /// The terminal sign-in's arguments for a source whose own folder is
    /// `folder`, where they aren't [`Self::login_args`].
    pub fn folder_login_args(&self, folder: &str) -> Option<Vec<String>> {
        let args = &self.login.as_ref()?.folder_args;
        let named = |arg: &String| arg.replace(FOLDER_PLACEHOLDER, folder);
        (!args.is_empty()).then(|| args.iter().map(named).collect())
    }

    /// Whether `version` meets the floor; `None` when the kind has no floor
    /// or `version` doesn't parse.
    pub fn meets_floor(&self, version: &str) -> Option<bool> {
        let floor = Version::parse(self.floor_version.as_deref()?)?;
        Some(Version::parse(version)? >= floor)
    }

    /// The quota pattern an error message matches, if any. A model-scoped
    /// match wins over an account-wide one, being the narrower reading of the
    /// same error; otherwise the first match in file order.
    pub fn limit_pattern_for(&self, message: &str) -> Option<&LimitPattern> {
        let mut first = None;
        for (pattern, matcher) in self.limit_patterns.iter().zip(&self.limit_matchers) {
            if matcher.is_match(message) {
                if pattern.model_scoped {
                    return Some(pattern);
                }
                first = first.or(Some(pattern));
            }
        }
        first
    }

    /// Whether Codeg may pass `key` as a `-c` override. Codex exits on a key
    /// it doesn't know (§16.3).
    pub fn allows_config_override(&self, key: &str) -> bool {
        self.config_override_keys
            .iter()
            .any(|allowed| match allowed.strip_suffix(".*") {
                Some(prefix) => key
                    .strip_prefix(prefix)
                    .and_then(|rest| rest.strip_prefix('.'))
                    .is_some_and(|rest| !rest.is_empty()),
                None => key == allowed,
            })
    }

    /// How much `mode` lets the agent do without asking; `None`: nobody can
    /// tell.
    pub fn permission_level(&self, mode: &str) -> Option<PermissionLevel> {
        let listed = self.permission_modes.iter().find(|(id, _)| id == mode);
        listed.map(|(_, level)| *level)
    }

    /// The same of a session in `mode` with `options`, by their ids.
    pub fn level_in(
        &self,
        mode: Option<&str>,
        options: &BTreeMap<String, String>,
    ) -> Option<PermissionLevel> {
        let id = self.full_access_option.as_ref();
        let value = id.and_then(|id| options.get(id));
        let of_mode = mode.and_then(|mode| self.permission_level(mode));
        match value.map(String::as_str) {
            Some("on" | "true") => Some(PermissionLevel::Full),
            Some("auto") => of_mode.max(Some(PermissionLevel::Auto)),
            _ => of_mode,
        }
    }

    /// The mode that lets the agent do the most without asking, but no more
    /// than `level`, the first listed of equals; `None`: it has none.
    pub fn mode_within(&self, level: PermissionLevel) -> Option<&str> {
        let mut found: Option<&(String, PermissionLevel)> = None;
        for listed in self.permission_modes.iter().filter(|(_, is)| *is <= level) {
            if found.is_none_or(|(_, best)| listed.1 > *best) {
                found = Some(listed);
            }
        }
        found.map(|(mode, _)| mode.as_str())
    }

    /// Whether `value` is one of Claude Code's own entrypoints (§16.8).
    pub fn is_own_entrypoint(&self, value: &str) -> bool {
        self.own_entrypoints.as_ref().is_some_and(|own| {
            own.names.iter().any(|name| name == value)
                || own
                    .prefixes
                    .iter()
                    .any(|prefix| value.starts_with(prefix.as_str()))
        })
    }
}

/// Every built-in agent's record, in [`AgentType`] declaration order.
pub fn all() -> &'static [AgentRecord] {
    static RECORDS: OnceLock<Vec<AgentRecord>> = OnceLock::new();
    RECORDS.get_or_init(|| match load() {
        Ok(records) => records,
        Err(err) => panic!("the built-in agent catalog is invalid: {err}"),
    })
}

/// The record of `agent_type`; `None` for a kind without one (custom
/// agents).
pub fn record(agent_type: AgentType) -> Option<&'static AgentRecord> {
    all().iter().find(|record| record.kind == agent_type)
}

/// The variables `agent_type`'s own vendor's key goes in; `None` when it takes
/// none that way.
pub fn own_key(agent_type: AgentType) -> Option<&'static KeyForm> {
    record(agent_type)?.own_key.as_ref()
}

/// The static capabilities of `agent_type` (upper bounds; effective = static ∩
/// negotiated): its record's, or [`GENERIC_ACP_CAPS`] for a kind without a
/// record.
pub fn static_caps(agent_type: AgentType) -> SessionCapabilities {
    record(agent_type).map_or(GENERIC_ACP_CAPS, |record| record.static_caps)
}

/// The limit of an agent nobody knows the limit of: the shortest there is.
const UNKNOWN_CALL_LIMIT: Duration = Duration::from_secs(30);

/// What is left of a call's limit for its answer to arrive in.
const CALL_LIMIT_MARGIN: Duration = Duration::from_secs(5);

/// How long a tool of codeg-mcp may keep `agent_type` waiting: its limit, less
/// the time the answer takes. `version`: what the running agent says it is, if
/// it does.
pub fn tool_call_wait(agent_type: AgentType, version: Option<&str>) -> Duration {
    let limit = record(agent_type).and_then(|record| record.tool_call_limit.as_ref());
    let limit = limit.filter(|limit| match &limit.since {
        None => true,
        Some(since) => {
            let version = version.and_then(Version::parse);
            version.is_some_and(|version| Some(version) >= Version::parse(since))
        }
    });
    let limit = limit.map_or(UNKNOWN_CALL_LIMIT, |limit| Duration::from_secs(limit.secs));
    limit.saturating_sub(CALL_LIMIT_MARGIN)
}

/// Whether `agent_type` asks the user with a tool of its own
/// ([`AgentRecord::own_question_tool`]).
pub fn asks_by_itself(agent_type: AgentType) -> bool {
    record(agent_type).is_some_and(|record| record.own_question_tool)
}

/// The onboarding's featured agents, in their fixed order (§8A).
pub fn featured() -> Vec<&'static AgentRecord> {
    let mut rows: Vec<&'static AgentRecord> = all()
        .iter()
        .filter(|record| record.featured.is_some())
        .collect();
    rows.sort_by_key(|record| record.featured);
    rows
}

#[derive(Debug, thiserror::Error)]
enum CatalogError {
    #[error("data/{file}.json: {source}")]
    Parse {
        file: &'static str,
        source: serde_json::Error,
    },
    #[error("data/{file}.json holds the record of `{kind}`")]
    WrongKind { file: &'static str, kind: String },
    #[error("data/{file}.json: quota pattern {pattern:?}: {source}")]
    Pattern {
        file: &'static str,
        pattern: String,
        source: regex::Error,
    },
}

fn load() -> Result<Vec<AgentRecord>, CatalogError> {
    DATA.iter()
        .map(|&(file, json)| {
            let mut record: AgentRecord = serde_json::from_str(json)
                .map_err(|source| CatalogError::Parse { file, source })?;
            if record.kind.as_wire() != file {
                return Err(CatalogError::WrongKind {
                    file,
                    kind: record.kind.as_wire().into_owned(),
                });
            }
            record.limit_matchers = record
                .limit_patterns
                .iter()
                .map(|limit| {
                    compile_limit_pattern(&limit.pattern).map_err(|source| {
                        CatalogError::Pattern {
                            file,
                            pattern: limit.pattern.clone(),
                            source,
                        }
                    })
                })
                .collect::<Result<_, _>>()?;
            Ok(record)
        })
        .collect()
}

/// Compiles a JavaScript pattern from pi-ai. Rust's `regex` has no
/// look-around; the only one pi-ai uses is "not followed by a digit", which
/// is the same test as "followed by a non-digit or the end".
fn compile_limit_pattern(pattern: &str) -> Result<Regex, regex::Error> {
    RegexBuilder::new(&pattern.replace("(?![0-9])", "(?:[^0-9]|$)"))
        .case_insensitive(true)
        .build()
}
