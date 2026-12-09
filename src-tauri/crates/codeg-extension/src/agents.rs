//! Agents contributed by extensions (plan §3.3, §11.4.1 "ACP 相关").
//!
//! An extension declares agents under `contributes.agents` in the ACP
//! Registry's distribution format (`npx`, `uvx`, `binary`, `bundled`; the
//! declaration types are in [`crate::manifest`]). Such an agent reuses
//! `AgentType::Custom` with the id `ext~<ext_id>~<agent_id>` (wire form
//! `custom:ext~<ext_id>~<agent_id>`): `~` is outside what a user's custom
//! agent id may contain, so the two families never collide and nothing needs
//! migrating. A development link's agents use the same id as the installed
//! copy's (the installed copy is paused while the link runs), so preferences
//! and history stay attached to one id.
//!
//! - [`ExtensionAgentCatalog`]: the agents of the extensions active right
//!   now, listed and looked up from one consistent snapshot (implemented in
//!   the root crate over I0's records; the agent list and the launch path in
//!   `codeg-acp` read it). Extension agents are never written into the
//!   custom agent registry, which is replaced wholesale from the database.
//! - [`PreparedAgentLaunch`]: turns one declaration into the exact command to
//!   spawn, without the fallbacks the user's custom agents get (P3
//!   implements). The spawn itself happens in `agent_process.rs`, inside a
//!   [`crate::gate::RevocationGate::commit`] against the entry's activation.
//!
//! The prefix, separator, length limit and agent-part rule are
//! `codeg_protocol::models::agent`'s own, re-exported here; the extension id
//! part is the stricter [`ExtensionId`] (the protocol crate checks only its
//! shape). So every [`ExtensionAgentId`] is an id `AgentType` accepts, and
//! the two agree on any id whose extension part is a valid [`ExtensionId`]
//! (tested below).

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

use async_trait::async_trait;
use codeg_protocol::models::agent::CUSTOM_AGENT_WIRE_PREFIX;
pub use codeg_protocol::models::agent::{
    is_valid_extension_agent_local_id, EXTENSION_AGENT_ID_PREFIX, EXTENSION_AGENT_ID_SEPARATOR,
    MAX_CUSTOM_AGENT_ID_LEN as MAX_EXTENSION_AGENT_ID_LEN,
};
use schemars::{json_schema, JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio_util::sync::CancellationToken;

use crate::error::ExtError;
use crate::ids::{ActivationRef, ExtensionId, IdError};
use crate::manifest::Manifest;

/// JSON Schema `pattern` of an [`ExtensionAgentId`] (the length limit is
/// checked on top of it).
pub const EXTENSION_AGENT_ID_PATTERN: &str = r"^ext~[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?~[A-Za-z0-9_-][A-Za-z0-9._-]*$";

fn agent_id_error(value: &str, reason: &'static str) -> IdError {
    IdError {
        what: "extension agent id",
        value: value.chars().take(128).collect(),
        reason,
    }
}

/// The id of an agent an extension contributes: `ext~<ext_id>~<agent_id>`,
/// at most [`MAX_EXTENSION_AGENT_ID_LEN`] bytes. A JSON string.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ExtensionAgentId {
    extension: ExtensionId,
    agent: String,
}

impl ExtensionAgentId {
    /// The id of `agent` in `extension`'s `contributes.agents`. Fails when
    /// `agent` is not a valid local id or the whole id is too long (the check
    /// a manifest's agent declarations must pass).
    pub fn new(extension: ExtensionId, agent: impl Into<String>) -> Result<Self, IdError> {
        let agent: String = agent.into();
        let whole =
            format!("{EXTENSION_AGENT_ID_PREFIX}{extension}{EXTENSION_AGENT_ID_SEPARATOR}{agent}");
        if !is_valid_extension_agent_local_id(&agent) {
            return Err(agent_id_error(
                &whole,
                "the agent id must be letters, digits, `-`, `_` or `.`, not starting with `.`",
            ));
        }
        if whole.len() > MAX_EXTENSION_AGENT_ID_LEN {
            return Err(agent_id_error(&whole, "must be at most 64 characters"));
        }
        Ok(Self { extension, agent })
    }

