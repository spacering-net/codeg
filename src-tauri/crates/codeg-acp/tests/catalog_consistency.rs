//! The agent catalog (`codeg_core::agents::catalog`) against the tables in
//! this crate it repeats: the directories `agent_root_slots` relocates, MCP
//! delivery, resuming after background work, model provider binding, and the
//! ids of Codex's modes.
//! codeg-core can't depend on this crate, so the comparisons live here.
//!
//! `agent_root_slots` (`acp::file_system_runtime`) is private, so the test
//! reads its source: each `AgentType::X` arm, each `RootSlot {` in it, and the
//! variable of each `("VAR", …)` candidate tuple.

use std::collections::BTreeMap;

use codeg_acp::acp::connection::{agent_reads_own_mcp_config, agent_takes_codeg_mcp};
use codeg_acp::acp::provider_binding::accepts_provider;
use codeg_acp::acp::turn_end_hold::agent_resumes_after_background_work;
use codeg_acp::agents::catalog::{self, AgentRecord, Protocol};
use codeg_acp::drivers::codex::options::{AUTO, AUTO_REVIEW, FULL_ACCESS, READ_ONLY};
use codeg_acp::models::agent::{AgentType, BUILTIN_AGENT_TYPES};
use codeg_protocol::agent::McpDelivery;

const FILE_SYSTEM_RUNTIME: &str = include_str!("../src/acp/file_system_runtime.rs");

fn kind_record(kind: AgentType) -> &'static AgentRecord {
    catalog::record(kind).unwrap_or_else(|| panic!("no catalog record for {kind:?}"))
}

/// One arm of `agent_root_slots`: the `AgentType` variants it matches and
/// the candidate variables of each of its slots.
struct Arm {
    variants: Vec<String>,
    slots: Vec<Vec<String>>,
}

/// The variables of each relocatable root, by `AgentType` variant name. A
/// slot without a variable (OpenClaw's) relocates nothing and is left out.
fn root_slot_vars() -> BTreeMap<String, Vec<Vec<String>>> {
    let source = FILE_SYSTEM_RUNTIME.replace("\r\n", "\n");
    let start = source
        .find("fn agent_root_slots(")
        .expect("agent_root_slots is in file_system_runtime.rs");
    let body = &source[start..];
    let body = &body[..body.find("\n}\n").expect("the end of agent_root_slots")];

    let mut arms: Vec<Arm> = Vec::new();
    for line in body.lines().map(str::trim) {
        if line.starts_with("//") || line.starts_with("dir_name_env") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("AgentType::") {
            arms.push(Arm {
                variants: vec![variant_name(rest)],
                slots: Vec::new(),
            });
        } else if let Some(rest) = line.strip_prefix("| AgentType::") {
            let arm = arms.last_mut().expect("`|` continues an arm");
            arm.variants.push(variant_name(rest));
        }
        if line.contains("RootSlot {") {
            let arm = arms.last_mut().expect("a slot belongs to an arm");
            arm.slots.push(Vec::new());
        }
        for var in candidate_vars(line) {
            let slot = arms
                .last_mut()
                .and_then(|arm| arm.slots.last_mut())
                .expect("a candidate belongs to a slot");
            slot.push(var);
        }
    }

    let mut by_variant = BTreeMap::new();
    for arm in arms {
        let slots: Vec<Vec<String>> = arm
            .slots
            .into_iter()
            .filter(|slot| !slot.is_empty())
            .collect();
        for variant in arm.variants {
            let previous = by_variant.insert(variant.clone(), slots.clone());
            assert!(previous.is_none(), "{variant} has two arms");
        }
    }
    by_variant
}

fn variant_name(rest: &str) -> String {
    rest.chars().take_while(char::is_ascii_alphanumeric).collect()
}

/// The `VAR` of each `("VAR", …)` on the line.
fn candidate_vars(line: &str) -> Vec<String> {
    line.match_indices("(\"")
        .filter_map(|(at, open)| {
            let rest = &line[at + open.len()..];
            let name = &rest[..rest.find('"')?];
            let is_var = !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
            is_var.then(|| name.to_string())
        })
        .collect()
}

