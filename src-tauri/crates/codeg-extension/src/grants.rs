//! The grant set and the consent fingerprint (plan §3.3, §10.4).
//!
//! The grant set is what an extension may do that the user is asked to agree
//! to: its capabilities, hooks and events, its execution surfaces, and the
//! declarations of its MCP servers, agents and model tools. The consent
//! fingerprint (`consentSha256`) covers the grant set and, for a code
//! extension, the package's tree hash: when it changes on update, the user is
//! asked again, with [`diff_grants`] showing what changed.
//!
//! SRN and the SDK compute the same values, so the derivation and the byte
//! encoding are written below as a specification.
//! `schema/grants-vectors.json` holds test vectors computed by the
//! independent reference implementation `schema/tools/grants.py`; this
//! module's tests check every vector.
//!
//! # Specification: grant set, format 1
//!
//! From a valid manifest, the grant set is a JSON object with these members,
//! **each left out when it is empty**:
//!
//! - `format`: `1` (always present);
//! - `capabilities`: the manifest's capabilities, without repeats, sorted;
//! - `hooks`: the `event` of each `contributes.hooks` entry, without repeats,
//!   sorted;
//! - `events`: `contributes.events`, without repeats, sorted;
//! - `execution`: the execution surfaces, sorted: `runtime` if the manifest
//!   has `runtime`; `frameUi` if a panel has `"ui": "frame"`; `mcp`, `agents`,
//!   `tools` if that contribution list is not empty;
//! - `mcp`: per `contributes.mcp` entry, `{id, command, args, envKeys,
//!   agents}`: `command` and `args` as written (`args` left out when empty),
//!   `envKeys` the sorted names of `env` (left out when empty), `agents`
//!   `"all"` (also when absent) or the listed agent ids without repeats,
//!   sorted; entries sorted by `id`;
//! - `agents`: per `contributes.agents` entry, `{id, distribution}` with the
//!   distribution as `{"kind": "npx" | "uvx", package, args, envKeys, cmd}`,
//!   `{"kind": "binary", platforms: {<platform>: {archive, sha256, cmd, args,
//!   envKeys}}}` or `{"kind": "bundled", node, binary: {<platform>: <path>},
//!   args, envKeys}`; every value as written (`url` read as `archive`),
//!   `envKeys` sorted, and `args`, `envKeys`, `cmd`, `node`, `binary` left out
//!   when empty or absent; entries sorted by `id`;
//! - `tools`: per `contributes.tools` entry, `{id, description, input,
//!   output}` as written (`output` left out when absent); sorted by `id`.
//!
//! "Sorted" compares strings in UTF-16 code unit order (all of these strings
//! are ASCII, so byte order gives the same result). Environment variable
//! *values* are not part of the grant set; their names are.
//!
//! # Specification: canonical JSON
//!
//! The grant set is encoded as JSON with no insignificant whitespace, as RFC
//! 8785 (JCS) does it:
//!
//! - object members sorted by key in UTF-16 code unit order; arrays in order;
//! - strings with `"` and `\` escaped, `\b \f \n \r \t` for those controls,
//!   `\u00XX` (lowercase hex) for the other characters below U+0020, every
//!   other character as itself (UTF-8);
//! - numbers as ECMAScript's `Number.prototype.toString` writes them (`100`,
//!   `1.5`, `1e+21`, `1e-7`); an integer beyond ±2^53 is first converted to
//!   the nearest double; `-0` is `0`;
//! - `true`, `false`, `null`.
//!
//! # Specification: consent fingerprint
//!
//! ```text
//! code extension (execution is not empty):
//!     consentSha256 = hex(SHA-256( UTF-8(canonical grant set) || ASCII(contentSha256) ))
//! declarative extension:
//!     consentSha256 = hex(SHA-256( UTF-8(canonical grant set) ))
//! ```
//!
//! where `||` is concatenation and `contentSha256` is the 64 lowercase hex
//! digits of the tree hash ([`crate::tree_hash`]). A declarative extension's
//! files can change without a new consent; its tree hash still identifies its
//! bytes.
//!
//! # Specification: differences
//!
//! [`diff_grants`] lists, in this order: capabilities, hooks, events and
//! execution surfaces in the new set only (`added`) or the old set only
//! (`removed`), each sorted; then for MCP servers, agents and tools (by
//! `id`, sorted) the ids only in the new set (`added`), in both but with a
//! different canonical JSON entry (`changed`; reordering a `{locale: text}`
//! map or a schema's members is no change), and only in the old set
//! (`removed`). `newHighImpact` lists the [`HighImpact`] flags of the new set
//! the old one lacked, in declaration order.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};
use sha2::{Digest, Sha256};