    /// The contributing extension.
    pub fn extension(&self) -> &ExtensionId {
        &self.extension
    }

    /// The agent's id inside the extension.
    pub fn agent(&self) -> &str {
        &self.agent
    }

    /// The `AgentType` wire form: `custom:ext~<ext_id>~<agent_id>`.
    pub fn wire(&self) -> String {
        format!("{CUSTOM_AGENT_WIRE_PREFIX}{self}")
    }

    /// The id inside an `AgentType` wire form; `None` for anything that is not
    /// a well-formed extension agent's wire form.
    pub fn from_wire(wire: &str) -> Option<Self> {
        wire.strip_prefix(CUSTOM_AGENT_WIRE_PREFIX)?.parse().ok()
    }
}

impl fmt::Display for ExtensionAgentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{EXTENSION_AGENT_ID_PREFIX}{}{EXTENSION_AGENT_ID_SEPARATOR}{}",
            self.extension, self.agent
        )
    }
}

impl FromStr for ExtensionAgentId {
    type Err = IdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() > MAX_EXTENSION_AGENT_ID_LEN {
            return Err(agent_id_error(s, "must be at most 64 characters"));
        }
        let Some(rest) = s.strip_prefix(EXTENSION_AGENT_ID_PREFIX) else {
            return Err(agent_id_error(s, "must start with `ext~`"));
        };
        let Some((extension, agent)) = rest.split_once(EXTENSION_AGENT_ID_SEPARATOR) else {
            return Err(agent_id_error(s, "must be `ext~<extension id>~<agent id>`"));
        };
        let extension: ExtensionId = extension
            .parse()
            .map_err(|_| agent_id_error(s, "the extension id part is not a valid extension id"))?;
        ExtensionAgentId::new(extension, agent)
    }
}

impl Serialize for ExtensionAgentId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ExtensionAgentId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for ExtensionAgentId {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("ExtensionAgentId")
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed(concat!(module_path!(), "::ExtensionAgentId"))
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "maxLength": MAX_EXTENSION_AGENT_ID_LEN,
            "pattern": EXTENSION_AGENT_ID_PATTERN,
            "description": "Id of an agent an extension contributes: `ext~<extension id>~<agent id>`, at most 64 characters."
        })
    }
}

// ---------------------------------------------------------------------------
// Catalog
// ---------------------------------------------------------------------------

/// One agent of an active extension.
#[derive(Debug, Clone)]
pub struct ExtensionAgentEntry {
    /// The agent's id.
    pub id: ExtensionAgentId,
    /// The activation that contributes it (its instance is `dev:` prefixed
    /// while a development link runs).
    pub activation: ActivationRef,
    /// The root of the revision the activation runs (`installs/<ext_id>/<contentSha256>/`,
    /// or the linked folder): `bundled` paths resolve against it.
    pub package_dir: PathBuf,
    /// The revision's manifest. The declaration is
    /// `manifest.agent(id.agent())`: the `contributes.agents` entry whose id
    /// is [`ExtensionAgentId::agent`].
    pub manifest: Arc<Manifest>,
    /// The agent's display name, from the declaration.
    pub name: String,
}

/// The agents of the extensions active at one moment, sorted by id. Cheap to
/// clone.
#[derive(Debug, Clone, Default)]
pub struct AgentCatalogSnapshot {
    entries: Arc<Vec<ExtensionAgentEntry>>,
}

impl AgentCatalogSnapshot {
    /// A snapshot of `entries`. Sorted by id; of entries with the same id
    /// only the first is kept.
    pub fn new(mut entries: Vec<ExtensionAgentEntry>) -> Self {
        entries.sort_by(|a, b| a.id.cmp(&b.id));
        entries.dedup_by(|later, earlier| later.id == earlier.id);
        Self {
            entries: Arc::new(entries),
        }
    }

    /// The entry with `id`.
    pub fn get(&self, id: &ExtensionAgentId) -> Option<&ExtensionAgentEntry> {
        self.entries
            .binary_search_by(|entry| entry.id.cmp(id))
            .ok()
            .and_then(|at| self.entries.get(at))
    }

    /// The entries, sorted by id.
    pub fn iter(&self) -> std::slice::Iter<'_, ExtensionAgentEntry> {
        self.entries.iter()
    }

    /// How many agents.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// The agents of the extensions active right now (plan §11.4.1). "List all"
