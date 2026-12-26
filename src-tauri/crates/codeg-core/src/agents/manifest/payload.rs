//! The payload: one rule per agent kind, and the verdicts read from it.

use std::collections::HashMap;
use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use codeg_protocol::models::agent::BUILTIN_AGENT_TYPES;
use codeg_protocol::models::AgentType;
use semver::{Version, VersionReq};
use serde::Deserialize;
use serde_json::Value;

use super::{RejectReason, MAX_PAYLOAD_BYTES, SCHEMA_VERSION};
use crate::agents::catalog;

/// The bundled payload; the publish workflow signs this same file.
pub(super) const BUNDLED: &str = include_str!("bundled.json");

/// The running Codeg's version, which picks each kind's rule.
pub(crate) fn codeg_version() -> &'static Version {
    static VERSION: OnceLock<Version> = OnceLock::new();
    VERSION.get_or_init(|| {
        Version::parse(env!("CARGO_PKG_VERSION")).expect("the workspace version is semver")
    })
}

/// What the manifest says about one version of an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Compat {
    /// Marked broken: not launched, installed or upgraded to.
    Broken,
    /// Inside the rule's `supported` range.
    Supported,
    /// Outside the rule's `supported` range.
    Unsupported,
    /// No verdict: no rule for the kind, no `supported` range, a pre-release
    /// that isn't listed exactly in `broken`, or a version that isn't
    /// strictly `X.Y.Z[-pre]`.
    Unknown,
}

/// The rule that applies to this Codeg for one agent kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRule {
    tested: Option<String>,
    supported: Option<VersionReq>,
    broken: Vec<Broken>,
}

/// One `broken` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Broken {
    Exact(Version),
    Range(VersionReq),
}

impl Broken {
    /// An exact version first; only text that isn't one is read as a range,
    /// so `"2.1.300"` doesn't become `^2.1.300`.
    fn parse(text: &str) -> Result<Self, RuleError> {
        match Version::parse(text) {
            Ok(version) => Ok(Broken::Exact(version)),
            Err(_) => parse_req("broken", text).map(Broken::Range),
        }
    }

    /// A pre-release matches only an exact entry: a range never marks one,
    /// even a range that names a pre-release and so admits it.
    fn matches(&self, version: &Version) -> bool {
        match self {
            Broken::Exact(broken) => broken == version,
            Broken::Range(range) => version.pre.is_empty() && range.matches(version),
        }
    }
}

impl AgentRule {
    /// The version the managed copy installs.
    pub fn tested(&self) -> Option<&str> {
        self.tested.as_deref()
    }

    /// The versions Codex may auto-upgrade to.
    pub fn supported(&self) -> Option<&VersionReq> {
        self.supported.as_ref()
    }

    /// The verdict for `version`: `Broken` wins (for a pre-release, only an
    /// exact `broken` entry); then a pre-release is `Unknown`; then the
    /// `supported` range decides, if the rule has one.
    pub fn compat(&self, version: &str) -> Compat {
        let Some(version) = parse_agent_version(version) else {
            return Compat::Unknown;
        };
        if self.broken.iter().any(|broken| broken.matches(&version)) {
            return Compat::Broken;
        }
        if !version.pre.is_empty() {
            return Compat::Unknown;
        }
        match &self.supported {
            Some(range) if range.matches(&version) => Compat::Supported,
            Some(_) => Compat::Unsupported,
            None => Compat::Unknown,
        }
    }
}

/// A verified manifest, reduced to the rules for the running Codeg.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompatManifest {
    /// Higher wins; the manifest in force never goes back to a lower one.
    pub sequence: u64,
    /// When the publisher wrote it, if it says (and the text is RFC 3339).
    pub updated_at: Option<DateTime<Utc>>,
    rules: HashMap<AgentType, AgentRule>,
}

impl CompatManifest {
    /// The manifest compiled into this build. A test keeps it valid; should
    /// it ever not parse, this is an empty manifest at sequence 0, so any
    /// valid cache or fetch replaces it.
    pub fn bundled() -> Self {
        match Self::from_payload(BUNDLED.as_bytes(), codeg_version()) {
            Ok(manifest) => manifest,
            Err(reason) => {
                tracing::error!(target: "codeg_lib::agents::manifest", %reason, "the bundled compatibility manifest is invalid");
                Self {
                    sequence: 0,
                    updated_at: None,
                    rules: HashMap::new(),
                }
            }
        }
    }