use crate::capability::{Capability, EventName, ExecutionSurface, HookEvent};
use crate::ids::{ConsentSha256, ContentSha256};
use crate::manifest::{AgentDistribution, Manifest, McpAgents};
use crate::platform_key::PlatformKey;
use crate::text::LocalizedText;

/// The grant set format this module writes.
pub const GRANTS_FORMAT: u32 = 1;

/// What the user consents to (see the module documentation for the exact
/// derivation). Collections are in their canonical order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GrantSet {
    /// [`GRANTS_FORMAT`].
    pub format: u32,
    /// Declared capabilities.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub capabilities: BTreeSet<Capability>,
    /// Hooks handled.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub hooks: BTreeSet<HookEvent>,
    /// Events subscribed to.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub events: BTreeSet<EventName>,
    /// Execution surfaces; not empty means a code extension.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub execution: BTreeSet<ExecutionSurface>,
    /// MCP server declarations, by id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp: Vec<McpGrant>,
    /// Agent declarations, by id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<AgentGrant>,
    /// Model tool declarations, by id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolGrant>,
}

/// An MCP server as consented to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpGrant {
    /// The server's id.
    pub id: String,
    /// `node` or the package file.
    pub command: String,
    /// Arguments as written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Names of the environment variables (not their values).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub env_keys: BTreeSet<String>,
    /// `"all"` or the sorted agent ids.
    pub agents: McpAgents,
}

/// An agent as consented to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentGrant {
    /// The agent's id in the manifest.
    pub id: String,
    /// How it is obtained and started.
    pub distribution: AgentDistributionGrant,
}

/// An agent distribution as consented to: the pinned artifacts and how they
/// start, without environment variable values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AgentDistributionGrant {
    /// An npm package at an exact version.
    Npx {
        /// `<name>@<version>`.
        package: String,
        /// Arguments.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        /// Environment variable names.
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        env_keys: BTreeSet<String>,
        /// The `bin` entry to run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cmd: Option<String>,
    },
    /// A Python package at an exact version.
    Uvx {
        /// `<name>==<version>`.
        package: String,
        /// Arguments.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        /// Environment variable names.
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        env_keys: BTreeSet<String>,
        /// The console script to run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cmd: Option<String>,
    },
    /// Downloaded archives, pinned by SHA-256.
    Binary {
        /// Per platform.
        platforms: BTreeMap<PlatformKey, BinaryGrant>,
    },
    /// Files of the package.
    Bundled {
        /// The script run with Node.js.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node: Option<String>,
        /// The executable per platform.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        binary: BTreeMap<PlatformKey, String>,
        /// Arguments.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        /// Environment variable names.
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        env_keys: BTreeSet<String>,
    },
}

/// One platform's downloaded archive, as consented to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BinaryGrant {
    /// Download URL.
    pub archive: String,
    /// Its SHA-256, as written.
    pub sha256: String,
    /// The executable inside it.
    pub cmd: String,
    /// Arguments.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Environment variable names.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub env_keys: BTreeSet<String>,
}

/// A model tool as consented to: what the model is told and may send.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ToolGrant {
    /// The tool's id.
    pub id: String,
    /// What the model reads.
    pub description: LocalizedText,
    /// The input schema.
    pub input: Value,
    /// The output schema.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
}