/// and "look up by id" read the same current catalog; to get both answers
/// from one moment, take a [`ExtensionAgentCatalog::snapshot`].
///
/// All methods are synchronous and cheap (the implementation keeps the
/// catalog in memory and rebuilds it on activation changes); they are safe
/// to call while building the agent list or right before a spawn.
pub trait ExtensionAgentCatalog: Send + Sync {
    /// The current catalog.
    fn snapshot(&self) -> AgentCatalogSnapshot;

    /// All agents, sorted by id.
    fn list(&self) -> Vec<ExtensionAgentEntry> {
        self.snapshot().iter().cloned().collect()
    }

    /// The agent with `id`, if an active extension contributes it.
    fn get(&self, id: &ExtensionAgentId) -> Option<ExtensionAgentEntry> {
        self.snapshot().get(id).cloned()
    }
}

/// The catalog when extensions are not there: empty.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoopAgentCatalog;

impl ExtensionAgentCatalog for NoopAgentCatalog {
    fn snapshot(&self) -> AgentCatalogSnapshot {
        AgentCatalogSnapshot::default()
    }
}

// ---------------------------------------------------------------------------
// Launch preparation
// ---------------------------------------------------------------------------

/// The exact command that runs an extension agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentLaunchCommand {
    /// The agent.
    pub agent: ExtensionAgentId,
    /// The activation the spawn must be committed against.
    pub activation: ActivationRef,
    /// The program, as an absolute path: the prepared entry point, never a
    /// command looked up on `PATH`. A JavaScript entry is run by the absolute
    /// path of the node Codeg found, with the script as an argument.
    pub program: PathBuf,
    /// The arguments.
    pub args: Vec<String>,
    /// Environment variables to set (e.g. from an `env -S` shebang).
    pub env: BTreeMap<String, String>,
}

/// Why an extension agent could not be prepared.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum AgentLaunchError {
    /// The contributing activation is no longer current.
    #[error(
        "extension agent {agent} is no longer available: its extension was disabled or updated"
    )]
    Revoked {
        /// The agent.
        agent: ExtensionAgentId,
    },
    /// The declaration has nothing for this platform.
    #[error("extension agent {agent} has no distribution for {platform}")]
    UnsupportedPlatform {
        /// The agent.
        agent: ExtensionAgentId,
        /// The platform key, e.g. `darwin-aarch64`.
        platform: String,
    },
    /// The package's entry point cannot be run as declared (e.g. a shebang
    /// with quotes, `$` or `#`, or a non-node interpreter).
    #[error("extension agent {agent} has an entry point Codeg cannot run: {message}")]
    UnsupportedEntry {
        /// The agent.
        agent: ExtensionAgentId,
        /// What is wrong.
        message: String,
    },
    /// Downloading failed.
    #[error("downloading extension agent {agent} failed: {message}")]
    Download {
        /// The agent.
        agent: ExtensionAgentId,
        /// What went wrong.
        message: String,
    },
    /// The downloaded artifact does not have the declared sha256.
    #[error("extension agent {agent} failed its integrity check: expected sha256 {expected}, got {actual}")]
    Integrity {
        /// The agent.
        agent: ExtensionAgentId,
        /// The declared digest.
        expected: String,
        /// The digest of what was downloaded.
        actual: String,
    },
    /// Installing (npm or uv into the agent's own prefix) failed.
    #[error("installing extension agent {agent} failed: {message}")]
    Install {
        /// The agent.
        agent: ExtensionAgentId,
        /// What went wrong.
        message: String,
    },
    /// The preparation was cancelled.
    #[error("preparing the extension agent was cancelled")]
    Cancelled,
    /// Anything else.
    #[error(transparent)]
    Ext(#[from] ExtError),
}

impl From<AgentLaunchError> for ExtError {
    fn from(error: AgentLaunchError) -> Self {
        let message = error.to_string();
        match error {
            AgentLaunchError::Ext(error) => error,
            AgentLaunchError::Revoked { .. } | AgentLaunchError::Cancelled => {
                ExtError::unavailable(message)
            }
            AgentLaunchError::UnsupportedPlatform { .. }
            | AgentLaunchError::UnsupportedEntry { .. } => ExtError::invalid_state(message),
            AgentLaunchError::Download { .. }
            | AgentLaunchError::Integrity { .. }
            | AgentLaunchError::Install { .. } => ExtError::internal(message),
        }
    }
}