#[test]
fn home_vars_match_agent_root_slots() {
    let slots = root_slot_vars();
    for &kind in BUILTIN_AGENT_TYPES {
        let name = format!("{kind:?}");
        let expected = slots
            .get(&name)
            .unwrap_or_else(|| panic!("agent_root_slots has no arm for {name}"));
        assert_eq!(&kind_record(kind).home_vars, expected, "{name}");
    }
}

/// The `dir_name_env` of each arm of `agent_root_slots` that has one, by
/// `AgentType` variant name.
fn dir_name_vars() -> BTreeMap<String, Vec<String>> {
    let source = FILE_SYSTEM_RUNTIME.replace("\r\n", "\n");
    let start = source
        .find("fn agent_root_slots(")
        .expect("agent_root_slots is in file_system_runtime.rs");
    let body = &source[start..];
    let body = &body[..body.find("\n}\n").expect("the end of agent_root_slots")];

    let mut variants: Vec<String> = Vec::new();
    let mut by_variant: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in body.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("AgentType::") {
            variants = vec![variant_name(rest)];
        } else if let Some(rest) = line.strip_prefix("| AgentType::") {
            variants.push(variant_name(rest));
        }
        let Some(rest) = line.strip_prefix("dir_name_env: Some(\"") else {
            continue;
        };
        let var = &rest[..rest.find('"').expect("a quoted dir_name_env")];
        for variant in &variants {
            by_variant
                .entry(variant.clone())
                .or_default()
                .push(var.to_owned());
        }
    }
    by_variant
}

#[test]
fn store_vars_name_every_directory_rename() {
    let renames = dir_name_vars();
    assert!(!renames.is_empty(), "agent_root_slots renames no directory");
    for &kind in BUILTIN_AGENT_TYPES {
        let name = format!("{kind:?}");
        let store_vars = &kind_record(kind).store_vars;
        for var in renames.get(&name).into_iter().flatten() {
            assert!(store_vars.contains(var), "{name}: {var} is not in store_vars");
        }
    }
}

#[test]
fn acp_mcp_caps_match_the_connection_gates() {
    for record in catalog::all() {
        if record.protocol != Protocol::Acp {
            continue;
        }
        let kind = record.kind;
        let caps = record.static_caps;
        assert_eq!(
            caps.reads_own_mcp_config,
            agent_reads_own_mcp_config(kind),
            "{kind:?}: reads its own MCP config"
        );
        assert_eq!(
            caps.mcp_delivery == McpDelivery::None,
            !agent_takes_codeg_mcp(kind),
            "{kind:?}: Codeg's MCP servers can't reach it"
        );
    }
}

#[test]
fn resuming_after_background_work_matches_turn_end_hold() {
    for record in catalog::all() {
        assert_eq!(
            record.static_caps.resumes_after_background_work,
            agent_resumes_after_background_work(record.kind),
            "{:?}",
            record.kind
        );
    }
}

/// A key goes in one way: as the vendor's own, or as a model provider's. Grok
/// has both: a key of xAI's brings the models and searches of its own service,
/// which come with no provider.
#[test]
fn a_key_goes_in_one_way_but_grok_s() {
    let both: Vec<AgentType> = catalog::all()
        .iter()
        .filter(|record| record.own_key.is_some() && accepts_provider(record.kind))
        .map(|record| record.kind)
        .collect();
    assert_eq!(both, [AgentType::Grok]);
}

/// The levels of Codex's modes go by the ids its driver gives the presets.
#[test]
fn the_levels_of_codex_name_the_presets_of_the_driver() {
    let listed = &kind_record(AgentType::Codex).permission_modes;
    let listed: Vec<&str> = listed.iter().map(|(mode, _)| mode.as_str()).collect();
    assert_eq!(listed, [READ_ONLY, AUTO, AUTO_REVIEW, FULL_ACCESS]);
}