/// A permission the install dialog calls out (plan §10.4).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub enum HighImpact {
    /// Runs code: a process, iframe panels, MCP servers, agents or tools.
    RunsCode,
    /// Can answer permission requests (`hooks:permission`,
    /// `permissions:respond`).
    AnswersPermissions,
    /// Can rewrite prompts, including the ones the user types
    /// (`prompt.before`).
    RewritesPrompts,
    /// Gives agents tools (model tools or MCP servers).
    AddsAgentTools,
}

fn sorted_unique(items: &[String]) -> Vec<String> {
    items
        .iter()
        .cloned()
        .collect::<BTreeSet<String>>()
        .into_iter()
        .collect()
}

impl GrantSet {
    /// The grant set of a manifest.
    pub fn from_manifest(manifest: &Manifest) -> Self {
        let contributes = &manifest.contributes;
        let mut mcp: Vec<McpGrant> = contributes
            .mcp
            .iter()
            .map(|server| McpGrant {
                id: server.id.as_str().to_owned(),
                command: server.command.to_string(),
                args: server.args.clone(),
                env_keys: server.env.keys().cloned().collect(),
                agents: match &server.agents {
                    McpAgents::All => McpAgents::All,
                    McpAgents::Only(list) => McpAgents::Only(sorted_unique(list)),
                },
            })
            .collect();
        mcp.sort_by(|a, b| a.id.cmp(&b.id));

        let mut agents: Vec<AgentGrant> = contributes
            .agents
            .iter()
            .map(|agent| AgentGrant {
                id: agent.id.clone(),
                distribution: distribution_grant(&agent.distribution),
            })
            .collect();
        agents.sort_by(|a, b| a.id.cmp(&b.id));

        let mut tools: Vec<ToolGrant> = contributes
            .tools
            .iter()
            .map(|tool| ToolGrant {
                id: tool.id.as_str().to_owned(),
                description: tool.description.clone(),
                input: tool.input.clone(),
                output: tool.output.clone(),
            })
            .collect();
        tools.sort_by(|a, b| a.id.cmp(&b.id));

        Self {
            format: GRANTS_FORMAT,
            capabilities: manifest.capabilities.clone(),
            hooks: contributes.hooks.iter().map(|hook| hook.event).collect(),
            events: contributes.events.iter().copied().collect(),
            execution: manifest.execution_surfaces(),
            mcp,
            agents,
            tools,
        }
    }

    /// Whether this is a code extension's grant set.
    pub fn is_code(&self) -> bool {
        !self.execution.is_empty()
    }

    /// The permissions the install dialog calls out.
    pub fn high_impact(&self) -> BTreeSet<HighImpact> {
        let mut out = BTreeSet::new();
        if self.is_code() {
            out.insert(HighImpact::RunsCode);
        }
        if self.hooks.contains(&HookEvent::PermissionRequest)
            || self.capabilities.contains(&Capability::PermissionsRespond)
        {
            out.insert(HighImpact::AnswersPermissions);
        }
        if self.hooks.contains(&HookEvent::PromptBefore) {
            out.insert(HighImpact::RewritesPrompts);
        }
        if !self.tools.is_empty() || !self.mcp.is_empty() {
            out.insert(HighImpact::AddsAgentTools);
        }
        out
    }

    /// The canonical JSON text (see the module documentation).
    pub fn canonical_json(&self) -> String {
        // Invariant: every map key in a grant set (strings, platform keys)
        // serializes as a JSON string, so the conversion cannot fail.
        let value = serde_json::to_value(self).expect("a grant set always converts to JSON");
        canonical_json(&value)
    }
}