/// Prepares extension agents for launch (P3 implements; the agent launch
/// seam in `codeg-acp` calls it through `ext_bridge`).
#[async_trait]
pub trait PreparedAgentLaunch: Send + Sync {
    /// Prepares `entry`'s declared distribution and returns the command to
    /// spawn (plan §3.3):
    ///
    /// - `npx`: installs the exact version into
    ///   `agents/<ext_id>/<agent_id>/<key>/` (key: sha256 of the canonical
    ///   `{"package","version","cmd"}`), verifies `package.json`'s name and
    ///   version on reuse, runs the package's `bin` entry;
    /// - `uvx`: the exact version in its own directory, never the system CLI,
    ///   without a warm-up run;
    /// - `binary`: downloads, checks the declared sha256 (also on cache hit),
    ///   unpacks; the cache is keyed by that sha256;
    /// - `bundled`: the artifact inside `entry.package_dir`.
    ///
    /// Processes started while preparing (npm, uv) are committed through the
    /// gate against `entry.activation`. A revocation, or `cancel`, ends the
    /// preparation: [`AgentLaunchError::Revoked`] or
    /// [`AgentLaunchError::Cancelled`]. Does not spawn the agent.
    async fn prepare(
        &self,
        entry: &ExtensionAgentEntry,
        cancel: CancellationToken,
    ) -> Result<AgentLaunchCommand, AgentLaunchError>;
}

/// The launcher when extensions are not there: every agent is unavailable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoopAgentLaunch;