    /// Parses a payload, keeping for each kind the first rule whose `codeg`
    /// range contains `codeg`.
    pub(crate) fn from_payload(payload: &[u8], codeg: &Version) -> Result<Self, RejectReason> {
        if payload.len() > MAX_PAYLOAD_BYTES {
            return Err(RejectReason::TooLarge);
        }
        let value: Value = serde_json::from_slice(payload)
            .map_err(|error| RejectReason::InvalidPayload(error.to_string()))?;
        // The version is read on its own first: a newer layout is "too new",
        // whatever else changed in it.
        let schema_version = value
            .get("schema_version")
            .and_then(Value::as_u64)
            .ok_or_else(|| invalid("`schema_version` is missing"))?;
        if schema_version > SCHEMA_VERSION {
            return Err(RejectReason::UnsupportedSchema(schema_version));
        }
        if schema_version == 0 {
            return Err(invalid("`schema_version` is 0"));
        }
        let raw: RawPayload = serde_json::from_value(value)
            .map_err(|error| RejectReason::InvalidPayload(error.to_string()))?;
        let sequence = raw
            .sequence
            .filter(|&sequence| sequence >= 1)
            .ok_or_else(|| invalid("`sequence` must be at least 1"))?;
        let updated_at = raw
            .updated_at
            .as_deref()
            .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
            .map(|time| time.with_timezone(&Utc));
        let mut rules = HashMap::new();
        for (name, list) in raw.agents {
            let Some(kind) = builtin_kind(&name) else {
                tracing::debug!(target: "codeg_lib::agents::manifest", agent = %name, "skipping the rules of an agent kind this Codeg doesn't know");
                continue;
            };
            match select_rule(list, codeg) {
                Ok(Some(rule)) => {
                    rules.insert(kind, rule);
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(target: "codeg_lib::agents::manifest", agent = %name, %error, "dropping an agent's compatibility rules that don't parse");
                }
            }
        }
        Ok(Self {
            sequence,
            updated_at,
            rules,
        })
    }

    /// The rule for `kind`, if the manifest has one for this Codeg.
    pub fn rule_for(&self, kind: AgentType) -> Option<&AgentRule> {
        self.rules.get(&kind)
    }

    /// The verdict for `version` of `kind`; `Unknown` without a rule.
    pub fn compat(&self, kind: AgentType, version: &str) -> Compat {
        self.rule_for(kind)
            .map_or(Compat::Unknown, |rule| rule.compat(version))
    }

    /// Whether `version` of `kind` is marked broken.
    pub fn is_broken(&self, kind: AgentType, version: &str) -> bool {
        self.compat(kind, version) == Compat::Broken
    }

    /// The version the managed copy installs: the rule's `tested`, else the
    /// catalog record's.
    pub fn tested_version(&self, kind: AgentType) -> Option<String> {
        self.rule_for(kind)
            .and_then(|rule| rule.tested.clone())
            .or_else(|| catalog::record(kind).and_then(|record| record.tested_version.clone()))
    }
}

/// Unknown fields are ignored.
#[derive(Deserialize)]
struct RawPayload {
    #[serde(default)]
    sequence: Option<u64>,
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    agents: serde_json::Map<String, Value>,
}

/// Unknown fields are ignored.
#[derive(Deserialize)]
struct RawRule {
    #[serde(default)]
    codeg: Option<String>,
    #[serde(default)]
    tested: Option<String>,
    #[serde(default)]
    supported: Option<String>,
    #[serde(default)]
    broken: Vec<String>,
}

impl RawRule {
    /// The rule and the Codeg range it is for.
    fn parse(self) -> Result<(Option<VersionReq>, AgentRule), RuleError> {
        let codeg = self
            .codeg
            .as_deref()
            .map(|text| parse_req("codeg", text))
            .transpose()?;
        if let Some(tested) = &self.tested {
            Version::parse(tested).map_err(|source| RuleError::Version {
                field: "tested",
                value: tested.clone(),
                source,
            })?;
        }
        let supported = self
            .supported
            .as_deref()
            .map(|text| parse_req("supported", text))
            .transpose()?;
        let broken = self
            .broken
            .iter()
            .map(|text| Broken::parse(text))
            .collect::<Result<_, _>>()?;
        Ok((
            codeg,
            AgentRule {
                tested: self.tested,
                supported,
                broken,
            },
        ))
    }
}

#[derive(Debug, thiserror::Error)]
enum RuleError {
    #[error("{0}")]
    Shape(#[from] serde_json::Error),
    #[error("`{field}` {value:?}: {source}")]
    Version {
        field: &'static str,
        value: String,
        source: semver::Error,
    },
}

/// The first rule of `list` for `codeg`. Every rule must parse: one that
/// doesn't fails the whole list.
fn select_rule(list: Value, codeg: &Version) -> Result<Option<AgentRule>, RuleError> {
    let rules: Vec<RawRule> = serde_json::from_value(list)?;
    let mut chosen = None;
    for raw in rules {
        let (range, rule) = raw.parse()?;
        if chosen.is_none() && range.as_ref().is_none_or(|range| range.matches(codeg)) {
            chosen = Some(rule);
        }
    }
    Ok(chosen)
}

/// The built-in kind with this wire name. Custom kinds (`custom:…`) aren't
/// built in and get no rules.
fn builtin_kind(name: &str) -> Option<AgentType> {
    BUILTIN_AGENT_TYPES
        .iter()
        .copied()
        .find(|kind| kind.as_wire() == name)
}

fn parse_req(field: &'static str, text: &str) -> Result<VersionReq, RuleError> {
    VersionReq::parse(text).map_err(|source| RuleError::Version {
        field,
        value: text.to_owned(),
        source,
    })
}

/// A version an agent reports, if it is strictly `X.Y.Z[-pre]` (no build
/// metadata, nothing around it).
fn parse_agent_version(text: &str) -> Option<Version> {
    Version::parse(text)
        .ok()
        .filter(|version| version.build.is_empty())
}

fn invalid(message: &str) -> RejectReason {
    RejectReason::InvalidPayload(message.to_owned())
}