fn distribution_grant(distribution: &AgentDistribution) -> AgentDistributionGrant {
    match distribution {
        AgentDistribution::Npx(npx) => AgentDistributionGrant::Npx {
            package: npx.package.clone(),
            args: npx.args.clone(),
            env_keys: npx.env.keys().cloned().collect(),
            cmd: npx.cmd.clone().filter(|cmd| !cmd.is_empty()),
        },
        AgentDistribution::Uvx(uvx) => AgentDistributionGrant::Uvx {
            package: uvx.package.clone(),
            args: uvx.args.clone(),
            env_keys: uvx.env.keys().cloned().collect(),
            cmd: uvx.cmd.clone().filter(|cmd| !cmd.is_empty()),
        },
        AgentDistribution::Binary(artifacts) => AgentDistributionGrant::Binary {
            platforms: artifacts
                .iter()
                .map(|(platform, artifact)| {
                    (
                        *platform,
                        BinaryGrant {
                            archive: artifact.archive.clone(),
                            sha256: artifact.sha256.clone(),
                            cmd: artifact.cmd.clone(),
                            args: artifact.args.clone(),
                            env_keys: artifact.env.keys().cloned().collect(),
                        },
                    )
                })
                .collect(),
        },
        AgentDistribution::Bundled(bundled) => AgentDistributionGrant::Bundled {
            node: bundled.node.as_ref().map(|path| path.as_str().to_owned()),
            binary: bundled
                .binary
                .iter()
                .map(|(platform, path)| (*platform, path.as_str().to_owned()))
                .collect(),
            args: bundled.args.clone(),
            env_keys: bundled.env.keys().cloned().collect(),
        },
    }
}

// ---------------------------------------------------------------------------
// Fingerprints
// ---------------------------------------------------------------------------

/// The consent fingerprint: SHA-256 of the canonical grant set, followed by
/// the tree hash when the grant set is a code extension's.
pub fn consent_sha256(grants: &GrantSet, content: &ContentSha256) -> ConsentSha256 {
    let mut hasher = Sha256::new();
    hasher.update(grants.canonical_json().as_bytes());
    if grants.is_code() {
        hasher.update(content.as_str().as_bytes());
    }
    ConsentSha256::from_bytes(hasher.finalize().into())
}

/// SHA-256 of the canonical grant set alone: a declarative extension's
/// consent fingerprint, and what a local development link re-asks on (code
/// changes there need no new consent; grant changes do).
pub fn grants_sha256(grants: &GrantSet) -> ConsentSha256 {
    ConsentSha256::from_bytes(Sha256::digest(grants.canonical_json().as_bytes()).into())
}

// ---------------------------------------------------------------------------
// Canonical JSON
// ---------------------------------------------------------------------------

/// `value` as canonical JSON (RFC 8785 style; see the module
/// documentation).
pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => out.push_str(&canonical_number(number)),
        Value::String(text) => write_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut members: Vec<(&String, &Value)> = map.iter().collect();
            members.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
            out.push('{');
            for (index, (key, item)) in members.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_string(key, out);
                out.push(':');
                write_canonical(item, out);
            }
            out.push('}');
        }
    }
}

fn write_string(text: &str, out: &mut String) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// 2^53: integers up to this magnitude are exact doubles.
const MAX_SAFE_INTEGER: u64 = 1 << 53;

fn canonical_number(number: &Number) -> String {
    if let Some(int) = number.as_i64() {
        if int.unsigned_abs() <= MAX_SAFE_INTEGER {
            return int.to_string();
        }
    }
    if let Some(int) = number.as_u64() {
        if int <= MAX_SAFE_INTEGER {
            return int.to_string();
        }
    }
    match number.as_f64() {
        Some(float) => es_number(float),
        None => number.to_string(),
    }
}

/// A finite double as ECMAScript's `Number.prototype.toString` writes it.
pub fn es_number(value: f64) -> String {
    if value == 0.0 || !value.is_finite() {
        // JSON has no NaN or infinity; -0 is written 0.
        return "0".to_owned();
    }
    let sign = if value < 0.0 { "-" } else { "" };
    // Rust's `{:e}` writes the shortest digits that read back as the same
    // double, as `d[.ddd]e<exp>`: the digits ECMAScript uses too.
    let scientific = format!("{:e}", value.abs());
    let Some((mantissa, exponent)) = scientific.split_once('e') else {
        return format!("{sign}{scientific}");
    };
    let exponent: i64 = exponent.parse().unwrap_or(0);
    let all_digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let digits = all_digits.trim_end_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let k = digits.len() as i64;
    let n = exponent + 1;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        let (whole, fraction) = digits.split_at(n as usize);
        format!("{whole}.{fraction}")
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let exponent = if e >= 0 {
            format!("+{e}")
        } else {
            e.to_string()
        };
        if k == 1 {
            format!("{digits}e{exponent}")
        } else {
            let (first, rest) = digits.split_at(1);
            format!("{first}.{rest}e{exponent}")
        }
    };
    format!("{sign}{body}")
}