#[async_trait]
impl PreparedAgentLaunch for NoopAgentLaunch {
    async fn prepare(
        &self,
        entry: &ExtensionAgentEntry,
        _cancel: CancellationToken,
    ) -> Result<AgentLaunchCommand, AgentLaunchError> {
        Err(AgentLaunchError::Revoked {
            agent: entry.id.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ext(id: &str) -> ExtensionId {
        id.parse().expect("valid extension id")
    }

    #[test]
    fn agents_id_formats_and_parses() {
        let id = ExtensionAgentId::new(ext("acme.board"), "helper").expect("valid");
        assert_eq!(id.to_string(), "ext~acme.board~helper");
        assert_eq!(id.wire(), "custom:ext~acme.board~helper");
        assert_eq!(id.extension(), &ext("acme.board"));
        assert_eq!(id.agent(), "helper");
        assert_eq!(
            "ext~acme.board~helper"
                .parse::<ExtensionAgentId>()
                .expect("parse"),
            id
        );
        assert_eq!(
            ExtensionAgentId::from_wire("custom:ext~acme.board~helper"),
            Some(id.clone())
        );
        assert_eq!(ExtensionAgentId::from_wire("custom:goose"), None);
        assert_eq!(ExtensionAgentId::from_wire("claude_code"), None);
        assert_eq!(
            serde_json::to_value(&id).expect("serialize"),
            json!("ext~acme.board~helper")
        );
        let back: ExtensionAgentId =
            serde_json::from_value(json!("ext~acme.board~helper")).expect("deserialize");
        assert_eq!(back, id);
    }

    #[test]
    fn agents_id_rejects_malformed_values() {
        for bad in [
            "",
            "acme.board~helper",
            "ext~acme.board",
            "ext~acme~helper",
            "ext~Acme.board~helper",
            "ext~acme.board~",
            "ext~acme.board~.hidden",
            "ext~acme.board~a~b",
            "ext~acme.board~a b",
            "ext~dev:acme.board~helper",
        ] {
            let error = bad.parse::<ExtensionAgentId>().expect_err(bad);
            assert_eq!(error.what, "extension agent id");
        }
    }

    #[test]
    fn agents_id_enforces_the_total_length() {
        // "ext~" + "a.b" + "~" = 8 bytes; 56 more reach the limit.
        let at_limit = "x".repeat(MAX_EXTENSION_AGENT_ID_LEN - 8);
        let id = ExtensionAgentId::new(ext("a.b"), at_limit.clone()).expect("at the limit");
        assert_eq!(id.to_string().len(), MAX_EXTENSION_AGENT_ID_LEN);
        assert!(ExtensionAgentId::new(ext("a.b"), format!("{at_limit}x")).is_err());
        assert!(format!("ext~a.b~{at_limit}x")
            .parse::<ExtensionAgentId>()
            .is_err());
    }

    #[test]
    fn agents_local_id_rule() {
        assert!(is_valid_extension_agent_local_id("helper-2_x.y"));
        assert!(!is_valid_extension_agent_local_id(""));
        assert!(!is_valid_extension_agent_local_id(".x"));
        assert!(!is_valid_extension_agent_local_id("a~b"));
        assert!(!is_valid_extension_agent_local_id("a/b"));
    }

    #[test]
    fn agents_id_agrees_with_the_protocol_rule() {
        use codeg_protocol::models::agent::{
            format_extension_agent_id, is_valid_extension_agent_id, parse_extension_agent_id,
        };
        let at_limit = format!("ext~a.b~{}", "x".repeat(MAX_EXTENSION_AGENT_ID_LEN - 8));
        let too_long = format!("{at_limit}x");
        let cases = [
            "ext~acme.board~helper",
            "ext~a1.b-2~My_Agent.v2",
            at_limit.as_str(),
            too_long.as_str(),
            "",
            "ext~",
            "ext~~",
            "ext~acme.board",
            "ext~acme.board~",
            "ext~~agent",
            "ext~acme~agent",
            "ext~acme.board.extra~agent",
            "ext~Acme.board~agent",
            "ext~acme.bo_ard~agent",
            "ext~acme.board~agent~more",
            "ext~acme.board~.hidden",
            "ext~acme.board~a b",
            "ext~dev:acme.board~helper",
            "acme.board~helper",
            // Shapes the protocol accepts and `ExtensionId` refuses.
            "ext~-acme.board~helper",
            "ext~acme.board-~helper",
            "ext~con.board~helper",
        ];
        for id in cases {
            let ours = id.parse::<ExtensionAgentId>().ok();
            let protocol = parse_extension_agent_id(id);
            match (&ours, protocol) {
                (Some(ours), Some(parts)) => {
                    assert_eq!(ours.extension().as_str(), parts.extension_id, "{id}");
                    assert_eq!(ours.agent(), parts.agent_id, "{id}");
                    assert_eq!(
                        format_extension_agent_id(parts.extension_id, parts.agent_id),
                        Some(ours.to_string()),
                        "{id}"
                    );
                }
                // Stricter only in the extension id part.
                (None, Some(parts)) => {
                    assert!(parts.extension_id.parse::<ExtensionId>().is_err(), "{id}");
                }
                (Some(_), None) => panic!("{id}: the protocol refuses an id we accept"),
                (None, None) => {}
            }
            assert_eq!(
                ours.is_some() && is_valid_extension_agent_id(id),
                ours.is_some()
            );
        }
    }

    #[test]
    fn agents_noop_catalog_is_empty() {
        let catalog = NoopAgentCatalog;
        assert!(catalog.snapshot().is_empty());
        assert!(catalog.list().is_empty());
        let id = ExtensionAgentId::new(ext("acme.board"), "helper").expect("valid");
        assert!(catalog.get(&id).is_none());
    }

    #[test]
    fn agents_launch_errors_map_to_ext_codes() {
        use crate::error::ExtErrorCode;
        let agent = ExtensionAgentId::new(ext("acme.board"), "helper").expect("valid");
        let cases = [
            (
                AgentLaunchError::Revoked {
                    agent: agent.clone(),
                },
                ExtErrorCode::Unavailable,
            ),
            (
                AgentLaunchError::UnsupportedPlatform {
                    agent: agent.clone(),
                    platform: "linux-aarch64".to_owned(),
                },
                ExtErrorCode::InvalidState,
            ),
            (
                AgentLaunchError::Integrity {
                    agent,
                    expected: "a".repeat(64),
                    actual: "b".repeat(64),
                },
                ExtErrorCode::InternalError,
            ),
        ];
        for (error, code) in cases {
            let ext: ExtError = error.into();
            assert!(ext.is(code), "{ext}");
        }
    }
}