// ---------------------------------------------------------------------------
// Differences
// ---------------------------------------------------------------------------

/// One entry of a grant set, as a difference names it.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum GrantItem {
    /// A capability.
    Capability {
        /// Which.
        capability: Capability,
    },
    /// A hook.
    Hook {
        /// Which.
        event: HookEvent,
    },
    /// An event subscription.
    Event {
        /// Which.
        event: EventName,
    },
    /// An execution surface.
    Execution {
        /// Which.
        surface: ExecutionSurface,
    },
    /// An MCP server declaration.
    Mcp {
        /// Its id.
        id: String,
    },
    /// An agent declaration.
    Agent {
        /// Its id.
        id: String,
    },
    /// A model tool declaration.
    Tool {
        /// Its id.
        id: String,
    },
}

/// What changed between two grant sets, for the "consent again" dialog.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GrantDiff {
    /// In the new set only.
    pub added: Vec<GrantItem>,
    /// In the old set only.
    pub removed: Vec<GrantItem>,
    /// MCP servers, agents and tools whose declaration changed.
    pub changed: Vec<GrantItem>,
    /// High-impact permissions the new set has and the old did not.
    pub new_high_impact: Vec<HighImpact>,
}

impl GrantDiff {
    /// Whether the two sets grant the same.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }
}

fn diff_sets<T: Ord + Copy>(
    old: &BTreeSet<T>,
    new: &BTreeSet<T>,
    item: impl Fn(T) -> GrantItem,
    diff: &mut GrantDiff,
) {
    diff.added.extend(new.difference(old).copied().map(&item));
    diff.removed.extend(old.difference(new).copied().map(&item));
}

/// The canonical text of one grant set entry: two entries are "the same
/// declaration" when these are equal (so a reordered `{locale: text}` or JSON
/// Schema object is no change, exactly as for the fingerprint).
fn canonical_entry<T: Serialize>(entry: &T) -> Option<String> {
    serde_json::to_value(entry)
        .ok()
        .map(|value| canonical_json(&value))
}

fn diff_keyed<T: Serialize>(
    old: &[T],
    new: &[T],
    id: impl Fn(&T) -> &str,
    item: impl Fn(String) -> GrantItem,
    diff: &mut GrantDiff,
) {
    let old_by_id: BTreeMap<&str, &T> = old.iter().map(|entry| (id(entry), entry)).collect();
    let new_by_id: BTreeMap<&str, &T> = new.iter().map(|entry| (id(entry), entry)).collect();
    for (key, entry) in &new_by_id {
        match old_by_id.get(key) {
            None => diff.added.push(item((*key).to_owned())),
            Some(previous) if canonical_entry(*previous) != canonical_entry(*entry) => {
                diff.changed.push(item((*key).to_owned()))
            }
            Some(_) => {}
        }
    }
    for key in old_by_id.keys() {
        if !new_by_id.contains_key(key) {
            diff.removed.push(item((*key).to_owned()));
        }
    }
}

/// What `new` grants that `old` did not, what it no longer grants, and which
/// declarations changed.
pub fn diff_grants(old: &GrantSet, new: &GrantSet) -> GrantDiff {
    let mut diff = GrantDiff::default();
    diff_sets(
        &old.capabilities,
        &new.capabilities,
        |capability| GrantItem::Capability { capability },
        &mut diff,
    );
    diff_sets(
        &old.hooks,
        &new.hooks,
        |event| GrantItem::Hook { event },
        &mut diff,
    );
    diff_sets(
        &old.events,
        &new.events,
        |event| GrantItem::Event { event },
        &mut diff,
    );
    diff_sets(
        &old.execution,
        &new.execution,
        |surface| GrantItem::Execution { surface },
        &mut diff,
    );
    diff_keyed(
        &old.mcp,
        &new.mcp,
        |grant| grant.id.as_str(),
        |id| GrantItem::Mcp { id },
        &mut diff,
    );
    diff_keyed(
        &old.agents,
        &new.agents,
        |grant| grant.id.as_str(),
        |id| GrantItem::Agent { id },
        &mut diff,
    );
    diff_keyed(
        &old.tools,
        &new.tools,
        |grant| grant.id.as_str(),
        |id| GrantItem::Tool { id },
        &mut diff,
    );
    let before = old.high_impact();
    diff.new_high_impact = new
        .high_impact()
        .into_iter()
        .filter(|flag| !before.contains(flag))
        .collect();
    diff
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::parse_manifest_value;
    use serde_json::json;

    fn manifest(contributes: Value, extra: Value) -> Manifest {
        let mut value = json!({
            "format": 1, "id": "acme.board", "version": "1.0.0", "codeg": ">=0.53.0", "api": 1,
            "title": { "en": "Board" }, "contributes": contributes
        });
        if let (Some(target), Some(source)) = (value.as_object_mut(), extra.as_object()) {
            for (key, item) in source {
                target.insert(key.clone(), item.clone());
            }
        }
        parse_manifest_value(&value).expect("valid manifest")
    }

    #[test]
    fn grants_canonical_json_sorts_keys_and_omits_empty_members() {
        let declarative = manifest(json!({}), json!({}));
        assert_eq!(declarative.grants().canonical_json(), r#"{"format":1}"#);

        let code = manifest(
            json!({
                "mcp": [{ "id": "z", "command": "node", "args": ["mcp/z.js"],
                          "env": { "B": "1", "A": "${setting:token}" }, "agents": ["codex", "claude_code", "codex"] }],
                "tools": [{ "id": "search", "description": { "zh-CN": "搜", "en": "Search" },
                            "input": { "type": "object", "properties": { "q": { "type": "string" } } } }],
                "settings": { "version": 1, "fields": [
                    { "key": "token", "type": "string", "secret": true, "title": { "en": "Token" } }
                ] }
            }),
            json!({ "runtime": { "node": ">=20", "main": "dist/index.js" }, "capabilities": ["notify", "conversations:read"] }),
        );
        assert_eq!(
            code.grants().canonical_json(),
            concat!(
                r#"{"capabilities":["conversations:read","notify"],"execution":["mcp","runtime","tools"],"#,
                r#""format":1,"mcp":[{"agents":["claude_code","codex"],"args":["mcp/z.js"],"command":"node","envKeys":["A","B"],"id":"z"}],"#,
                r#""tools":[{"description":{"en":"Search","zh-CN":"搜"},"id":"search","input":{"properties":{"q":{"type":"string"}},"type":"object"}}]}"#
            )
        );
    }

    #[test]
    fn grants_canonical_numbers_and_strings() {
        assert_eq!(canonical_json(&json!(100)), "100");
        assert_eq!(canonical_json(&json!(100.0)), "100");
        assert_eq!(canonical_json(&json!(1.5)), "1.5");
        assert_eq!(canonical_json(&json!(-0.0)), "0");
        assert_eq!(canonical_json(&json!(1e21)), "1e+21");
        assert_eq!(canonical_json(&json!(1e20)), "100000000000000000000");
        assert_eq!(canonical_json(&json!(0.000001)), "0.000001");
        assert_eq!(canonical_json(&json!(1e-7)), "1e-7");
        assert_eq!(canonical_json(&json!(123.456e5)), "12345600");
        assert_eq!(canonical_json(&json!(-1.25e-10)), "-1.25e-10");
        assert_eq!(
            canonical_json(&json!(9007199254740993u64)),
            "9007199254740992"
        );
        assert_eq!(
            canonical_json(&json!("a\"b\\c\n\u{1}\u{7f}é")),
            "\"a\\\"b\\\\c\\n\\u0001\u{7f}é\""
        );
        assert_eq!(
            canonical_json(&json!({ "\u{e000}": 1, "\u{10000}": 2 })),
            "{\"\u{10000}\":2,\"\u{e000}\":1}"
        );
    }

    #[test]
    fn grants_consent_covers_content_only_for_code() {
        let content_a = ContentSha256::new("a".repeat(64)).expect("hex");
        let content_b = ContentSha256::new("b".repeat(64)).expect("hex");
        let declarative = manifest(json!({}), json!({})).grants();
        assert_eq!(
            consent_sha256(&declarative, &content_a),
            consent_sha256(&declarative, &content_b)
        );
        assert_eq!(
            consent_sha256(&declarative, &content_a),
            grants_sha256(&declarative)
        );
        let code = manifest(
            json!({}),
            json!({ "runtime": { "node": ">=20", "main": "dist/index.js" } }),
        )
        .grants();
        assert_ne!(
            consent_sha256(&code, &content_a),
            consent_sha256(&code, &content_b)
        );
        let mut expected = code.canonical_json();
        expected.push_str(content_a.as_str());
        assert_eq!(
            consent_sha256(&code, &content_a).as_str(),
            crate::tree_hash::sha256_hex(expected.as_bytes())
        );
    }

    #[test]
    fn grants_high_impact_flags() {
        let grants = manifest(
            json!({
                "hooks": [{ "event": "prompt.before" }, { "event": "permission.request" }],
                "tools": [{ "id": "t", "description": { "en": "T" }, "input": { "type": "object" } }]
            }),
            json!({
                "runtime": { "node": ">=20", "main": "dist/index.js" },
                "capabilities": ["hooks:prompt", "hooks:permission"]
            }),
        )
        .grants();
        let flags: Vec<HighImpact> = grants.high_impact().into_iter().collect();
        assert_eq!(
            flags,
            [
                HighImpact::RunsCode,
                HighImpact::AnswersPermissions,
                HighImpact::RewritesPrompts,
                HighImpact::AddsAgentTools
            ]
        );
        assert!(manifest(json!({}), json!({}))
            .grants()
            .high_impact()
            .is_empty());
    }

    #[test]
    fn grants_diff_lists_added_removed_and_changed() {
        let old = manifest(
            json!({
                "tools": [
                    { "id": "a", "description": { "en": "A" }, "input": { "type": "object" } },
                    { "id": "b", "description": { "en": "B" }, "input": { "type": "object" } }
                ]
            }),
            json!({ "runtime": { "node": ">=20", "main": "dist/index.js" }, "capabilities": ["notify"] }),
        )
        .grants();
        let new = manifest(
            json!({
                "tools": [
                    { "id": "a", "description": { "en": "A, now different" }, "input": { "type": "object" } },
                    { "id": "c", "description": { "en": "C" }, "input": { "type": "object" } }
                ],
                "hooks": [{ "event": "prompt.before" }]
            }),
            json!({ "runtime": { "node": ">=20", "main": "dist/index.js" }, "capabilities": ["hooks:prompt"] }),
        )
        .grants();
        let diff = diff_grants(&old, &new);
        assert_eq!(
            diff.added,
            [
                GrantItem::Capability {
                    capability: Capability::HooksPrompt
                },
                GrantItem::Hook {
                    event: HookEvent::PromptBefore
                },
                GrantItem::Tool { id: "c".to_owned() },
            ]
        );
        assert_eq!(
            diff.removed,
            [
                GrantItem::Capability {
                    capability: Capability::Notify
                },
                GrantItem::Tool { id: "b".to_owned() },
            ]
        );
        assert_eq!(diff.changed, [GrantItem::Tool { id: "a".to_owned() }]);
        assert_eq!(diff.new_high_impact, [HighImpact::RewritesPrompts]);
        assert!(diff_grants(&new, &new).is_empty());
        let wire = serde_json::to_value(&diff.added[0]).expect("serialize");
        assert_eq!(
            wire,
            json!({ "kind": "capability", "capability": "hooks:prompt" })
        );
    }

    fn vectors() -> Value {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/schema/grants-vectors.json");
        let text =
            std::fs::read_to_string(path).unwrap_or_else(|error| panic!("read {path}: {error}"));
        serde_json::from_str(&text).unwrap_or_else(|error| panic!("{path}: {error}"))
    }

    fn text<'a>(case: &'a Value, key: &str) -> &'a str {
        case[key]
            .as_str()
            .unwrap_or_else(|| panic!("{}: `{key}` is not a string", case["name"]))
    }

    #[test]
    fn grants_vectors_match_the_reference_implementation() {
        let vectors = vectors();
        let cases = vectors["cases"].as_array().expect("cases");
        assert!(!cases.is_empty());
        for case in cases {
            let name = text(case, "name");
            let manifest = parse_manifest_value(&case["manifest"])
                .unwrap_or_else(|error| panic!("{name}: manifest does not parse: {error}"));
            let grants = manifest.grants();
            let canonical = grants.canonical_json();
            assert_eq!(
                canonical,
                text(case, "canonical"),
                "{name}: canonical grant set"
            );
            assert_eq!(
                grants.is_code(),
                case["isCode"] == json!(true),
                "{name}: isCode"
            );
            assert_eq!(
                serde_json::to_value(grants.high_impact()).expect("serialize"),
                case["highImpact"],
                "{name}: highImpact"
            );
            assert_eq!(
                grants_sha256(&grants).as_str(),
                text(case, "grantsSha256"),
                "{name}: grantsSha256"
            );
            let content = ContentSha256::new(text(case, "contentSha256")).expect("content hex");
            assert_eq!(
                consent_sha256(&grants, &content).as_str(),
                text(case, "consentSha256"),
                "{name}: consentSha256"
            );
            // The canonical text reads back as the same grant set.
            let back: GrantSet = serde_json::from_str(&canonical)
                .unwrap_or_else(|error| panic!("{name}: canonical text does not read: {error}"));
            assert_eq!(back.canonical_json(), canonical, "{name}: read back");
        }
    }

    #[test]
    fn grants_canonical_json_vectors_match_the_reference_implementation() {
        let vectors = vectors();
        let cases = vectors["canonicalJson"].as_array().expect("canonicalJson");
        assert!(!cases.is_empty());
        for case in cases {
            assert_eq!(
                canonical_json(&case["value"]),
                text(case, "canonical"),
                "{}",
                text(case, "name")
            );
        }
    }

    #[test]
    fn grants_diff_vectors_match_the_reference_implementation() {
        let vectors = vectors();
        let cases = vectors["diffs"].as_array().expect("diffs");
        assert!(!cases.is_empty());
        for case in cases {
            let name = text(case, "name");
            let old = parse_manifest_value(&case["old"])
                .unwrap_or_else(|error| panic!("{name}: old manifest: {error}"))
                .grants();
            let new = parse_manifest_value(&case["new"])
                .unwrap_or_else(|error| panic!("{name}: new manifest: {error}"))
                .grants();
            assert_eq!(
                serde_json::to_value(diff_grants(&old, &new)).expect("serialize"),
                case["diff"],
                "{name}"
            );
        }
    }

    #[test]
    fn grants_agent_distributions_in_canonical_form() {
        let grants = manifest(
            json!({ "agents": [
                { "id": "zz", "name": "Z", "distribution": { "bundled": { "node": "dist/agent.js", "env": { "X": "1" } } } },
                { "id": "aa", "name": "A", "distribution": { "binary": { "linux-x86_64": {
                    "url": "https://example.com/a.tgz", "sha256": "0".repeat(64), "cmd": "./a" } } } }
            ] }),
            json!({}),
        )
        .grants();
        let text = grants.canonical_json();
        assert!(text.starts_with(r#"{"agents":[{"distribution":{"kind":"binary","platforms":{"linux-x86_64":{"archive":"https://example.com/a.tgz","cmd":"./a","sha256":"#));
        assert!(text.contains(r#"{"distribution":{"envKeys":["X"],"kind":"bundled","node":"dist/agent.js"},"id":"zz"}"#));
        assert!(text.contains(r#""execution":["agents"]"#));
    }
}
